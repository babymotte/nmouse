//! Changes the connections of several receivers at exactly the same time, by means of scheduled
//! activations (IS-05). Either all of them are changed or none.
//!
//! Devices only get to know about a change shortly before, because they don't accept others until
//! then, and IS-05 doesn't intend activations to be scheduled far in the future.

use super::{
    client::DeviceError,
    route::{RouteError, Router},
};
use crate::{
    model::{Device, SharedModel},
    settings::SettingsStore,
};
use futures_util::future::join_all;
use nmos_rs::{
    common::TaiTimestamp,
    is_05::v1_1::{ActivationRequest, ReceiverPatch},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    select,
    sync::{OwnedMutexGuard, watch},
    time::{sleep, timeout},
};
use tosub::Subsystem;
use tracing::{info, warn};
use uuid::Uuid;

/// When to begin with preparations. It may take a while to enable senders and to find out that a
/// device can't be reached.
const LEAD: Duration = Duration::from_secs(10);
/// How long it may take to send the change to all devices, and that for each receiver.
const MARGIN: Duration = Duration::from_millis(2000);
const MARGIN_PER_RECEIVER: Duration = Duration::from_millis(50);
/// How long before the time all devices must have accepted the change. Otherwise it is withdrawn,
/// which has to happen before the first ones make it.
const WITHDRAWAL: Duration = Duration::from_millis(500);
/// Clocks can be changed while waiting.
const MAX_SLEEP: Duration = Duration::from_secs(30);
/// How long to wait for a cancelled change to be withdrawn.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(12);
/// Leap seconds are not expected any more, and not all systems know the offset.
const TAI_UTC_OFFSET: Duration = Duration::from_secs(37);
/// How far the clock of a device may be off. It is not known more precisely than to the second.
const MAX_CLOCK_ERROR: f64 = 1.0;

/// The senders to connect to by receiver, `None` to disconnect.
pub type Changes = BTreeMap<Uuid, Option<Uuid>>;

/// A change that is to be made later on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    /// Milliseconds since the UNIX epoch.
    pub at: u64,
    pub changes: Changes,
    /// Whether to enable inactive senders, regardless of the settings.
    pub enable_senders: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Switch {
    /// Milliseconds since the UNIX epoch, `None` if it is to happen as soon as possible.
    pub at: Option<u64>,
    pub changes: Changes,
    pub phase: SwitchPhase,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchPhase {
    Waiting,
    Preparing,
    /// All devices have accepted it.
    Scheduled,
    Failed(String),
}

/// What to send to a receiver.
struct Prepared {
    receiver: Uuid,
    sender: Option<Uuid>,
    device: Device,
    patch: ReceiverPatch,
}

/// The receivers can't be changed otherwise while this exists.
struct Preparation {
    receivers: Vec<Prepared>,
    _guards: Vec<OwnedMutexGuard<()>>,
}

#[derive(Clone)]
pub struct Switcher {
    subsys: Subsystem,
    model: SharedModel,
    router: Router,
    store: SettingsStore,
    /// Tells those that are not completed to stop.
    cancellations: Arc<Mutex<HashMap<Uuid, watch::Sender<bool>>>>,
}

fn millis(time: SystemTime) -> u64 {
    let since_epoch = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    since_epoch.as_millis().try_into().unwrap_or(u64::MAX)
}

fn tai(time: SystemTime) -> Option<TaiTimestamp> {
    let time = time.duration_since(UNIX_EPOCH).ok()? + TAI_UTC_OFFSET;
    TaiTimestamp::new(time.as_secs(), time.subsec_nanos())
}

async fn sleep_until(time: SystemTime) {
    while let Ok(remaining) = time.duration_since(SystemTime::now())
        && !remaining.is_zero()
    {
        sleep(remaining.min(MAX_SLEEP)).await;
    }
}

async fn cancelled(cancellation: &mut watch::Receiver<bool>) {
    if cancellation.wait_for(|cancelled| *cancelled).await.is_err() {
        std::future::pending().await
    }
}

impl Switcher {
    /// Resumes the changes that were waiting when nmouse was stopped.
    pub async fn load(
        subsys: Subsystem,
        model: SharedModel,
        router: Router,
        store: SettingsStore,
    ) -> Self {
        let switcher = Self {
            subsys,
            model,
            router,
            store,
            cancellations: Arc::default(),
        };
        for (id, plan) in switcher.store.load_switches().await {
            if plan.at > millis(SystemTime::now()) {
                switcher.wait(id, plan);
            } else {
                warn!("Connections were to be switched while nmouse was not running.");
                switcher.store.remove_switch(id).await;
                let error = "nmouse was not running at that time.".to_owned();
                switcher.show(id, Some(plan.at), &plan.changes, SwitchPhase::Failed(error));
            }
        }
        switcher
    }

    fn show(&self, id: Uuid, at: Option<u64>, changes: &Changes, phase: SwitchPhase) {
        let switch = Switch {
            at,
            changes: changes.clone(),
            phase,
        };
        self.model.update(|m| m.switches.insert(id, switch));
    }

    fn hide(&self, id: Uuid) {
        self.model.update(|m| m.switches.remove(&id));
    }

    fn cancellation(&self, id: Uuid) -> watch::Receiver<bool> {
        let (tx, rx) = watch::channel(false);
        let mut all = self.cancellations.lock().expect("lock is never poisoned");
        all.insert(id, tx);
        rx
    }

    fn finished(&self, id: Uuid) {
        let mut all = self.cancellations.lock().expect("lock is never poisoned");
        all.remove(&id);
    }

    /// Finds the mistakes that can be found without asking the devices.
    fn check(&self, changes: &Changes, enable_senders: bool) -> Result<(), RouteError> {
        if changes.is_empty() {
            return Err(RouteError::Invalid("There is nothing to switch.".into()));
        }
        let enable = enable_senders.then_some(true);
        let mut inactive = false;
        for (receiver, sender) in changes {
            match self.router.check(*sender, *receiver, enable) {
                Ok(_) => {}
                Err(RouteError::SenderInactive) => inactive = true,
                Err(e) => return Err(RouteError::Switch(self.describe(*receiver, &e))),
            }
        }
        // only asked if there isn't anything else wrong
        if inactive {
            return Err(RouteError::SenderInactive);
        }
        Ok(())
    }

    fn describe(&self, receiver: Uuid, error: &RouteError) -> String {
        let model = self.model.read();
        let name = match (model.receivers.get(&receiver), model.device_of(receiver)) {
            (Some(entry), Some(device)) => {
                format!("{} @ {}", entry.data.core.label, device.core.label)
            }
            (Some(entry), None) => entry.data.core.label.clone(),
            (None, _) => receiver.to_string(),
        };
        format!("{name}: {error}")
    }

    /// Changes all of the connections as soon as possible. Returns when they have been changed.
    pub async fn switch(&self, changes: Changes, enable_senders: bool) -> Result<(), RouteError> {
        self.check(&changes, enable_senders)?;
        let id = Uuid::new_v4();
        let mut cancellation = self.cancellation(id);
        self.show(id, None, &changes, SwitchPhase::Preparing);
        let result = match self.prepare(&changes, enable_senders).await {
            Ok(it) => {
                self.execute(id, None, &changes, it, &mut cancellation)
                    .await
            }
            Err(e) => Err(e),
        };
        self.finished(id);
        self.hide(id);
        result
    }

    /// Changes all of the connections at the time of the plan.
    pub async fn schedule(&self, plan: Plan) -> Result<(), RouteError> {
        self.check(&plan.changes, plan.enable_senders)?;
        if plan.at <= millis(SystemTime::now()) {
            return Err(RouteError::Invalid("The time is in the past.".to_owned()));
        }
        let id = Uuid::new_v4();
        self.store
            .save_switch(id, &plan)
            .await
            .map_err(RouteError::Switch)?;
        self.wait(id, plan);
        Ok(())
    }

    fn wait(&self, id: Uuid, plan: Plan) {
        self.show(id, Some(plan.at), &plan.changes, SwitchPhase::Waiting);
        let mut cancellation = self.cancellation(id);
        let switcher = self.clone();
        tokio::spawn(async move {
            let at = UNIX_EPOCH + Duration::from_millis(plan.at);
            let is_cancelled = select! {
                _ = sleep_until(at - LEAD) => false,
                _ = cancelled(&mut cancellation) => true,
                // resumed after the restart
                _ = switcher.subsys.shutdown_requested() => return,
            };
            let changes = &plan.changes;
            let prepared = if is_cancelled {
                None
            } else {
                switcher.show(id, Some(plan.at), changes, SwitchPhase::Preparing);
                Some(switcher.prepare(changes, plan.enable_senders).await)
            };
            // from now on, there can't be another attempt after a restart
            switcher.store.remove_switch(id).await;
            let result = match prepared {
                None => Ok(()),
                Some(Err(e)) => Err(e),
                Some(Ok(it)) => {
                    switcher
                        .execute(id, Some(at), changes, it, &mut cancellation)
                        .await
                }
            };
            switcher.finished(id);
            match result {
                Ok(()) => switcher.hide(id),
                Err(e) => {
                    warn!("Could not switch connections: {e}");
                    let phase = SwitchPhase::Failed(e.to_string());
                    switcher.show(id, Some(plan.at), &plan.changes, phase);
                }
            }
        });
    }

    /// Cancels a change, or forgets one that failed.
    pub async fn cancel(&self, id: Uuid) -> Result<(), RouteError> {
        let mut changes = self.model.subscribe();
        let phase = {
            let model = self.model.read();
            model.switches.get(&id).map(|switch| switch.phase.clone())
        };
        match phase {
            None => return Err(RouteError::NotFound("scheduled change")),
            Some(SwitchPhase::Failed(_)) => {
                self.hide(id);
                return Ok(());
            }
            Some(_) => {
                let all = self.cancellations.lock().expect("lock is never poisoned");
                if let Some(cancellation) = all.get(&id) {
                    cancellation.send_replace(true);
                }
            }
        }
        let withdrawn = async {
            loop {
                match self.model.read().switches.get(&id).map(|s| &s.phase) {
                    None => return Ok(()),
                    Some(SwitchPhase::Failed(e)) => return Err(RouteError::Switch(e.clone())),
                    Some(_) => {}
                }
                changes.changed().await.ok();
            }
        };
        tokio::time::timeout(CANCEL_TIMEOUT, withdrawn)
            .await
            .unwrap_or_else(|_| {
                Err(RouteError::Switch(
                    "The change could not be cancelled in time.".to_owned(),
                ))
            })
    }

    /// Does everything that can be done in advance.
    async fn prepare(
        &self,
        changes: &Changes,
        enable_senders: bool,
    ) -> Result<Preparation, RouteError> {
        // always in the same order, so that two of them can't wait for each other
        let mut guards = Vec::new();
        for receiver in changes.keys() {
            guards.push(self.router.lock(*receiver).await);
        }
        let enable = enable_senders.then_some(true);
        let prepared = join_all(changes.iter().map(async |(&receiver, &sender)| {
            let result = self.router.prepare(sender, receiver, enable).await;
            let result = result.map(|(device, patch)| Prepared {
                receiver,
                sender,
                device,
                patch,
            });
            (receiver, result)
        }))
        .await;
        let receivers = self.all(prepared.into_iter())?;
        self.check_clocks(&receivers).await?;
        Ok(Preparation {
            receivers,
            _guards: guards,
        })
    }

    /// Makes the devices switch at the given time, or as soon as possible if that is later.
    async fn execute(
        &self,
        id: Uuid,
        at: Option<SystemTime>,
        changes: &Changes,
        preparation: Preparation,
        cancellation: &mut watch::Receiver<bool>,
    ) -> Result<(), RouteError> {
        if *cancellation.borrow() {
            return Ok(());
        }
        let receivers = &preparation.receivers;
        let margin = MARGIN + MARGIN_PER_RECEIVER * receivers.len() as u32;
        let earliest = SystemTime::now() + margin;
        let time = at.map_or(earliest, |at| at.max(earliest));
        let requested =
            tai(time).ok_or_else(|| RouteError::Invalid("The time is not possible.".to_owned()))?;
        info!(
            "Switching {} connection(s) at {requested} …",
            receivers.len()
        );
        let sent = join_all(receivers.iter().map(async |it| {
            let patch = ReceiverPatch {
                activation: Some(ActivationRequest::at(requested)),
                ..it.patch.clone()
            };
            let request = self.router.send(&it.device, it.receiver, &patch);
            let result = timeout(margin - WITHDRAWAL, request).await;
            let result = result.unwrap_or_else(|_| {
                Err(RouteError::Switch(
                    "The device didn't answer in time.".to_owned(),
                ))
            });
            (it.receiver, result)
        }))
        .await;
        if sent.iter().any(|(_, result)| result.is_err()) {
            // A device that refused the change has nothing to be cancelled, unless it is the change
            // of another controller. Any other failure may have come after accepting it.
            let concerned = receivers.iter().zip(&sent).filter(|(_, (_, result))| {
                !matches!(
                    result,
                    Err(RouteError::Device(DeviceError::Rejected {
                        status: 400..500,
                        ..
                    }))
                )
            });
            let withdrawn = self.withdraw(concerned.map(|(it, _)| it), time).await;
            let mut errors = Vec::new();
            errors.extend(self.all(sent.into_iter()).err());
            errors.extend(withdrawn.err());
            let errors: Vec<String> = errors.iter().map(ToString::to_string).collect();
            return Err(RouteError::Switch(errors.join(" ")));
        }
        self.show(id, Some(millis(time)), changes, SwitchPhase::Scheduled);
        select! {
            _ = sleep_until(time) => {}
            _ = cancelled(cancellation) => return self.withdraw(receivers.iter(), time).await,
        }
        for it in receivers {
            self.router
                .switched(it.receiver, it.sender, it.device.clone());
        }
        Ok(())
    }

    /// The results, or all errors in one.
    fn all<T>(
        &self,
        results: impl Iterator<Item = (Uuid, Result<T, RouteError>)>,
    ) -> Result<Vec<T>, RouteError> {
        let mut values = Vec::new();
        let mut errors = Vec::new();
        for (receiver, result) in results {
            match result {
                Ok(value) => values.push(value),
                Err(e) => errors.push(self.describe(receiver, &e)),
            }
        }
        if errors.is_empty() {
            Ok(values)
        } else {
            Err(RouteError::Switch(errors.join(" ")))
        }
    }

    async fn check_clocks(&self, receivers: &[Prepared]) -> Result<(), RouteError> {
        let devices: BTreeMap<Uuid, &Device> = receivers
            .iter()
            .map(|it| (it.device.core.id, &it.device))
            .collect();
        let errors = join_all(devices.values().map(async |device| {
            let error = self.router.clock_error(device).await?;
            (error.abs() > MAX_CLOCK_ERROR).then(|| {
                format!(
                    "The clock of {} is {:.0} s {}, it would switch at the wrong time.",
                    device.core.label,
                    error.abs(),
                    if error > 0.0 { "fast" } else { "slow" }
                )
            })
        }))
        .await;
        let errors: Vec<String> = errors.into_iter().flatten().collect();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(RouteError::Switch(errors.join(" ")))
        }
    }

    /// Cancels the activations that were to happen at the given time.
    async fn withdraw(
        &self,
        receivers: impl Iterator<Item = &Prepared>,
        time: SystemTime,
    ) -> Result<(), RouteError> {
        let results = join_all(receivers.map(async |it| {
            let result = self.router.withdraw(&it.device, it.receiver).await;
            // unknown which of both came first
            let is_late = result.is_ok() && SystemTime::now() >= time;
            let late = || RouteError::Switch("It was cancelled too late.".to_owned());
            (it.receiver, if is_late { Err(late()) } else { result })
        }))
        .await;
        self.all(results.into_iter()).map(|_| ()).map_err(|e| {
            RouteError::Switch(format!(
                "Some receivers may have switched nevertheless. {e}"
            ))
        })
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn tai_is_ahead_of_utc() {
        let time = UNIX_EPOCH + Duration::new(1_000, 5);
        assert_eq!(tai(time).unwrap().to_string(), "1037:5");
        assert_eq!(millis(time), 1_000_000);
    }
}
