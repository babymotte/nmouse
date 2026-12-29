//! Connects receivers to senders and disconnects them.

use super::{
    Locks,
    client::{ConnectionClient, DeviceError},
    compat::{self, Compatibility, Properties},
};
use crate::{
    model::{Change, Device, Kind, Model, Receiver, Sender, SharedModel},
    settings::{IdleSenderPolicy, Settings},
};
use nmos_rs::is_05::v1_1::{
    ActivationRequest, ConstraintError, Constraints, ReceiverPatch, SenderPatch, TransportFile,
    TransportParams, Violation,
};
use serde_json::{Value, json};
use std::{collections::HashSet, net::Ipv4Addr, time::Duration};
use thiserror::Error;
use tokio::{sync::watch, time::sleep};
use tracing::{info, warn};
use uuid::Uuid;

/// How long the registry may take to report a change after the device accepted it.
const CONFIRMATION_TIMEOUT: Duration = Duration::from_secs(10);
/// How late a device may make a scheduled change.
const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(3);
/// How often to ask for the transport file of a sender that has just been enabled.
const TRANSPORT_FILE_ATTEMPTS: u32 = 5;
const TRANSPORT_FILE_INTERVAL: Duration = Duration::from_millis(500);

/// A change of a receiver's connection that is not completed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteOperation {
    pub id: Uuid,
    /// The sender to connect to, `None` to disconnect.
    pub target: Option<Uuid>,
    pub phase: Phase,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Sending,
    /// The device accepted the change, but the registry didn't report it yet.
    Sent,
    Unconfirmed,
    Failed(String),
    /// The route is to be restored as soon as the sender is available.
    WaitingForSender,
}

impl RouteOperation {
    pub fn new(target: Option<Uuid>, phase: Phase) -> Self {
        Self {
            id: Uuid::new_v4(),
            target,
            phase,
        }
    }

    /// Ends the operation of a receiver if the receiver's state makes it obsolete.
    pub fn settle(model: &mut Model, receiver: Uuid) {
        let (Some(operation), Some(entry)) = (
            model.operations.get(&receiver),
            model.receivers.get(&receiver),
        ) else {
            return;
        };
        let connected_to = entry.data.connected_to();
        let reached = match operation.target {
            Some(sender) => connected_to == Some(sender),
            None => connected_to.is_none() && entry.data.subscription.active != Some(true),
        };
        let obsolete = match operation.phase {
            Phase::Sending => false,
            Phase::Sent | Phase::Unconfirmed => reached,
            Phase::Failed(_) => true,
            Phase::WaitingForSender => connected_to.is_some(),
        };
        if obsolete {
            model.operations.remove(&receiver);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RouteError {
    #[error("There is no such {0}.")]
    NotFound(&'static str),
    #[error("The sender is inactive.")]
    SenderInactive,
    #[error("{0}")]
    Incompatible(String),
    #[error("Not supported by the device: {0}")]
    Constraint(String),
    #[error("{0}")]
    Invalid(String),
    /// Why several connections were not switched together.
    #[error("{0}")]
    Switch(String),
    /// Several changes of which only some were made.
    #[error("{0}")]
    Incomplete(String),
    #[error("It could not be stored: {0}")]
    Storage(String),
    #[error("{0}")]
    Device(#[from] DeviceError),
}

/// Where a leg of a sender sends to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LegChange {
    pub destination_ip: Option<Ipv4Addr>,
    pub destination_port: Option<u16>,
}

#[derive(Clone)]
pub struct Router {
    model: SharedModel,
    client: ConnectionClient,
    settings: watch::Receiver<Settings>,
    locks: Locks,
}

fn device_of(model: &Model, endpoint: Uuid) -> Result<Device, RouteError> {
    model
        .device_of(endpoint)
        .cloned()
        .ok_or(RouteError::NotFound("device"))
}

impl Router {
    pub fn new(
        model: SharedModel,
        client: ConnectionClient,
        settings: watch::Receiver<Settings>,
    ) -> Self {
        Self {
            model,
            client,
            settings,
            locks: Locks::default(),
        }
    }

    fn sender(&self, id: Uuid) -> Result<(Sender, Device), RouteError> {
        let model = self.model.read();
        let sender = model
            .senders
            .get(&id)
            .ok_or(RouteError::NotFound("sender"))?;
        Ok((sender.data.clone(), device_of(&model, id)?))
    }

    fn receiver(&self, id: Uuid) -> Result<(Receiver, Device), RouteError> {
        let model = self.model.read();
        let receiver = model
            .receivers
            .get(&id)
            .ok_or(RouteError::NotFound("receiver"))?;
        Ok((receiver.data.clone(), device_of(&model, id)?))
    }

    /// Finds the reasons not to connect a receiver to a sender, or to disconnect it, that are known
    /// without asking the devices. Returns whether the sender has to be enabled.
    pub(super) fn check(
        &self,
        sender_id: Option<Uuid>,
        receiver_id: Uuid,
        enable_sender: Option<bool>,
    ) -> Result<bool, RouteError> {
        let (receiver, _) = self.receiver(receiver_id)?;
        let Some(sender_id) = sender_id else {
            return Ok(false);
        };
        let (sender, _) = self.sender(sender_id)?;
        let properties = Properties::of(&sender, &self.model.read());
        if let Compatibility::Incompatible(reason) = compat::check(&properties, &receiver) {
            return Err(RouteError::Incompatible(reason));
        }
        let policy = self.settings.borrow().idle_sender;
        Ok(is_inactive(&self.model.read(), sender_id)
            && match (enable_sender, policy) {
                (Some(enable), _) => enable,
                (None, IdleSenderPolicy::Enable) => true,
                (None, IdleSenderPolicy::Never) => false,
                (None, IdleSenderPolicy::Ask) => return Err(RouteError::SenderInactive),
            })
    }

    /// Determines how to change a receiver's connection, `None` disconnects it. The sender is
    /// enabled if necessary. The change takes effect immediately unless the activation is replaced.
    pub(super) async fn prepare(
        &self,
        sender_id: Option<Uuid>,
        receiver_id: Uuid,
        enable_sender: Option<bool>,
    ) -> Result<(Device, ReceiverPatch), RouteError> {
        let enable = self.check(sender_id, receiver_id, enable_sender)?;
        let Some(sender_id) = sender_id else {
            let (_, device) = self.receiver(receiver_id)?;
            let patch = ReceiverPatch {
                sender_id: Some(None),
                master_enable: Some(false),
                activation: Some(ActivationRequest::immediate()),
                ..Default::default()
            };
            return Ok((device, patch));
        };
        if enable {
            self.enable_sender(sender_id).await?;
        }
        let (data, media_type) = self.transport_file(sender_id, enable).await?;
        // the devices may have changed meanwhile
        let (_, device) = self.receiver(receiver_id)?;
        let constraints = self
            .client
            .constraints(&device, Kind::Receiver, receiver_id)
            .await?;
        let patch = ReceiverPatch {
            sender_id: Some(Some(sender_id)),
            master_enable: Some(true),
            activation: Some(ActivationRequest::immediate()),
            transport_params: enabled_legs(&constraints, stream_count(&data)),
            transport_file: Some(TransportFile {
                data: Some(data),
                media_type: Some(media_type),
            }),
        };
        permitted(patch.check_constraints(&constraints))?;
        Ok((device, patch))
    }

    /// Connects a receiver to a sender. An inactive sender is enabled if `enable_sender` says so,
    /// or by default if the settings do.
    pub async fn connect(
        &self,
        sender_id: Uuid,
        receiver_id: Uuid,
        enable_sender: Option<bool>,
    ) -> Result<(), RouteError> {
        self.check(Some(sender_id), receiver_id, enable_sender)?;
        info!("Connecting receiver {receiver_id} to sender {sender_id} …");
        self.operate(receiver_id, Some(sender_id), enable_sender)
            .await
    }

    pub async fn disconnect(&self, receiver_id: Uuid) -> Result<(), RouteError> {
        self.receiver(receiver_id)?;
        info!("Disconnecting receiver {receiver_id} …");
        self.operate(receiver_id, None, None).await
    }

    /// Runs a change of a receiver's connection and keeps track of it.
    async fn operate(
        &self,
        receiver: Uuid,
        target: Option<Uuid>,
        enable_sender: Option<bool>,
    ) -> Result<(), RouteError> {
        let _guard = self.lock(receiver).await;
        self.model.notify(Change::RouteRequested(receiver, target));
        let operation = RouteOperation::new(target, Phase::Sending);
        let id = operation.id;
        self.model
            .update(|m| m.operations.insert(receiver, operation));
        let result = match self.prepare(target, receiver, enable_sender).await {
            Ok((device, patch)) => self.send(&device, receiver, &patch).await,
            Err(e) => Err(e),
        };
        let phase = match &result {
            Ok(()) => Phase::Sent,
            Err(e) => {
                warn!("Could not change the connection of receiver {receiver}: {e}");
                Phase::Failed(e.to_string())
            }
        };
        self.model.update(|m| {
            if let Some(operation) = m.operations.get_mut(&receiver) {
                operation.phase = phase;
            }
            if result.is_ok() {
                // the registry may have been faster than the device
                RouteOperation::settle(m, receiver);
            }
        });
        if result.is_ok() {
            tokio::spawn(confirm(
                self.model.clone(),
                receiver,
                id,
                CONFIRMATION_TIMEOUT,
            ));
        }
        result
    }

    pub(super) async fn lock(&self, receiver: Uuid) -> tokio::sync::OwnedMutexGuard<()> {
        self.locks.get(receiver).lock_owned().await
    }

    pub(super) async fn send(
        &self,
        device: &Device,
        receiver: Uuid,
        patch: &ReceiverPatch,
    ) -> Result<(), RouteError> {
        Ok(self.client.patch_receiver(device, receiver, patch).await?)
    }

    /// Cancels a scheduled activation.
    pub(super) async fn withdraw(&self, device: &Device, receiver: Uuid) -> Result<(), RouteError> {
        let patch = ReceiverPatch {
            activation: Some(ActivationRequest::cancel()),
            ..Default::default()
        };
        self.send(device, receiver, &patch).await
    }

    /// How many seconds the clock of a device is fast, as far as it is known.
    pub(super) async fn clock_error(&self, device: &Device) -> Option<f64> {
        self.client.clock_error(device).await
    }

    /// Keeps track of a change that a device was to make by now.
    pub(super) fn switched(&self, receiver: Uuid, target: Option<Uuid>, device: Device) {
        self.model.notify(Change::RouteRequested(receiver, target));
        let operation = RouteOperation::new(target, Phase::Sent);
        let id = operation.id;
        self.model.update(|m| {
            m.operations.insert(receiver, operation);
            // the registry may have been faster
            RouteOperation::settle(m, receiver);
        });
        let router = self.clone();
        tokio::spawn(async move {
            sleep(ACTIVATION_TIMEOUT).await;
            if !is_sent(&router.model.read(), receiver, id) {
                return;
            }
            if let Ok(active) = router.client.receiver(&device, receiver).await {
                let connected_to = active.sender_id.filter(|_| active.master_enable);
                if connected_to != target {
                    warn!("Receiver {receiver} didn't switch in time.");
                    // or else it would do so at any time
                    router.withdraw(&device, receiver).await.ok();
                    let error = "The device didn't switch in time, its clock may be wrong.";
                    set_phase(&router.model, receiver, id, Phase::Failed(error.to_owned()));
                    return;
                }
            }
            let remaining = CONFIRMATION_TIMEOUT - ACTIVATION_TIMEOUT;
            confirm(router.model, receiver, id, remaining).await;
        });
    }

    /// Shows that a route could not be established, even if it failed before anything was sent.
    pub fn report_failure(&self, receiver: Uuid, sender: Uuid, error: &RouteError) {
        self.model.update(|m| {
            if m.receivers.contains_key(&receiver) {
                m.operations.entry(receiver).or_insert_with(|| {
                    RouteOperation::new(Some(sender), Phase::Failed(error.to_string()))
                });
            }
        });
    }

    async fn transport_file(
        &self,
        sender_id: Uuid,
        just_enabled: bool,
    ) -> Result<(String, String), RouteError> {
        let mut attempts = if just_enabled {
            TRANSPORT_FILE_ATTEMPTS
        } else {
            1
        };
        loop {
            let (sender, device) = self.sender(sender_id)?;
            attempts -= 1;
            match self
                .client
                .transport_file(&device, sender_id, sender.manifest_href.as_deref())
                .await
            {
                Ok((data, _)) if data.trim().is_empty() => {
                    if attempts == 0 {
                        return Err(RouteError::Invalid(
                            "The sender's transport file is empty.".to_owned(),
                        ));
                    }
                }
                Ok(file) => return Ok(file),
                Err(DeviceError::Rejected { status: 404, .. }) if attempts > 0 => {}
                Err(DeviceError::Rejected { status: 404, .. }) => {
                    let inactive = is_inactive(&self.model.read(), sender_id) && !just_enabled;
                    return Err(RouteError::Invalid(format!(
                        "The sender{} provides no transport file.",
                        if inactive { " is inactive and" } else { "" }
                    )));
                }
                Err(e) => return Err(e.into()),
            }
            sleep(TRANSPORT_FILE_INTERVAL).await;
        }
    }

    async fn enable_sender(&self, id: Uuid) -> Result<(), RouteError> {
        self.change_sender(id, Some(true), &[]).await
    }

    /// Enables or disables a sender and sets where its legs send to.
    pub async fn change_sender(
        &self,
        id: Uuid,
        active: Option<bool>,
        legs: &[LegChange],
    ) -> Result<(), RouteError> {
        let lock = self.locks.get(id);
        let _guard = lock.lock().await;
        let (sender, device) = self.sender(id)?;
        if let Some(reason) = compat::unsupported(&sender.transport)
            && !legs.is_empty()
        {
            return Err(RouteError::Invalid(reason));
        }
        for leg in legs {
            if let Some(ip) = leg.destination_ip.filter(|ip| !ip.is_multicast()) {
                return Err(RouteError::Invalid(format!(
                    "{ip} is not a multicast address."
                )));
            }
        }
        info!("Changing sender '{}' ({id}) …", sender.core.label);
        let constraints = self.client.constraints(&device, Kind::Sender, id).await?;
        if legs.len() > constraints.len() {
            return Err(RouteError::Constraint(format!(
                "The sender has {} leg(s) only.",
                constraints.len()
            )));
        }
        let mut params = vec![TransportParams::new(); constraints.len()];
        for (params, leg) in params.iter_mut().zip(legs) {
            if let Some(ip) = leg.destination_ip {
                params.insert("destination_ip".to_owned(), json!(ip));
            }
            if let Some(port) = leg.destination_port {
                params.insert("destination_port".to_owned(), json!(port));
            }
        }
        if active == Some(true) {
            // a sender with all of its legs disabled wouldn't send anything
            let staged = self.client.sender(&device, id, "staged").await?;
            let disabled = |p: &TransportParams| p.get("rtp_enabled") == Some(&Value::Bool(false));
            if !staged.transport_params.is_empty()
                && staged.transport_params.iter().all(disabled)
                && let Some(first) = params.first_mut()
            {
                first.insert("rtp_enabled".to_owned(), json!(true));
            }
        }
        let patch = SenderPatch {
            // multicast is not sent to a particular receiver
            receiver_id: Some(None),
            master_enable: active,
            activation: Some(ActivationRequest::immediate()),
            transport_params: params.iter().any(|p| !p.is_empty()).then_some(params),
        };
        permitted(patch.check_constraints(&constraints))?;
        self.client.patch_sender(&device, id, &patch).await?;
        Ok(())
    }
}

fn is_sent(model: &Model, receiver: Uuid, operation: Uuid) -> bool {
    model
        .operations
        .get(&receiver)
        .is_some_and(|o| o.id == operation && o.phase == Phase::Sent)
}

/// Changes the phase of an operation that waits for the registry.
fn set_phase(model: &SharedModel, receiver: Uuid, id: Uuid, phase: Phase) {
    if is_sent(&model.read(), receiver, id) {
        model.update(|m| {
            if is_sent(m, receiver, id)
                && let Some(operation) = m.operations.get_mut(&receiver)
            {
                operation.phase = phase;
            }
        });
    }
}

/// Shows if the registry doesn't report a change in time.
async fn confirm(model: SharedModel, receiver: Uuid, operation: Uuid, limit: Duration) {
    sleep(limit).await;
    set_phase(&model, receiver, operation, Phase::Unconfirmed);
}

/// Whether the sender is known to be inactive.
pub fn is_inactive(model: &Model, sender: Uuid) -> bool {
    let active = model
        .senders
        .get(&sender)
        .and_then(|e| e.data.subscription.active)
        .or_else(|| {
            let endpoint = model.endpoints.get(&sender)?;
            endpoint.state.as_ref().ok().map(|s| s.enabled)
        });
    active == Some(false)
}

/// Constraints that can't be checked are left to the device.
fn permitted(result: Result<(), ConstraintError>) -> Result<(), RouteError> {
    match result {
        Ok(()) => Ok(()),
        Err(
            e @ ConstraintError::Violation {
                violation: Violation::UnsupportedPattern { .. },
                ..
            },
        ) => {
            warn!("Leaving it to the device to check a parameter: {e}");
            Ok(())
        }
        Err(e) => Err(RouteError::Constraint(e.to_string())),
    }
}

/// Enables as many legs of a receiver as there are streams, if it has that parameter.
fn enabled_legs(constraints: &Constraints, streams: usize) -> Option<Vec<TransportParams>> {
    let legs: Vec<TransportParams> = constraints
        .iter()
        .enumerate()
        .map(|(i, leg)| {
            let mut params = TransportParams::new();
            if leg.contains_key("rtp_enabled") {
                params.insert("rtp_enabled".to_owned(), json!(i < streams));
            }
            params
        })
        .collect();
    legs.iter().any(|p| !p.is_empty()).then_some(legs)
}

/// The number of redundant streams an SDP file describes (RFC 7104).
fn stream_count(sdp: &str) -> usize {
    let media = sdp.lines().filter(|l| l.starts_with("m=")).count();
    if media > 1 {
        return media;
    }
    // separate source addresses or temporal redundancy
    let duplicates = sdp
        .lines()
        .filter_map(|l| l.trim().strip_prefix("a=ssrc-group:DUP "))
        .map(|ssrcs| ssrcs.split_whitespace().collect::<HashSet<_>>().len())
        .max();
    duplicates.unwrap_or(1).max(1)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn redundant_streams_are_counted() {
        assert_eq!(stream_count("v=0\r\nm=audio 5004 RTP/AVP 98\r\n"), 1);
        assert_eq!(
            stream_count("a=group:DUP 1 2\nm=audio 1 RTP/AVP 98\nm=audio 1 RTP/AVP 98\n"),
            2
        );
        assert_eq!(
            stream_count("m=video 1 RTP/AVP 98\na=ssrc-group:DUP 1000 1010\n"),
            2
        );
    }

    #[test]
    fn unused_legs_are_disabled() {
        let constraints: Constraints =
            serde_json::from_value(json!([{ "rtp_enabled": {} }, { "rtp_enabled": {} }])).unwrap();
        let legs = enabled_legs(&constraints, 1).unwrap();
        assert_eq!(legs[0]["rtp_enabled"], json!(true));
        assert_eq!(legs[1]["rtp_enabled"], json!(false));
        let without: Constraints = serde_json::from_value(json!([{}])).unwrap();
        assert_eq!(enabled_legs(&without, 1), None);
    }

    #[test]
    fn unsupported_patterns_are_left_to_the_device() {
        let constraints: Constraints =
            serde_json::from_value(json!([{ "destination_ip": { "pattern": "^(?!1)" } }])).unwrap();
        let patch: SenderPatch = SenderPatch {
            transport_params: Some(vec![
                serde_json::from_value(json!({ "destination_ip": "239.0.0.1" })).unwrap(),
            ]),
            ..Default::default()
        };
        assert_eq!(permitted(patch.check_constraints(&constraints)), Ok(()));
        let constraints: Constraints =
            serde_json::from_value(json!([{ "destination_ip": { "enum": ["239.0.0.2"] } }]))
                .unwrap();
        assert!(permitted(patch.check_constraints(&constraints)).is_err());
    }
}
