//! Reads what only the devices themselves know when the registry reports a change. There is no
//! polling, only failed requests are repeated from time to time.

use super::client::DeviceError;
use crate::model::{Model, SharedModel};
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};
use tokio::{select, sync::mpsc, task::JoinSet, time::Instant};
use tosub::Subsystem;
use tracing::debug;
use uuid::Uuid;

const RETRY_MIN: Duration = Duration::from_secs(2);
const RETRY_MAX: Duration = Duration::from_secs(60);

/// Something that is read from devices.
pub trait Reader: Clone + Send + 'static {
    /// What has to be known to read the state of a resource.
    type Request: Send + 'static;
    type State: Send + 'static;

    /// What has to be read, by the ID of the resource.
    fn outdated(&self, model: &Model, failures: &Failures) -> Vec<(Uuid, Self::Request)>;

    fn read(&self, request: Self::Request) -> impl Future<Output = Self::State> + Send;

    fn error(state: &Self::State) -> Option<&DeviceError>;

    /// Returns `false` if the resource doesn't exist any more.
    fn store(&self, model: &SharedModel, id: Uuid, state: Self::State) -> bool;
}

#[derive(Default)]
pub struct Failures(HashMap<Uuid, Failure>);

struct Failure {
    count: u32,
    retry: Instant,
}

impl Failures {
    /// Whether a failed request may be repeated.
    pub fn is_due(&self, id: Uuid) -> bool {
        self.0.get(&id).is_none_or(|f| f.retry <= Instant::now())
    }

    fn add(&mut self, id: Uuid) {
        let count = self.0.get(&id).map_or(0, |f| f.count) + 1;
        let delay = (RETRY_MIN * 2u32.saturating_pow(count - 1)).min(RETRY_MAX);
        let retry = Instant::now() + delay;
        self.0.insert(id, Failure { count, retry });
    }

    fn next_retry(&self) -> Option<Instant> {
        let now = Instant::now();
        self.0.values().map(|f| f.retry).filter(|t| *t > now).min()
    }
}

pub async fn run<R: Reader>(subsys: Subsystem, model: SharedModel, reader: R) {
    let mut changes = model.subscribe();
    let mut reading: HashSet<Uuid> = HashSet::new();
    let mut failures = Failures::default();
    let mut tasks = JoinSet::new();
    let (done_tx, mut done) = mpsc::unbounded_channel::<(Uuid, R::State)>();
    loop {
        changes.borrow_and_update();
        // determined first, so that nothing that becomes due in the meantime is missed
        let next_retry = failures.next_retry();
        let outdated = reader.outdated(&model.read(), &failures);
        for (id, request) in outdated {
            if !reading.insert(id) {
                continue;
            }
            let reader = reader.clone();
            let done = done_tx.clone();
            tasks.spawn(async move {
                done.send((id, reader.read(request).await)).ok();
            });
        }
        select! {
            Some((id, state)) = done.recv() => {
                reading.remove(&id);
                match R::error(&state) {
                    None => drop(failures.0.remove(&id)),
                    Some(e) => {
                        debug!("Could not read the state of {id}: {e}");
                        failures.add(id);
                    }
                }
                if !reader.store(&model, id, state) {
                    failures.0.remove(&id);
                }
            }
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            changed = changes.changed() => if changed.is_err() { break },
            _ = tokio::time::sleep_until(next_retry.unwrap_or_else(Instant::now)),
                if next_retry.is_some() => {}
            _ = subsys.shutdown_requested() => break,
        }
    }
}
