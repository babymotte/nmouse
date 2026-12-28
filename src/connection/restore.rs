//! Remembers which sender each receiver is connected to, and connects receivers again that come back
//! without their connection, e.g. after a restart. Only active if the settings say so.
//!
//! The devices are what decides: whenever a receiver's connection changes while it is there, no
//! matter who changed it, that's what is remembered.

use super::route::{Phase, RouteOperation, Router, is_inactive};
use crate::{
    model::{Change, Model, Origin, SharedModel},
    settings::{IdleSenderPolicy, Settings, SettingsStore},
};
use std::collections::{BTreeMap, HashSet};
use tokio::{
    select,
    sync::{mpsc, watch},
};
use tosub::Subsystem;
use tracing::{info, warn};
use uuid::Uuid;

/// Senders by receiver.
pub type Routes = BTreeMap<Uuid, Uuid>;

#[derive(Debug, Default)]
struct Memory {
    routes: Routes,
    /// Remembered receivers that are not there.
    gone: HashSet<Uuid>,
    /// Receivers that are back, but whose sender isn't available.
    waiting: HashSet<Uuid>,
}

impl Memory {
    fn record(&mut self, receiver: Uuid, model: &Model) {
        let sender = model
            .receivers
            .get(&receiver)
            .and_then(|r| r.data.connected_to());
        match sender {
            Some(sender) => self.routes.insert(receiver, sender),
            None => self.routes.remove(&receiver),
        };
    }

    fn record_all(&mut self, model: &Model) {
        for receiver in model.receivers.keys() {
            if !self.waiting.contains(receiver) {
                self.record(*receiver, model);
            }
        }
    }

    fn handle(&mut self, change: &Change, model: &Model) {
        match change {
            Change::ReceiverAdded(id, origin) => {
                let returned = self.gone.remove(id) && *origin == Origin::Live;
                let connected = model
                    .receivers
                    .get(id)
                    .is_some_and(|r| r.data.connected_to().is_some());
                if returned && !connected && self.routes.contains_key(id) {
                    self.waiting.insert(*id);
                } else {
                    self.record(*id, model);
                }
            }
            Change::ReceiverUpdated(id) => {
                let connected = model
                    .receivers
                    .get(id)
                    .is_some_and(|r| r.data.connected_to().is_some());
                if connected {
                    self.waiting.remove(id);
                }
                if !self.waiting.contains(id) {
                    self.record(*id, model);
                }
            }
            Change::ReceiverRemoved(id) => {
                self.waiting.remove(id);
                if self.routes.contains_key(id) {
                    self.gone.insert(*id);
                }
            }
            Change::RouteRequested(id, target) => {
                self.waiting.remove(id);
                if target.is_none() {
                    self.routes.remove(id);
                }
            }
            Change::Synchronized => {
                self.gone.extend(
                    self.routes
                        .keys()
                        .filter(|id| !model.receivers.contains_key(id)),
                );
            }
            Change::SenderChanged(_) | Change::DeviceChanged => {}
        }
    }

    /// The routes that can be restored now. Each is only returned once.
    fn due(&mut self, model: &Model, policy: IdleSenderPolicy) -> Vec<(Uuid, Uuid)> {
        let due: Vec<_> = self
            .waiting
            .iter()
            .filter_map(|receiver| Some((*receiver, *self.routes.get(receiver)?)))
            .filter(|(receiver, sender)| {
                model.device_of(*receiver).is_some()
                    && model.device_of(*sender).is_some()
                    // nobody is there to be asked
                    && (policy == IdleSenderPolicy::Enable || !is_inactive(model, *sender))
            })
            .collect();
        for (receiver, _) in &due {
            self.waiting.remove(receiver);
        }
        due
    }
}

pub async fn run(
    subsys: Subsystem,
    model: SharedModel,
    router: Router,
    store: SettingsStore,
    mut changes: mpsc::UnboundedReceiver<Change>,
) {
    let mut settings: watch::Receiver<Settings> = store.subscribe();
    let mut enabled = settings.borrow_and_update().restore_routes;
    let mut memory = Memory::default();
    if enabled {
        memory.routes = store.load_routes().await;
    }
    let mut stored = memory.routes.clone();
    loop {
        select! {
            change = changes.recv() => {
                let Some(change) = change else { break };
                if enabled {
                    memory.handle(&change, &model.read());
                }
            }
            changed = settings.changed() => {
                if changed.is_err() {
                    break;
                }
                let wanted = settings.borrow_and_update().restore_routes;
                if wanted != enabled {
                    enabled = wanted;
                    memory = Memory::default();
                    if enabled {
                        memory.record_all(&model.read());
                    }
                }
            }
            _ = subsys.shutdown_requested() => break,
        }
        let policy = settings.borrow().idle_sender;
        let due = memory.due(&model.read(), policy);
        show_waiting(&model, &memory);
        for (receiver, sender) in due {
            info!("Restoring the connection of receiver {receiver} to sender {sender} …");
            let router = router.clone();
            tokio::spawn(async move {
                if let Err(e) = router.connect(sender, receiver, None).await {
                    warn!("Could not restore the connection of receiver {receiver}: {e}");
                    router.report_failure(receiver, sender, &e);
                }
            });
        }
        if memory.routes != stored {
            store.save_routes(&stored, &memory.routes).await;
            stored = memory.routes.clone();
        }
    }
}

/// Makes the routes that are waiting for their sender visible.
fn show_waiting(model: &SharedModel, memory: &Memory) {
    let waiting = |o: &RouteOperation| o.phase == Phase::WaitingForSender;
    let current: Routes = model
        .read()
        .operations
        .iter()
        .filter(|(_, o)| waiting(o))
        .filter_map(|(receiver, o)| Some((*receiver, o.target?)))
        .collect();
    let wanted: Routes = memory
        .waiting
        .iter()
        .filter_map(|receiver| Some((*receiver, *memory.routes.get(receiver)?)))
        .collect();
    if current == wanted {
        return;
    }
    model.update(|m| {
        m.operations.retain(|_, o| !waiting(o));
        for (receiver, sender) in wanted {
            m.operations
                .entry(receiver)
                .or_insert_with(|| RouteOperation::new(Some(sender), Phase::WaitingForSender));
        }
    });
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::model::Kind;
    use nmos_rs::is_04::v1_3::API_VERSION;
    use serde_json::json;

    const DEVICE: Uuid = Uuid::from_u128(1);
    const SENDER: Uuid = Uuid::from_u128(2);
    const OTHER: Uuid = Uuid::from_u128(3);
    const RECEIVER: Uuid = Uuid::from_u128(4);

    struct Setup {
        model: SharedModel,
        changes: mpsc::UnboundedReceiver<Change>,
        memory: Memory,
        version: u32,
    }

    impl Setup {
        fn new() -> Self {
            let (model, changes) = SharedModel::new();
            let mut setup = Self {
                model,
                changes,
                memory: Memory::default(),
                version: 0,
            };
            setup.put(
                Kind::Device,
                json!({
                    "id": DEVICE, "type": "urn:x-nmos:device:generic", "node_id": DEVICE,
                    "senders": [], "receivers": [], "controls": []
                }),
                Origin::Sync,
            );
            setup.sender(SENDER, true);
            setup.sender(OTHER, true);
            setup.receiver(Some(SENDER), Origin::Sync);
            setup.model.notify(Change::Synchronized);
            setup
        }

        fn put(&mut self, kind: Kind, mut resource: serde_json::Value, origin: Origin) {
            self.version += 1;
            resource["version"] = json!(format!("{}:0", self.version));
            resource["label"] = json!("");
            resource["description"] = json!("");
            resource["tags"] = json!({});
            self.model.upsert(kind, API_VERSION, resource, origin);
        }

        fn sender(&mut self, id: Uuid, active: bool) {
            self.put(
                Kind::Sender,
                json!({
                    "id": id, "device_id": DEVICE, "flow_id": null, "manifest_href": null,
                    "transport": "urn:x-nmos:transport:rtp.mcast", "interface_bindings": [],
                    "subscription": { "active": active, "receiver_id": null }
                }),
                Origin::Live,
            );
        }

        fn receiver(&mut self, sender: Option<Uuid>, origin: Origin) {
            self.put(
                Kind::Receiver,
                json!({
                    "id": RECEIVER, "device_id": DEVICE, "format": "urn:x-nmos:format:audio",
                    "transport": "urn:x-nmos:transport:rtp", "interface_bindings": [], "caps": {},
                    "subscription": { "active": sender.is_some(), "sender_id": sender }
                }),
                origin,
            );
        }

        fn remove(&mut self, kind: Kind, id: Uuid) {
            self.model.remove(kind, id);
        }

        fn due(&mut self) -> Vec<(Uuid, Uuid)> {
            self.due_with(IdleSenderPolicy::Ask)
        }

        fn due_with(&mut self, policy: IdleSenderPolicy) -> Vec<(Uuid, Uuid)> {
            while let Ok(change) = self.changes.try_recv() {
                self.memory.handle(&change, &self.model.read());
            }
            self.memory.due(&self.model.read(), policy)
        }
    }

    #[test]
    fn returning_receiver_is_connected_once() {
        let mut setup = Setup::new();
        assert_eq!(setup.due(), []);
        setup.remove(Kind::Receiver, RECEIVER);
        assert_eq!(setup.due(), []);
        setup.receiver(None, Origin::Live);
        assert_eq!(setup.due(), [(RECEIVER, SENDER)]);
        assert_eq!(setup.due(), []);
    }

    #[test]
    fn receiver_that_kept_its_connection_is_left_alone() {
        let mut setup = Setup::new();
        setup.due();
        setup.remove(Kind::Receiver, RECEIVER);
        setup.due();
        setup.receiver(Some(OTHER), Origin::Live);
        assert_eq!(setup.due(), []);
        assert_eq!(setup.memory.routes[&RECEIVER], OTHER);
    }

    #[test]
    fn changes_by_others_are_respected() {
        let mut setup = Setup::new();
        setup.due();
        setup.receiver(None, Origin::Live);
        assert_eq!(setup.due(), []);
        setup.remove(Kind::Receiver, RECEIVER);
        setup.due();
        setup.receiver(None, Origin::Live);
        assert_eq!(setup.due(), []);
    }

    #[test]
    fn state_found_when_synchronizing_wins() {
        let mut setup = Setup::new();
        setup.due();
        setup.remove(Kind::Receiver, RECEIVER);
        setup.due();
        setup.receiver(None, Origin::Sync);
        assert_eq!(setup.due(), []);
        assert!(setup.memory.routes.is_empty());
    }

    #[test]
    fn remembered_receiver_missing_at_the_start_is_restored_later() {
        let mut setup = Setup::new();
        setup.remove(Kind::Receiver, RECEIVER);
        while setup.changes.try_recv().is_ok() {}
        setup.memory.routes.insert(RECEIVER, SENDER);
        setup.model.notify(Change::Synchronized);
        assert_eq!(setup.due(), []);
        setup.receiver(None, Origin::Live);
        assert_eq!(setup.due(), [(RECEIVER, SENDER)]);
    }

    #[test]
    fn restoring_waits_for_the_sender() {
        let mut setup = Setup::new();
        setup.due();
        setup.remove(Kind::Receiver, RECEIVER);
        setup.remove(Kind::Sender, SENDER);
        setup.due();
        setup.receiver(None, Origin::Live);
        assert_eq!(setup.due(), []);
        // an unrelated change doesn't end the wait
        setup.receiver(None, Origin::Live);
        setup.sender(SENDER, false);
        assert_eq!(setup.due(), []);
        setup.sender(SENDER, true);
        assert_eq!(setup.due(), [(RECEIVER, SENDER)]);
    }

    #[test]
    fn inactive_sender_is_enabled_if_the_policy_says_so() {
        let mut setup = Setup::new();
        setup.due();
        setup.sender(SENDER, false);
        setup.remove(Kind::Receiver, RECEIVER);
        setup.due();
        setup.receiver(None, Origin::Live);
        assert_eq!(setup.due_with(IdleSenderPolicy::Never), []);
        assert_eq!(
            setup.due_with(IdleSenderPolicy::Enable),
            [(RECEIVER, SENDER)]
        );
    }

    #[test]
    fn disconnecting_ends_the_wait() {
        let mut setup = Setup::new();
        setup.due();
        setup.remove(Kind::Sender, SENDER);
        setup.remove(Kind::Receiver, RECEIVER);
        setup.due();
        setup.receiver(None, Origin::Live);
        setup.due();
        setup.model.notify(Change::RouteRequested(RECEIVER, None));
        setup.sender(SENDER, true);
        assert_eq!(setup.due(), []);
    }
}
