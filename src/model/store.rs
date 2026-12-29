//! The state of everything nmouse knows. It is the only authority; what the web UI sees is derived
//! from it.

use super::{
    parse::{Kind, Resource, id_of, parse},
    resources::{Device, Flow, Node, Receiver, Sender, Source},
};
use crate::connection::{
    client::DeviceError, endpoint::Endpoint, mapping::Mapping, monitor::Status,
    route::RouteOperation, switch::Switch,
};
use crate::presets::Preset;
use nmos_rs::common::ApiVersion;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, RwLock, RwLockReadGuard},
};
use tokio::sync::{mpsc, watch};
use tracing::{debug, warn};
use uuid::Uuid;

/// Where a change of a resource comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// It happened just now.
    Live,
    /// It was found when synchronizing with the registry and happened at some time before.
    Sync,
}

/// What matters for restoring routes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    ReceiverAdded(Uuid, Origin),
    ReceiverUpdated(Uuid),
    ReceiverRemoved(Uuid),
    SenderChanged(Uuid),
    DeviceChanged,
    /// A user asked for a receiver to be connected to a sender or to be disconnected.
    RouteRequested(Uuid, Option<Uuid>),
    /// All receivers and senders the registry has are known.
    Synchronized,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct RegistryStatus {
    pub connected: bool,
    pub url: Option<String>,
    pub name: Option<String>,
    pub api_version: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Entry<T> {
    pub data: T,
    pub raw: Value,
    pub api_version: ApiVersion,
    /// Why the resource is considered faulty.
    pub fault: Option<String>,
}

pub type Entries<T> = HashMap<Uuid, Entry<T>>;

#[derive(Debug, Default)]
pub struct Model {
    pub registry: RegistryStatus,
    pub nodes: Entries<Node>,
    pub devices: Entries<Device>,
    pub sources: Entries<Source>,
    pub flows: Entries<Flow>,
    pub senders: Entries<Sender>,
    pub receivers: Entries<Receiver>,
    /// The IS-05 state of senders and receivers.
    pub endpoints: HashMap<Uuid, Endpoint>,
    /// The channel mappings by device, only of those with IS-08.
    pub mappings: HashMap<Uuid, Mapping>,
    /// What the monitors of senders and receivers report, only of those that have one.
    pub statuses: HashMap<Uuid, Status>,
    /// Why devices that offer the control protocol can't be monitored.
    pub monitoring_errors: HashMap<Uuid, DeviceError>,
    /// Ongoing and failed changes of routes by receiver.
    pub operations: BTreeMap<Uuid, RouteOperation>,
    /// Changes of several routes at once that are not completed.
    pub switches: BTreeMap<Uuid, Switch>,
    pub presets: BTreeMap<Uuid, Preset>,
}

impl Model {
    pub fn ids(&self, kind: Kind) -> Vec<Uuid> {
        match kind {
            Kind::Node => self.nodes.keys().copied().collect(),
            Kind::Device => self.devices.keys().copied().collect(),
            Kind::Source => self.sources.keys().copied().collect(),
            Kind::Flow => self.flows.keys().copied().collect(),
            Kind::Sender => self.senders.keys().copied().collect(),
            Kind::Receiver => self.receivers.keys().copied().collect(),
        }
    }

    pub fn raw(&self, kind: Kind, id: Uuid) -> Option<&Value> {
        match kind {
            Kind::Node => self.nodes.get(&id).map(|e| &e.raw),
            Kind::Device => self.devices.get(&id).map(|e| &e.raw),
            Kind::Source => self.sources.get(&id).map(|e| &e.raw),
            Kind::Flow => self.flows.get(&id).map(|e| &e.raw),
            Kind::Sender => self.senders.get(&id).map(|e| &e.raw),
            Kind::Receiver => self.receivers.get(&id).map(|e| &e.raw),
        }
    }

    /// The device of a sender or receiver.
    pub fn device_of(&self, endpoint: Uuid) -> Option<&Device> {
        let device = self
            .senders
            .get(&endpoint)
            .map(|e| e.data.device_id)
            .or_else(|| self.receivers.get(&endpoint).map(|e| e.data.device_id))?;
        self.devices.get(&device).map(|e| &e.data)
    }

    pub fn flow_of(&self, sender: &Sender) -> Option<&Flow> {
        self.flows.get(&sender.flow_id?).map(|e| &e.data)
    }

    pub fn source_of(&self, flow: &Flow) -> Option<&Source> {
        self.sources.get(&flow.source_id).map(|e| &e.data)
    }

    fn insert(
        &mut self,
        resource: Resource,
        raw: Value,
        version: ApiVersion,
        fault: Option<String>,
    ) {
        macro_rules! insert {
            ($map:ident, $data:ident) => {
                self.$map.insert(
                    $data.core.id,
                    Entry {
                        data: $data,
                        raw,
                        api_version: version,
                        fault,
                    },
                )
            };
        }
        match resource {
            Resource::Node(it) => drop(insert!(nodes, it)),
            Resource::Device(it) => drop(insert!(devices, it)),
            Resource::Source(it) => drop(insert!(sources, it)),
            Resource::Flow(it) => drop(insert!(flows, it)),
            Resource::Sender(it) => drop(insert!(senders, it)),
            Resource::Receiver(it) => drop(insert!(receivers, it)),
        }
    }

    fn remove(&mut self, kind: Kind, id: Uuid) -> bool {
        match kind {
            Kind::Node => self.nodes.remove(&id).is_some(),
            Kind::Device => {
                self.mappings.remove(&id);
                self.devices.remove(&id).is_some()
            }
            Kind::Source => self.sources.remove(&id).is_some(),
            Kind::Flow => self.flows.remove(&id).is_some(),
            Kind::Sender => {
                self.endpoints.remove(&id);
                self.senders.remove(&id).is_some()
            }
            Kind::Receiver => {
                self.endpoints.remove(&id);
                self.operations.remove(&id);
                self.receivers.remove(&id).is_some()
            }
        }
    }
}

/// The model, shared by all parts of the application.
#[derive(Clone)]
pub struct SharedModel {
    model: Arc<RwLock<Model>>,
    changed: watch::Sender<()>,
    changes: mpsc::UnboundedSender<Change>,
}

impl SharedModel {
    /// Creates an empty model. The receiver gets the changes of senders and receivers in order.
    pub fn new() -> (Self, mpsc::UnboundedReceiver<Change>) {
        let (changes, rx) = mpsc::unbounded_channel();
        (
            Self {
                model: Arc::default(),
                changed: watch::Sender::new(()),
                changes,
            },
            rx,
        )
    }

    /// Never hold this across an `await`.
    pub fn read(&self) -> RwLockReadGuard<'_, Model> {
        self.model.read().expect("model lock is never poisoned")
    }

    /// Changes the model and lets everyone who is interested know.
    pub fn update<T>(&self, change: impl FnOnce(&mut Model) -> T) -> T {
        let result = change(&mut self.model.write().expect("model lock is never poisoned"));
        self.changed.send_replace(());
        result
    }

    /// Notified of any change of the model.
    pub fn subscribe(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }

    /// Takes in a resource the way the registry has it now. Returns its ID if it has one.
    pub fn upsert(
        &self,
        kind: Kind,
        queried: ApiVersion,
        raw: Value,
        origin: Origin,
    ) -> Option<Uuid> {
        let Some(id) = id_of(&raw) else {
            warn!(
                "Ignoring a resource in /{} without a valid ID.",
                kind.path()
            );
            return None;
        };
        let parsed = match parse(kind, queried, &raw) {
            Ok(parsed) => parsed,
            Err(e) => {
                warn!("Ignoring faulty resource /{}/{id}: {e}", kind.path());
                // what was known about it before is outdated
                self.remove(kind, id);
                return Some(id);
            }
        };
        let fault = parsed.fault.map(|fault| fault.to_string());
        let known = self.read().raw(kind, id).cloned();
        if known.as_ref() == Some(&raw) {
            return Some(id);
        }
        if let Some(fault) = &fault {
            warn!(
                "Resource /{}/{id} is faulty, it only conforms to {} although it has newer attributes: {fault}",
                kind.path(),
                parsed.version
            );
        }
        debug!("/{}/{id} changed.", kind.path());
        self.update(|model| {
            model.insert(parsed.resource, raw, parsed.version, fault);
            if kind == Kind::Receiver {
                RouteOperation::settle(model, id);
            }
        });
        match (kind, known) {
            (Kind::Receiver, None) => self.notify(Change::ReceiverAdded(id, origin)),
            (Kind::Receiver, Some(_)) => self.notify(Change::ReceiverUpdated(id)),
            (Kind::Sender, _) => self.notify(Change::SenderChanged(id)),
            (Kind::Device, _) => self.notify(Change::DeviceChanged),
            _ => {}
        }
        Some(id)
    }

    pub fn remove(&self, kind: Kind, id: Uuid) {
        if self.read().raw(kind, id).is_none() {
            return;
        }
        debug!("/{}/{id} was removed.", kind.path());
        self.update(|model| model.remove(kind, id));
        if kind == Kind::Receiver {
            self.notify(Change::ReceiverRemoved(id));
        }
    }

    pub fn notify(&self, change: Change) {
        // fails while shutting down only
        self.changes.send(change).ok();
    }
}
