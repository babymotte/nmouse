//! What senders and receivers currently do, according to their Connection API.

use super::client::{ConnectionClient, DeviceError};
use crate::model::{Device, Kind, SharedModel};
use nmos_rs::{common::TaiTimestamp, is_05::v1_1::TransportParams};
use serde_json::Value;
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

#[derive(Clone, Copy)]
struct Failure {
    count: u32,
    retry: Instant,
}

/// Reads the state of each sender and receiver when its IS-04 version changes. There is no polling,
/// only failed requests are repeated from time to time.
pub async fn run(subsys: Subsystem, model: SharedModel, client: ConnectionClient) {
    let mut changes = model.subscribe();
    let mut reading: HashSet<Uuid> = HashSet::new();
    let mut failures: HashMap<Uuid, Failure> = HashMap::new();
    let mut tasks = JoinSet::new();
    let (done_tx, mut done) = mpsc::unbounded_channel::<(Uuid, Kind, Endpoint)>();
    loop {
        changes.borrow_and_update();
        let now = Instant::now();
        for (kind, id, version, device) in outdated(&model, &failures, now) {
            if !reading.insert(id) {
                continue;
            }
            let client = client.clone();
            let done = done_tx.clone();
            tasks.spawn(async move {
                let state = read(&client, &device, kind, id).await;
                done.send((id, kind, Endpoint { version, state })).ok();
            });
        }
        let next_retry = failures
            .values()
            .map(|f| f.retry)
            .filter(|t| *t > now)
            .min();
        select! {
            Some((id, kind, endpoint)) = done.recv() => {
                reading.remove(&id);
                match &endpoint.state {
                    Ok(_) => {
                        failures.remove(&id);
                    }
                    Err(e) => {
                        debug!("Could not read the state of /{}/{id}: {e}", kind.path());
                        let count = failures.get(&id).map_or(0, |f| f.count) + 1;
                        let delay = (RETRY_MIN * 2u32.saturating_pow(count - 1)).min(RETRY_MAX);
                        failures.insert(id, Failure { count, retry: Instant::now() + delay });
                    }
                }
                let exists = model.read().raw(kind, id).is_some();
                if !exists {
                    failures.remove(&id);
                } else if model.read().endpoints.get(&id) != Some(&endpoint) {
                    model.update(|m| m.endpoints.insert(id, endpoint));
                }
            }
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            changed = changes.changed() => if changed.is_err() { break },
            _ = tokio::time::sleep_until(next_retry.unwrap_or(now)), if next_retry.is_some() => {}
            _ = subsys.shutdown_requested() => break,
        }
    }
}

/// The senders and receivers whose state has to be read.
fn outdated(
    model: &SharedModel,
    failures: &HashMap<Uuid, Failure>,
    now: Instant,
) -> Vec<(Kind, Uuid, TaiTimestamp, Device)> {
    let model = model.read();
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
                endpoint.state.is_err() && failures.get(id).is_none_or(|f| f.retry <= now)
            }
            _ => true,
        })
        // a device without a Connection API is not going to answer
        .filter_map(|(kind, id, version, device)| {
            Some((kind, id, version, model.devices.get(&device)?.data.clone()))
        })
        .collect()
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
