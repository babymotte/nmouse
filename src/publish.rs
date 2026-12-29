//! Derives what the web UI shows from the model and keeps it up to date in worterbuch.

use crate::{
    connection::{
        client::{Api, DeviceError},
        compat::{self, Compatibility, Properties, format_name},
        endpoint::{EndpointState, is_stale},
        mapping::Mapping,
        monitor::{CounterKind, Status},
        route::{Phase, is_inactive},
        switch::{Switch, SwitchPhase},
    },
    keys,
    model::{Kind, Model, Receiver, Sender, SharedModel, store::Entry},
    presets::{ConnectionDifference, MappingDifference, Preset, Skipped},
};
use nmos_rs::{
    bcp_002_01::v1_0::{GroupHint, GroupId, GroupScope},
    common::{Rational, TaiTimestamp},
    is_04::v1_3::Clock,
    is_08::v1_0::{Input, Output, Parent},
    ms_05_02::v1_0::NcPropertyId,
};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    time::Duration,
};
use tokio::{select, time::sleep};
use tosub::Subsystem;
use tracing::error;
use ts_rs::TS;
use uuid::Uuid;
use worterbuch_client::Worterbuch;

/// Changes tend to come in bursts, e.g. when a device is registered.
const DEBOUNCE: Duration = Duration::from_millis(20);

macro_rules! view {
    ($(#[$meta:meta])* pub struct $name:ident { $($body:tt)* }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Serialize, TS)]
        #[serde(rename_all = "camelCase")]
        #[ts(export, export_to = "../web-ui/src/types/")]
        pub struct $name { $($body)* }
    };
    ($(#[$meta:meta])* pub enum $name:ident { $($body:tt)* }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
        #[serde(rename_all = "camelCase")]
        #[ts(export, export_to = "../web-ui/src/types/")]
        pub enum $name { $($body)* }
    };
}

view! {
    pub struct RegistryView {
        pub connected: bool,
        pub url: Option<String>,
        pub name: Option<String>,
        pub api_version: Option<String>,
        pub error: Option<String>,
    }
}

view! {
    /// The channel mapping of a device.
    pub struct MappingView {
        pub device_id: Uuid,
        /// Why the mapping is not known.
        pub error: Option<String>,
        pub inputs: Vec<InputView>,
        pub outputs: Vec<OutputView>,
    }
}

view! {
    pub struct InputView {
        pub id: String,
        pub name: String,
        pub description: String,
        /// The receiver the channels come from.
        pub receiver_id: Option<Uuid>,
        /// The labels of the channels.
        pub channels: Vec<String>,
        /// Whether the channels can be mapped in any order.
        pub reordering: bool,
        /// The channels can only be mapped in blocks of this size.
        pub block_size: u32,
    }
}

view! {
    pub struct OutputView {
        pub id: String,
        pub name: String,
        pub description: String,
        /// Whether the channels are sent, as opposed to those the device uses itself.
        pub has_source: bool,
        /// The senders the channels go to.
        pub sender_ids: Vec<Uuid>,
        /// The labels of the channels.
        pub channels: Vec<String>,
        /// The inputs that can be mapped to the output, `null` if there are no restrictions.
        pub routable_inputs: Option<Vec<String>>,
        /// Whether channels may have no input.
        pub unroutable: bool,
        /// What each channel gets.
        pub map: Vec<Option<InputChannelView>>,
    }
}

view! {
    pub struct InputChannelView {
        pub input: String,
        pub channel: u32,
    }
}

view! {
    pub enum SwitchState {
        /// Devices don't know about it yet.
        Waiting,
        Preparing,
        Scheduled,
        /// Nothing was changed.
        Failed,
        /// Only a part was changed.
        Incomplete,
    }
}

view! {
    /// Several connections that are changed at the same time.
    pub struct SwitchView {
        pub id: Uuid,
        /// In milliseconds since the UNIX epoch, `null` if it isn't determined yet.
        #[ts(type = "number | null")]
        pub at: Option<u64>,
        pub state: SwitchState,
        pub error: Option<String>,
        /// The senders by receiver, `null` to disconnect it.
        pub changes: BTreeMap<Uuid, Option<Uuid>>,
        /// The devices whose channel mapping is changed afterwards.
        pub mappings: Vec<Uuid>,
        /// The preset it comes from.
        pub name: Option<String>,
    }
}

view! {
    /// A preset and how the current state differs from it.
    pub struct PresetView {
        pub id: Uuid,
        pub name: String,
        /// In milliseconds since the UNIX epoch.
        #[ts(type = "number")]
        pub saved_at: u64,
        /// The number of receivers it contains.
        pub receivers: usize,
        /// The number of channel mappings it contains.
        pub mappings: usize,
        pub connection_differences: Vec<ConnectionDifference>,
        pub mapping_differences: Vec<MappingDifference>,
        /// What can't be recalled.
        pub skipped: Vec<Skipped>,
    }
}

view! {
    pub enum Health {
        Inactive,
        /// Not relevant for this sender or receiver.
        NotUsed,
        Healthy,
        PartiallyHealthy,
        Unhealthy,
        Unknown,
    }
}

view! {
    /// The status of a sender or receiver, as reported by its device.
    pub struct StatusView {
        pub id: Uuid,
        pub health: Health,
        /// May be about a problem in the past.
        pub message: Option<String>,
        pub domains: Vec<DomainView>,
        pub synchronization_source: Option<String>,
        pub counters: Vec<CounterView>,
    }
}

view! {
    pub enum Domain {
        Link,
        /// Whether a receiver gets the packets.
        Connection,
        /// Whether a sender gets rid of the packets.
        Transmission,
        Synchronization,
        /// Whether what a receiver gets is valid.
        Stream,
        /// Whether what a sender is to send is valid.
        Essence,
    }
}

view! {
    pub struct DomainView {
        pub domain: Domain,
        pub health: Health,
        pub message: Option<String>,
        /// How often the status got worse.
        #[ts(type = "number")]
        pub transitions: u64,
    }
}

view! {
    pub struct CounterView {
        pub kind: CounterKindView,
        pub name: String,
        pub description: Option<String>,
        #[ts(type = "number")]
        pub value: u64,
    }
}

view! {
    pub enum CounterKindView {
        LostPackets,
        LatePackets,
        TransmissionErrors,
    }
}

view! {
    pub struct NodeView {
        pub id: Uuid,
        pub label: String,
        pub description: String,
        pub hostname: Option<String>,
        pub href: String,
        pub api_version: String,
        pub fault: Option<String>,
        pub clocks: Vec<ClockView>,
        pub interfaces: Vec<InterfaceView>,
    }
}

view! {
    pub struct ClockView {
        pub name: String,
        /// The PTP grandmaster, `null` for an internal clock.
        pub grandmaster: Option<String>,
        pub locked: bool,
        pub traceable: bool,
    }
}

view! {
    pub struct InterfaceView {
        pub name: String,
        pub port_id: String,
    }
}

view! {
    /// Whether the device's connections can be managed.
    pub enum ControlState {
        Available,
        Unreachable,
        None,
    }
}

view! {
    pub struct DeviceView {
        pub id: Uuid,
        pub node_id: Uuid,
        pub label: String,
        pub description: String,
        #[serde(rename = "type")]
        pub device_type: String,
        pub api_version: String,
        pub fault: Option<String>,
        pub control: ControlState,
        pub control_error: Option<String>,
        /// Why the status of its senders and receivers is not known although it has it.
        pub monitoring_error: Option<String>,
    }
}

view! {
    pub struct LegView {
        pub enabled: bool,
        pub source_ip: Option<String>,
        pub destination_ip: Option<String>,
        pub destination_port: Option<u16>,
    }
}

view! {
    /// What a sender or receiver belongs to according to its manufacturer.
    pub struct GroupView {
        /// The same for all members, which can belong to several devices of a node.
        pub id: String,
        pub name: String,
        /// Tells the senders and the receivers of a group apart.
        pub role: String,
    }
}

view! {
    pub struct SenderView {
        pub id: Uuid,
        pub device_id: Uuid,
        pub label: String,
        pub description: String,
        pub group: Option<GroupView>,
        pub api_version: String,
        pub fault: Option<String>,
        pub transport: String,
        /// `video`, `audio`, `data` or `mux`
        pub format: Option<String>,
        /// What is sent, in short.
        pub summary: String,
        pub channels: Vec<String>,
        /// `null` if not known.
        pub active: Option<bool>,
        pub interfaces: Vec<String>,
        pub legs: Vec<LegView>,
        /// Why the state could not be read from the device.
        pub error: Option<String>,
        /// Refers to `ReceiverView.incompatible`.
        pub signature: String,
    }
}

view! {
    pub struct ReceiverView {
        pub id: Uuid,
        pub device_id: Uuid,
        pub label: String,
        pub description: String,
        pub group: Option<GroupView>,
        pub api_version: String,
        pub fault: Option<String>,
        pub transport: String,
        /// `video`, `audio`, `data` or `mux`
        pub format: String,
        /// What is accepted, in short.
        pub summary: String,
        /// `null` if not known.
        pub active: Option<bool>,
        pub interfaces: Vec<String>,
        pub legs: Vec<LegView>,
        /// Why the state could not be read from the device.
        pub error: Option<String>,
        /// Why senders with a signature can't be received. All others can be tried.
        pub incompatible: BTreeMap<String, String>,
    }
}

view! {
    pub enum RouteState {
        Connected,
        /// Receives something that is not an NMOS sender the registry knows.
        External,
        Pending,
        /// The device accepted the change, but the registry didn't report it.
        Unconfirmed,
        Failed,
        /// To be restored when the sender is available.
        Waiting,
    }
}

view! {
    /// The connection of a receiver. There is none if it isn't connected.
    pub struct RouteView {
        pub receiver_id: Uuid,
        /// The sender the receiver is connected to.
        pub sender_id: Option<Uuid>,
        /// The sender the receiver is to be connected to, if that's not completed.
        pub target_id: Option<Uuid>,
        pub state: RouteState,
        pub error: Option<String>,
        /// The sender changed its address since the receiver was connected.
        pub stale: bool,
    }
}

fn rational(value: Rational) -> String {
    if value.denominator <= 1 {
        value.numerator.to_string()
    } else {
        format!("{:.2}", value.numerator as f64 / value.denominator as f64)
    }
}

fn sender_summary(properties: &Properties) -> String {
    let mut parts = Vec::new();
    let media_type = properties.media_type.as_deref();
    parts.extend(media_type.map(|m| m.split_once('/').map_or(m, |(_, name)| name).to_owned()));
    if let (Some(width), Some(height)) = (properties.frame_width, properties.frame_height) {
        parts.push(format!("{width}×{height}"));
    }
    if let Some(rate) = properties.sample_rate {
        parts.push(format!(
            "{} kHz",
            rate.numerator as f64 / rate.denominator.max(1) as f64 / 1000.0
        ));
    } else if let Some(rate) = properties.grain_rate {
        parts.push(format!("{} fps", rational(rate)));
    }
    parts.extend(properties.channels.map(|c| format!("{c} ch")));
    parts.join(", ")
}

fn group_view(model: &Model, hint: Option<&GroupHint>, device: Uuid) -> Option<GroupView> {
    let hint = hint?;
    let node = match (hint.scope(), model.devices.get(&device)) {
        (_, Some(device)) => device.data.node_id,
        (GroupScope::Device, None) => Uuid::nil(),
        // not known yet
        (GroupScope::Node, None) => return None,
    };
    let id = match hint.group_id(device, node) {
        GroupId::Device { device_id, name } => format!("{device_id}/{name}"),
        GroupId::Node { node_id, name } => format!("{node_id}/{name}"),
    };
    Some(GroupView {
        id,
        name: hint.group().to_owned(),
        role: hint.role().to_owned(),
    })
}

fn legs(state: Option<&EndpointState>) -> Vec<LegView> {
    state
        .iter()
        .flat_map(|s| &s.legs)
        .map(|leg| LegView {
            enabled: leg.enabled,
            source_ip: leg.source_ip.clone(),
            destination_ip: leg.destination_ip.clone(),
            destination_port: leg.destination_port,
        })
        .collect()
}

fn endpoint(model: &Model, id: Uuid) -> (Option<&EndpointState>, Option<&DeviceError>) {
    match model.endpoints.get(&id).map(|e| &e.state) {
        Some(Ok(state)) => (Some(state), None),
        Some(Err(e)) => (None, Some(e)),
        None => (None, None),
    }
}

/// The state of a sender or receiver unless it changed since it was read.
fn current_endpoint(model: &Model, id: Uuid, version: TaiTimestamp) -> Option<&EndpointState> {
    let endpoint = model.endpoints.get(&id)?;
    (endpoint.version == version)
        .then_some(endpoint.state.as_ref().ok())
        .flatten()
}

fn short_transport(transport: &str) -> String {
    transport
        .trim_start_matches("urn:x-nmos:transport:")
        .to_owned()
}

fn sender_view(model: &Model, entry: &Entry<Sender>, properties: &Properties) -> SenderView {
    let sender = &entry.data;
    let (state, error) = endpoint(model, sender.core.id);
    let source = model.flow_of(sender).and_then(|f| model.source_of(f));
    SenderView {
        id: sender.core.id,
        device_id: sender.device_id,
        label: sender.core.label.clone(),
        description: sender.core.description.clone(),
        group: group_view(model, sender.group.as_ref(), sender.device_id),
        api_version: entry.api_version.to_string(),
        fault: entry.fault.clone(),
        transport: short_transport(sender.transport.as_str()),
        format: properties.format.map(|f| format_name(f).to_owned()),
        summary: sender_summary(properties),
        channels: source
            .and_then(|s| s.channels.as_ref())
            .map(|channels| channels.iter().map(|c| c.label.clone()).collect())
            .unwrap_or_default(),
        active: sender.subscription.active.or(state.map(|s| s.enabled)),
        interfaces: sender.interface_bindings.clone(),
        legs: legs(state),
        error: error.map(|e| e.to_string()),
        signature: properties.signature(),
    }
}

fn receiver_view(
    model: &Model,
    entry: &Entry<Receiver>,
    signatures: &BTreeMap<String, Properties>,
) -> ReceiverView {
    let receiver = &entry.data;
    let (state, error) = endpoint(model, receiver.core.id);
    let summary = match &receiver.caps.media_types {
        Some(types) => {
            let types: Vec<_> = types
                .iter()
                .map(|m| {
                    m.as_str()
                        .split_once('/')
                        .map_or(m.as_str(), |(_, name)| name)
                })
                .collect();
            types.join(", ")
        }
        None => String::new(),
    };
    ReceiverView {
        id: receiver.core.id,
        device_id: receiver.device_id,
        label: receiver.core.label.clone(),
        description: receiver.core.description.clone(),
        group: group_view(model, receiver.group.as_ref(), receiver.device_id),
        api_version: entry.api_version.to_string(),
        fault: entry.fault.clone(),
        transport: short_transport(receiver.transport.as_str()),
        format: format_name(receiver.format).to_owned(),
        summary,
        active: receiver.subscription.active.or(state.map(|s| s.enabled)),
        interfaces: receiver.interface_bindings.clone(),
        legs: legs(state),
        error: error.map(|e| e.to_string()),
        incompatible: signatures
            .iter()
            .filter_map(
                |(signature, sender)| match compat::check(sender, receiver) {
                    Compatibility::Incompatible(reason) => Some((signature.clone(), reason)),
                    _ => None,
                },
            )
            .collect(),
    }
}

/// Whether the sender changed its address since the receiver was connected.
pub fn is_outdated(model: &Model, receiver: &Receiver) -> bool {
    let is_stale = |sender: Uuid| {
        // an inactive sender doesn't necessarily know its address
        if is_inactive(model, sender) {
            return None;
        }
        let version = model.senders.get(&sender)?.data.core.version;
        let sender = current_endpoint(model, sender, version)?;
        let receiver = current_endpoint(model, receiver.core.id, receiver.core.version)?;
        Some(is_stale(sender, receiver))
    };
    let sender = receiver.connected_to();
    sender.and_then(is_stale).unwrap_or(false)
}

fn route_view(model: &Model, receiver: &Receiver) -> Option<RouteView> {
    let id = receiver.core.id;
    let sender_id = receiver.connected_to();
    let operation = model.operations.get(&id);
    let (state, error) = match operation.map(|o| &o.phase) {
        Some(Phase::Sending | Phase::Sent) => (RouteState::Pending, None),
        Some(Phase::Unconfirmed) => (RouteState::Unconfirmed, None),
        Some(Phase::Failed(e)) => (RouteState::Failed, Some(e.clone())),
        Some(Phase::WaitingForSender) => (RouteState::Waiting, None),
        None => match sender_id {
            Some(sender) if model.senders.contains_key(&sender) => (RouteState::Connected, None),
            None if receiver.subscription.active != Some(true) => return None,
            _ => (RouteState::External, None),
        },
    };
    Some(RouteView {
        receiver_id: id,
        sender_id,
        target_id: operation.and_then(|o| o.target),
        state,
        error,
        stale: is_outdated(model, receiver),
    })
}

type Views = BTreeMap<String, Value>;

fn views(model: &Model) -> Views {
    let mut views = Views::new();
    let mut add = |key: String, view: Result<Value, serde_json::Error>| match view {
        Ok(view) => drop(views.insert(format!("{}/{key}", keys::STATE), view)),
        Err(e) => error!("Could not serialize {key}: {e}"),
    };

    let registry = &model.registry;
    add(
        "registry".to_owned(),
        serde_json::to_value(RegistryView {
            connected: registry.connected,
            url: registry.url.clone(),
            name: registry.name.clone(),
            api_version: registry.api_version.clone(),
            error: registry.error.clone(),
        }),
    );

    for (id, entry) in &model.nodes {
        let node = &entry.data;
        let clocks = node.clocks.iter().map(|clock| ClockView {
            name: clock.name().to_string(),
            grandmaster: match clock {
                Clock::Ptp(ptp) => Some(ptp.gmid.to_string()),
                Clock::Internal(_) => None,
            },
            locked: matches!(clock, Clock::Ptp(ptp) if ptp.locked),
            traceable: matches!(clock, Clock::Ptp(ptp) if ptp.traceable),
        });
        let interfaces = node.interfaces.iter().map(|interface| InterfaceView {
            name: interface.name.clone(),
            port_id: interface.port_id.clone(),
        });
        let view = NodeView {
            id: *id,
            label: node.core.label.clone(),
            description: node.core.description.clone(),
            hostname: node.hostname.clone(),
            href: node.href.clone(),
            api_version: entry.api_version.to_string(),
            fault: entry.fault.clone(),
            clocks: clocks.collect(),
            interfaces: interfaces.collect(),
        };
        add(format!("nodes/{id}"), serde_json::to_value(view));
    }

    // a device is as reachable as its senders and receivers
    let mut control_errors: BTreeMap<Uuid, &DeviceError> = BTreeMap::new();
    for (id, endpoint) in &model.endpoints {
        if let (Err(e @ (DeviceError::Unreachable(_) | DeviceError::NoControl(_))), Some(device)) =
            (&endpoint.state, model.device_of(*id))
        {
            control_errors.insert(device.core.id, e);
        }
    }
    for (id, entry) in &model.devices {
        let device = &entry.data;
        let error = control_errors.get(id);
        let view = DeviceView {
            id: *id,
            node_id: device.node_id,
            label: device.core.label.clone(),
            description: device.core.description.clone(),
            device_type: device
                .device_type
                .trim_start_matches("urn:x-nmos:device:")
                .to_owned(),
            api_version: entry.api_version.to_string(),
            fault: entry.fault.clone(),
            control: match error {
                Some(DeviceError::Unreachable(_)) => ControlState::Unreachable,
                _ if Api::Connection.is_offered_by(device) => ControlState::Available,
                _ => ControlState::None,
            },
            control_error: error.map(|e| e.to_string()),
            monitoring_error: model.monitoring_errors.get(id).map(|e| e.to_string()),
        };
        add(format!("devices/{id}"), serde_json::to_value(view));
    }

    let mut senders_by_source: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    if !model.mappings.is_empty() {
        for (id, entry) in &model.senders {
            if let Some(flow) = model.flow_of(&entry.data) {
                let senders = senders_by_source.entry(flow.source_id).or_default();
                senders.push(*id);
            }
        }
        for senders in senders_by_source.values_mut() {
            senders.sort();
        }
    }
    for (id, mapping) in &model.mappings {
        let device = model.devices.get(id);
        if device.is_some_and(|e| Api::ChannelMapping.is_offered_by(&e.data)) {
            let view = mapping_view(*id, mapping, &senders_by_source);
            add(format!("mappings/{id}"), serde_json::to_value(view));
        }
    }

    for (id, switch) in &model.switches {
        let view = switch_view(*id, switch);
        add(format!("switches/{id}"), serde_json::to_value(view));
    }
    for (id, preset) in &model.presets {
        let view = preset_view(model, *id, preset);
        add(format!("presets/{id}"), serde_json::to_value(view));
    }
    for (id, status) in &model.statuses {
        if model.senders.contains_key(id) || model.receivers.contains_key(id) {
            let view = status_view(*id, status);
            add(format!("statuses/{id}"), serde_json::to_value(view));
        }
    }

    let mut signatures = BTreeMap::new();
    for (id, entry) in &model.senders {
        let properties = Properties::of(&entry.data, model);
        let view = sender_view(model, entry, &properties);
        add(format!("senders/{id}"), serde_json::to_value(view));
        signatures.insert(properties.signature(), properties);
    }
    for (id, entry) in &model.receivers {
        let view = receiver_view(model, entry, &signatures);
        add(format!("receivers/{id}"), serde_json::to_value(view));
        if let Some(route) = route_view(model, &entry.data) {
            add(format!("routes/{id}"), serde_json::to_value(route));
        }
    }
    views
}

fn switch_view(id: Uuid, switch: &Switch) -> SwitchView {
    let (state, error) = match &switch.phase {
        SwitchPhase::Waiting => (SwitchState::Waiting, None),
        SwitchPhase::Preparing => (SwitchState::Preparing, None),
        SwitchPhase::Scheduled => (SwitchState::Scheduled, None),
        SwitchPhase::Failed(e) => (SwitchState::Failed, Some(e.clone())),
        SwitchPhase::Incomplete(e) => (SwitchState::Incomplete, Some(e.clone())),
    };
    SwitchView {
        id,
        at: switch.plan.at,
        state,
        error,
        changes: switch.plan.changes.clone(),
        mappings: switch.plan.mappings.keys().copied().collect(),
        name: switch.plan.name.clone(),
    }
}

fn preset_view(model: &Model, id: Uuid, preset: &Preset) -> PresetView {
    let differences = preset.differences(model);
    PresetView {
        id,
        name: preset.name.clone(),
        saved_at: preset.saved_at,
        receivers: preset.receivers.len(),
        mappings: preset.mappings.len(),
        connection_differences: differences.connections,
        mapping_differences: differences.mappings,
        skipped: differences.skipped,
    }
}

fn status_view(id: Uuid, status: &Status) -> StatusView {
    let property = |level, index| status.properties.get(&NcPropertyId::new(level, index));
    let text = |level, index| {
        let text = property(level, index)?.as_str()?.trim();
        (!text.is_empty()).then(|| text.to_owned())
    };
    let health = |level, index, neutral| match property(level, index).and_then(Value::as_u64) {
        Some(0) => neutral,
        Some(1) => Health::Healthy,
        Some(2) => Health::PartiallyHealthy,
        Some(3) => Health::Unhealthy,
        _ => Health::Unknown,
    };
    // each status is followed by its message and its counter
    let domain = |domain, index, neutral| DomainView {
        domain,
        health: health(4, index, neutral),
        message: text(4, index + 1),
        transitions: property(4, index + 2)
            .and_then(Value::as_u64)
            .unwrap_or_default(),
    };
    let (transport, content) = if status.kind == Kind::Sender {
        (Domain::Transmission, Domain::Essence)
    } else {
        (Domain::Connection, Domain::Stream)
    };
    let counters = status.counters.iter().flat_map(|(kind, counters)| {
        counters.iter().map(|counter| CounterView {
            kind: match kind {
                CounterKind::Lost => CounterKindView::LostPackets,
                CounterKind::Late => CounterKindView::LatePackets,
                CounterKind::TransmissionError => CounterKindView::TransmissionErrors,
            },
            name: counter.name.clone(),
            description: counter.description.clone(),
            value: counter.value,
        })
    });
    StatusView {
        id,
        health: health(3, 1, Health::Inactive),
        message: text(3, 2),
        domains: vec![
            domain(Domain::Link, 1, Health::Unknown),
            domain(transport, 4, Health::Inactive),
            domain(Domain::Synchronization, 7, Health::NotUsed),
            domain(content, 11, Health::Inactive),
        ],
        synchronization_source: text(4, 10),
        counters: counters.collect(),
    }
}

fn mapping_view(
    device_id: Uuid,
    mapping: &Mapping,
    senders_by_source: &HashMap<Uuid, Vec<Uuid>>,
) -> MappingView {
    let state = match &mapping.state {
        Ok(state) => state,
        Err(e) => {
            return MappingView {
                device_id,
                error: Some(e.to_string()),
                inputs: Vec::new(),
                outputs: Vec::new(),
            };
        }
    };
    let name = |name: &str, id: &str| if name.is_empty() { id } else { name }.to_owned();
    let input = |(id, input): (&String, &Input)| InputView {
        id: id.clone(),
        name: name(&input.properties.name, id),
        description: input.properties.description.clone(),
        receiver_id: match input.parent {
            Parent::Receiver(id) => Some(id),
            _ => None,
        },
        channels: input.channels.iter().map(|c| c.label.clone()).collect(),
        reordering: input.caps.reordering,
        block_size: input.caps.block_size.get(),
    };
    let output = |(id, output): (&String, &Output)| {
        let map = state.map.get(id);
        let source = |channel: u32| {
            let source = map?.get(&channel)?.source.as_ref()?;
            Some(InputChannelView {
                input: source.input.clone(),
                channel: source.channel_index,
            })
        };
        let routable = output.caps.routable_inputs.as_ref();
        OutputView {
            id: id.clone(),
            name: name(&output.properties.name, id),
            description: output.properties.description.clone(),
            has_source: output.source_id.is_some(),
            sender_ids: output
                .source_id
                .and_then(|source| senders_by_source.get(&source).cloned())
                .unwrap_or_default(),
            channels: output.channels.iter().map(|c| c.label.clone()).collect(),
            routable_inputs: routable.map(|ids| ids.iter().flatten().cloned().collect()),
            unroutable: routable.is_none_or(|ids| ids.contains(&None)),
            map: (0..output.channels.len() as u32).map(source).collect(),
        }
    };
    MappingView {
        device_id,
        error: None,
        inputs: state.io.inputs.iter().map(input).collect(),
        outputs: state.io.outputs.iter().map(output).collect(),
    }
}

pub async fn run(subsys: Subsystem, model: SharedModel, wb: Worterbuch) {
    let mut changes = model.subscribe();
    let mut published = Views::new();
    loop {
        changes.borrow_and_update();
        let current = views(&model.read());
        for (key, view) in &current {
            if published.get(key) != Some(view)
                && let Err(e) = wb.set_generic(key.clone(), view.clone()).await
            {
                error!("Could not publish {key}: {e}");
            }
        }
        for key in published.keys().filter(|key| !current.contains_key(*key)) {
            if let Err(e) = wb.delete_generic(key.clone()).await {
                error!("Could not remove {key}: {e}");
            }
        }
        published = current;
        select! {
            changed = changes.changed() => if changed.is_err() { break },
            _ = subsys.shutdown_requested() => break,
        }
        sleep(DEBOUNCE).await;
    }
}
