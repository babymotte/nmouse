//! Changes the connections of several receivers at exactly the same time, by means of scheduled
//! activations (IS-05). Either all of them are changed or none. Channel mappings can follow.
//!
//! Devices only get to know about a change shortly before, because they don't accept others until
//! then, and IS-05 doesn't intend activations to be scheduled far in the future.

use super::{
    client::DeviceError,
    mapping::Mapper,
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
    is_08::v1_0::MapEntries,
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
/// How often to try to change a mapping. A device may need a moment to know the channels of what its
/// receivers have just been connected to.
const MAPPING_ATTEMPTS: u32 = 5;
const MAPPING_INTERVAL: Duration = Duration::from_millis(500);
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

/// What to change, and when. It is stored if it is to happen later on.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Plan {
    /// Milliseconds since the UNIX epoch, `None` if it is to happen as soon as possible.
    pub at: Option<u64>,
    pub changes: Changes,
    /// The channels to map by device. This happens right after changing the connections, because
    /// the channels of an input may depend on them.
    #[serde(default)]
    pub mappings: BTreeMap<Uuid, MapEntries>,
    /// Whether to enable inactive senders, regardless of the settings.
    pub enable_senders: bool,
    /// Changes one connection after the other, for devices that don't support scheduled
    /// activations. Those that fail don't affect the others.
    #[serde(default)]
    pub one_by_one: bool,
    /// The preset it comes from.
    #[serde(default)]
    pub name: Option<String>,
}

impl Plan {
    fn time(&self) -> Option<SystemTime> {
        Some(UNIX_EPOCH + Duration::from_millis(self.at?))
    }

    fn is_simultaneous(&self) -> bool {
        !self.one_by_one && !self.changes.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Switch {
    pub plan: Plan,
    pub phase: SwitchPhase,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchPhase {
    Waiting,
    Preparing,
    /// All devices have accepted it.
    Scheduled,
    Failed(String),
    /// Only some of the changes were made.
    Incomplete(String),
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
    mapper: Mapper,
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

/// The result if the rest of the changes was cancelled.
fn too_late(has_changed: bool) -> Result<(), RouteError> {
    if has_changed {
        let message = "It was cancelled too late, some connections had already been changed.";
        Err(RouteError::Incomplete(message.to_owned()))
    } else {
        Ok(())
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
        mapper: Mapper,
        store: SettingsStore,
    ) -> Self {
        let switcher = Self {
            subsys,
            model,
            router,
            mapper,
            store,
            cancellations: Arc::default(),
        };
        for (id, plan) in switcher.store.load_switches().await {
            if plan.at.is_some_and(|at| at > millis(SystemTime::now())) {
                switcher.wait(id, plan);
            } else {
                warn!("Connections were to be switched while nmouse was not running.");
                switcher.store.remove_switch(id).await;
                let error = "nmouse was not running at that time.".to_owned();
                switcher.show(id, &plan, SwitchPhase::Failed(error));
            }
        }
        switcher
    }

    fn show(&self, id: Uuid, plan: &Plan, phase: SwitchPhase) {
        let plan = plan.clone();
        let switch = Switch { plan, phase };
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
    fn check(&self, plan: &Plan) -> Result<(), RouteError> {
        if plan.changes.is_empty() && plan.mappings.is_empty() {
            return Err(RouteError::Invalid("There is nothing to switch.".into()));
        }
        let model = self.model.read();
        if plan
            .mappings
            .keys()
            .any(|id| !model.devices.contains_key(id))
        {
            return Err(RouteError::NotFound("device"));
        }
        drop(model);
        let enable = plan.enable_senders.then_some(true);
        let mut inactive = false;
        for (receiver, sender) in &plan.changes {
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

    /// Makes the changes as soon as possible and returns when that is done, or at the time of the
    /// plan.
    pub async fn start(&self, plan: Plan) -> Result<(), RouteError> {
        self.check(&plan)?;
        let id = Uuid::new_v4();
        if let Some(at) = plan.at {
            if at <= millis(SystemTime::now()) {
                return Err(RouteError::Invalid("The time is in the past.".to_owned()));
            }
            self.store
                .save_switch(id, &plan)
                .await
                .map_err(RouteError::Storage)?;
            self.wait(id, plan);
            return Ok(());
        }
        let mut cancellation = self.cancellation(id);
        let result = self.run(id, &plan, &mut cancellation).await;
        self.finished(id);
        self.hide(id);
        result
    }

    fn wait(&self, id: Uuid, plan: Plan) {
        self.show(id, &plan, SwitchPhase::Waiting);
        let mut cancellation = self.cancellation(id);
        let switcher = self.clone();
        tokio::spawn(async move {
            let lead = if plan.is_simultaneous() {
                LEAD
            } else {
                Duration::ZERO
            };
            let start = plan.time().unwrap_or(UNIX_EPOCH) - lead;
            let result = select! {
                _ = sleep_until(start) => switcher.run(id, &plan, &mut cancellation).await,
                _ = cancelled(&mut cancellation) => {
                    switcher.store.remove_switch(id).await;
                    Ok(())
                }
                // resumed after the restart
                _ = switcher.subsys.shutdown_requested() => return,
            };
            switcher.finished(id);
            let phase = match result {
                Ok(()) => return switcher.hide(id),
                Err(RouteError::Incomplete(e)) => SwitchPhase::Incomplete(e),
                Err(e) => SwitchPhase::Failed(e.to_string()),
            };
            warn!("Could not make the scheduled changes: {phase:?}");
            switcher.show(id, &plan, phase);
        });
    }

    async fn run(
        &self,
        id: Uuid,
        plan: &Plan,
        cancellation: &mut watch::Receiver<bool>,
    ) -> Result<(), RouteError> {
        self.show(id, plan, SwitchPhase::Preparing);
        let enable = plan.enable_senders.then_some(true);
        let preparation = if plan.is_simultaneous() {
            Some(self.prepare(&plan.changes, enable).await)
        } else {
            None
        };
        if plan.at.is_some() {
            // from now on, there can't be another attempt after a restart
            self.store.remove_switch(id).await;
        }
        let mut errors = Vec::new();
        if let Some(preparation) = preparation {
            if !self.execute(id, plan, preparation?, cancellation).await? {
                return Ok(());
            }
        } else {
            for (i, (receiver, sender)) in plan.changes.iter().enumerate() {
                if *cancellation.borrow() {
                    return too_late(i > 0);
                }
                let result = match sender {
                    Some(sender) => self.router.connect(*sender, *receiver, enable).await,
                    None => self.router.disconnect(*receiver).await,
                };
                errors.extend(result.err().map(|e| self.describe(*receiver, &e)));
            }
        }
        if !plan.mappings.is_empty() {
            let has_switched = !plan.changes.is_empty();
            if *cancellation.borrow() {
                return too_late(has_switched);
            }
            let mappings = plan.mappings.iter();
            let results = join_all(mappings.map(async |(device, entries)| {
                let result = self.change_mapping(*device, entries, has_switched).await;
                result.err().map(|e| {
                    let model = self.model.read();
                    let label = model.devices.get(device).map(|it| &it.data.core.label);
                    let name = label.cloned().unwrap_or_else(|| device.to_string());
                    format!("Channel mapping of {name}: {e}")
                })
            }));
            errors.extend(results.await.into_iter().flatten());
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(RouteError::Incomplete(errors.join(" ")))
        }
    }

    async fn change_mapping(
        &self,
        device: Uuid,
        entries: &MapEntries,
        has_switched: bool,
    ) -> Result<(), RouteError> {
        let mut attempts = 1;
        loop {
            let result = self.mapper.change(device, entries.clone()).await;
            let is_premature = matches!(result, Err(RouteError::Constraint(_))) && has_switched;
            if !is_premature || attempts == MAPPING_ATTEMPTS {
                return result;
            }
            attempts += 1;
            sleep(MAPPING_INTERVAL).await;
        }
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
            Some(SwitchPhase::Failed(_) | SwitchPhase::Incomplete(_)) => {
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
                    Some(SwitchPhase::Incomplete(e)) => {
                        return Err(RouteError::Incomplete(e.clone()));
                    }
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
        enable: Option<bool>,
    ) -> Result<Preparation, RouteError> {
        // always in the same order, so that two of them can't wait for each other
        let mut guards = Vec::new();
        for receiver in changes.keys() {
            guards.push(self.router.lock(*receiver).await);
        }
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

    /// Makes the devices switch at the given time, or as soon as possible if that is later. Returns
    /// whether they did, otherwise it was cancelled.
    async fn execute(
        &self,
        id: Uuid,
        plan: &Plan,
        preparation: Preparation,
        cancellation: &mut watch::Receiver<bool>,
    ) -> Result<bool, RouteError> {
        if *cancellation.borrow() {
            return Ok(false);
        }
        let receivers = &preparation.receivers;
        let margin = MARGIN + MARGIN_PER_RECEIVER * receivers.len() as u32;
        let earliest = SystemTime::now() + margin;
        let time = plan.time().map_or(earliest, |at| at.max(earliest));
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
        let scheduled = Plan {
            at: Some(millis(time)),
            ..plan.clone()
        };
        self.show(id, &scheduled, SwitchPhase::Scheduled);
        select! {
            _ = sleep_until(time) => {}
            _ = cancelled(cancellation) => {
                return self.withdraw(receivers.iter(), time).await.map(|()| false);
            }
        }
        for it in receivers {
            self.router
                .switched(it.receiver, it.sender, it.device.clone());
        }
        Ok(true)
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
