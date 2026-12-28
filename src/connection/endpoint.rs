//! What senders and receivers currently do, according to their Connection API.

use super::{
    client::{ConnectionClient, DeviceError},
    reader::{Failures, Reader},
};
use crate::model::{Device, Kind, Model, SharedModel};
use nmos_rs::{common::TaiTimestamp, is_05::v1_1::TransportParams};
use serde_json::Value;
use std::collections::HashSet;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq)]
pub struct Endpoint {
    /// The version of the IS-04 resource this belongs to. It changes with every activation.
    pub version: TaiTimestamp,
    /// The device's controls when this was read, they may have been the reason for an error.
    pub state: Result<EndpointState, DeviceError>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EndpointState {
    pub enabled: bool,
    pub legs: Vec<Leg>,
}

/// One of the redundant streams of a sender or receiver.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Leg {
    pub enabled: bool,
    pub source_ip: Option<String>,
    /// Where the stream is sent to: the multicast group, or a sender's unicast destination.
    pub destination_ip: Option<String>,
    pub destination_port: Option<u16>,
}

impl Leg {
    fn new(params: &TransportParams, destination: &str) -> Self {
        let string = |key: &str| {
            params
                .get(key)
                .and_then(Value::as_str)
                .filter(|v| *v != "auto")
                .map(str::to_owned)
        };
        Self {
            enabled: params
                .get("rtp_enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            source_ip: string("source_ip"),
            destination_ip: string(destination),
            destination_port: params
                .get("destination_port")
                .and_then(Value::as_u64)
                .and_then(|port| port.try_into().ok()),
        }
    }
}

async fn read(
    client: &ConnectionClient,
    device: &Device,
    kind: Kind,
    id: Uuid,
) -> Result<EndpointState, DeviceError> {
    Ok(match kind {
        Kind::Sender => {
            let sender = client.sender(device, id, "active").await?;
            EndpointState {
                enabled: sender.master_enable,
                legs: sender
                    .transport_params
                    .iter()
                    .map(|p| Leg::new(p, "destination_ip"))
                    .collect(),
            }
        }
        _ => {
            let receiver = client.receiver(device, id).await?;
            EndpointState {
                enabled: receiver.master_enable,
                legs: receiver
                    .transport_params
                    .iter()
                    .map(|p| Leg::new(p, "multicast_ip"))
                    .collect(),
            }
        }
    })
}

/// Whether the receiver listens to an address the sender doesn't send to any more. `false` if
/// that's not known.
pub fn is_stale(sender: &EndpointState, receiver: &EndpointState) -> bool {
    let address = |leg: &Leg| Some((leg.destination_ip.clone()?, leg.destination_port?));
    let sent: Option<HashSet<_>> = sender
        .legs
        .iter()
        .filter(|l| l.enabled)
        .map(address)
        .collect();
    let Some(sent) = sent.filter(|sent| !sent.is_empty()) else {
        return false;
    };
    receiver
        .legs
        .iter()
        .filter(|l| l.enabled)
        .filter_map(address)
        .any(|address| !sent.contains(&address))
}

/// Reads the state of each sender and receiver when its IS-04 version changes.
#[derive(Clone)]
pub struct EndpointReader(pub ConnectionClient);

pub struct Request {
    kind: Kind,
    id: Uuid,
    version: TaiTimestamp,
    device: Device,
}

impl Reader for EndpointReader {
    type Request = Request;
    type State = Endpoint;

    fn outdated(&self, model: &Model, failures: &Failures) -> Vec<(Uuid, Request)> {
        let senders = model
            .senders
            .iter()
            .map(|(id, e)| (Kind::Sender, *id, e.data.core.version, e.data.device_id));
        let receivers = model
            .receivers
            .iter()
            .map(|(id, e)| (Kind::Receiver, *id, e.data.core.version, e.data.device_id));
        senders
            .chain(receivers)
            .filter(|(_, id, version, _)| match model.endpoints.get(id) {
                Some(endpoint) if endpoint.version == *version => {
                    endpoint.state.is_err() && failures.is_due(*id)
                }
                _ => true,
            })
            .filter_map(|(kind, id, version, device)| {
                let device = model.devices.get(&device)?.data.clone();
                let request = Request {
                    kind,
                    id,
                    version,
                    device,
                };
                Some((id, request))
            })
            .collect()
    }

    async fn read(&self, request: Request) -> Endpoint {
        Endpoint {
            version: request.version,
            state: read(&self.0, &request.device, request.kind, request.id).await,
        }
    }

    fn error(state: &Endpoint) -> Option<&DeviceError> {
        state.state.as_ref().err()
    }

    fn store(&self, model: &SharedModel, id: Uuid, state: Endpoint) -> bool {
        let (exists, changed) = {
            let model = model.read();
            (
                model.senders.contains_key(&id) || model.receivers.contains_key(&id),
                model.endpoints.get(&id) != Some(&state),
            )
        };
        if exists && changed {
            model.update(|m| m.endpoints.insert(id, state));
        }
        exists
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn state(legs: &[(&str, u16, bool)]) -> EndpointState {
        EndpointState {
            enabled: true,
            legs: legs
                .iter()
                .map(|(ip, port, enabled)| Leg {
                    enabled: *enabled,
                    source_ip: None,
                    destination_ip: Some(ip.to_string()),
                    destination_port: Some(*port),
                })
                .collect(),
        }
    }

    #[test]
    fn changed_address_is_stale() {
        let sender = state(&[("239.0.0.1", 5004, true), ("239.0.0.2", 5004, true)]);
        assert!(!is_stale(&sender, &state(&[("239.0.0.1", 5004, true)])));
        assert!(is_stale(&sender, &state(&[("239.0.0.3", 5004, true)])));
        assert!(is_stale(&sender, &state(&[("239.0.0.1", 5006, true)])));
        assert!(!is_stale(&sender, &state(&[("239.0.0.3", 5004, false)])));
        assert!(!is_stale(&state(&[]), &state(&[("239.0.0.3", 5004, true)])));
    }
}
