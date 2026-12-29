//! Which input channels of a device its output channels get (IS-08).

use super::{
    Locks,
    client::{Api, ConnectionClient, DeviceError},
    reader::{Failures, Reader},
    route::RouteError,
};
use crate::model::{Device, Model, SharedModel};
use nmos_rs::{
    common::TaiTimestamp,
    is_08::v1_0::{
        ActivationRequest, ConstraintError, Io, MapActivationRequest, MapEntries, MapEntry,
    },
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use tracing::{debug, info};
use ts_rs::TS;
use uuid::Uuid;

/// What a channel of an output is to get.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "../web-ui/src/types/")]
pub struct ChannelChange {
    output: String,
    channel: u32,
    /// What the channel is to get, `null` for nothing.
    source: Option<ChannelSource>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "../web-ui/src/types/")]
pub struct ChannelSource {
    input: String,
    channel: u32,
}

impl ChannelChange {
    pub fn new(output: &str, channel: u32, entry: &MapEntry) -> Self {
        Self {
            output: output.to_owned(),
            channel,
            source: entry.source.as_ref().map(|source| ChannelSource {
                input: source.input.clone(),
                channel: source.channel_index,
            }),
        }
    }

    pub fn entries(changes: Vec<Self>) -> MapEntries {
        let mut entries = MapEntries::new();
        for change in changes {
            let entry = match change.source {
                Some(source) => MapEntry::routed(source.input, source.channel),
                None => MapEntry::unrouted(),
            };
            let channels = entries.entry(change.output).or_default();
            channels.insert(change.channel, entry);
        }
        entries
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Mapping {
    pub versions: Versions,
    /// How often the mapping was read for other reasons than a new version.
    pub refreshes: u64,
    pub state: Result<MappingState, DeviceError>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MappingState {
    pub io: Io,
    pub map: MapEntries,
}

/// The versions of the IS-04 resources that change along with the mapping. Those of the sources
/// always do, but outputs don't necessarily have one. That of the device only should.
#[derive(Debug, Clone, PartialEq)]
pub struct Versions {
    device: TaiTimestamp,
    /// Sorted by ID.
    sources: Vec<(Uuid, TaiTimestamp)>,
}

/// The current versions of all devices with a Channel Mapping API.
fn current_versions(model: &Model) -> HashMap<Uuid, Versions> {
    let mut versions: HashMap<Uuid, Versions> = model
        .devices
        .iter()
        .filter(|(_, e)| Api::ChannelMapping.is_offered_by(&e.data))
        .map(|(id, e)| {
            let versions = Versions {
                device: e.data.core.version,
                sources: Vec::new(),
            };
            (*id, versions)
        })
        .collect();
    if versions.is_empty() {
        return versions;
    }
    for (id, source) in &model.sources {
        if let Some(versions) = versions.get_mut(&source.data.device_id) {
            versions.sources.push((*id, source.data.core.version));
        }
    }
    for versions in versions.values_mut() {
        versions.sources.sort_by_key(|(id, _)| *id);
    }
    versions
}

async fn read(client: &ConnectionClient, device: &Device) -> Result<MappingState, DeviceError> {
    let (io, active) = client.mapping(device).await?;
    let map = active.map;
    Ok(MappingState { io, map })
}

/// Reads the mapping of each device when it may have changed according to the registry.
#[derive(Clone)]
pub struct MappingReader(pub ConnectionClient);

pub struct Request {
    device: Device,
    versions: Versions,
    refreshes: u64,
}

impl Reader for MappingReader {
    type Request = Request;
    type State = Mapping;

    fn outdated(&self, model: &Model, failures: &Failures) -> Vec<(Uuid, Request)> {
        current_versions(model)
            .into_iter()
            .filter(|(id, versions)| match model.mappings.get(id) {
                Some(mapping) if mapping.versions == *versions => {
                    mapping.state.is_err() && failures.is_due(*id)
                }
                _ => true,
            })
            .filter_map(|(id, versions)| {
                let request = Request {
                    device: model.devices.get(&id)?.data.clone(),
                    versions,
                    refreshes: refreshes(model, id),
                };
                Some((id, request))
            })
            .collect()
    }

    async fn read(&self, request: Request) -> Mapping {
        Mapping {
            state: read(&self.0, &request.device).await,
            versions: request.versions,
            refreshes: request.refreshes,
        }
    }

    fn error(mapping: &Mapping) -> Option<&DeviceError> {
        mapping.state.as_ref().err()
    }

    fn store(&self, model: &SharedModel, id: Uuid, mapping: Mapping) -> bool {
        let (exists, changed) = {
            let model = model.read();
            (
                model.devices.contains_key(&id),
                // what was read in the meantime may be newer
                refreshes(&model, id) == mapping.refreshes
                    && model.mappings.get(&id) != Some(&mapping),
            )
        };
        if exists && changed {
            model.update(|m| m.mappings.insert(id, mapping));
        }
        exists
    }
}

fn refreshes(model: &Model, device: Uuid) -> u64 {
    model.mappings.get(&device).map_or(0, |m| m.refreshes)
}

/// Changes mappings.
#[derive(Clone)]
pub struct Mapper {
    model: SharedModel,
    client: ConnectionClient,
    locks: Locks,
}

impl Mapper {
    pub fn new(model: SharedModel, client: ConnectionClient) -> Self {
        Self {
            model,
            client,
            locks: Locks::default(),
        }
    }

    fn device(&self, id: Uuid) -> Result<Device, RouteError> {
        let model = self.model.read();
        let device = model.devices.get(&id);
        device
            .map(|e| e.data.clone())
            .ok_or(RouteError::NotFound("device"))
    }

    /// Reads the mapping of a device, for those that don't report changes to the registry.
    pub async fn refresh(&self, device: Uuid) -> Result<(), RouteError> {
        let lock = self.locks.get(device);
        let _guard = lock.lock().await;
        let device = self.device(device)?;
        self.reread(&device).await?;
        Ok(())
    }

    async fn reread(&self, device: &Device) -> Result<(), DeviceError> {
        let id = device.core.id;
        let versions = current_versions(&self.model.read()).remove(&id);
        let state = read(&self.client, device).await;
        let result = state.as_ref().map(|_| ()).map_err(Clone::clone);
        if let Some(versions) = versions {
            self.model.update(|m| {
                if m.devices.contains_key(&id) {
                    let mapping = Mapping {
                        versions,
                        refreshes: refreshes(m, id) + 1,
                        state,
                    };
                    m.mappings.insert(id, mapping);
                }
            });
        }
        result
    }

    /// Changes the given output channels only.
    pub async fn change(&self, device: Uuid, changes: MapEntries) -> Result<(), RouteError> {
        if changes.values().all(|channels| channels.is_empty()) {
            return Err(RouteError::Invalid(
                "There is nothing to change.".to_owned(),
            ));
        }
        let lock = self.locks.get(device);
        let _guard = lock.lock().await;
        let device = self.device(device)?;
        let current = read(&self.client, &device).await?;
        let request = MapActivationRequest::new(ActivationRequest::immediate(), changes);
        check(&request, &current)?;
        info!(
            "Changing the channel mapping of device {} ({}) …",
            device.core.label, device.core.id
        );
        self.client.change_mapping(&device, &request).await?;
        // the change was made, whether or not this works
        if let Err(e) = self.reread(&device).await {
            debug!("Could not read the changed mapping: {e}");
        }
        Ok(())
    }
}

/// Checks whether the device permits the changes.
fn check(request: &MapActivationRequest, current: &MappingState) -> Result<(), RouteError> {
    let Err(e) = request.check_constraints(&current.io, &current.map) else {
        return Ok(());
    };
    // A device that violates its own restrictions on the mapping as a whole has a different idea of
    // what they mean.
    let is_ambiguous = matches!(
        e,
        ConstraintError::Reordered { .. } | ConstraintError::IncompleteBlock { .. }
    );
    let outputs = request.action.keys();
    let nothing = outputs.map(|output| (output.clone(), BTreeMap::new()));
    let unchanged = MapActivationRequest::new(ActivationRequest::immediate(), nothing.collect());
    if is_ambiguous && unchanged.check_constraints(&current.io, &current.map) == Err(e.clone()) {
        debug!("The current mapping isn't permitted either, leaving it to the device: {e}");
        return Ok(());
    }
    let mut message = e.to_string();
    let inputs = current.io.inputs.iter().map(|(id, i)| (id, &i.properties));
    let outputs = current.io.outputs.iter().map(|(id, o)| (id, &o.properties));
    for (id, properties) in inputs.chain(outputs) {
        if !properties.name.is_empty() {
            message = message.replace(&format!("{id:?}"), &format!("{:?}", properties.name));
        }
    }
    Err(RouteError::Constraint(message))
}

#[cfg(test)]
mod test {
    use super::*;
    use serde_json::json;

    /// An input with two pairs of channels and an output with four channels.
    fn state(map: &[(u32, u32)]) -> MappingState {
        let channels =
            json!([{ "label": "1" }, { "label": "2" }, { "label": "3" }, { "label": "4" }]);
        let io = json!({
            "inputs": { "in-1": {
                "properties": { "name": "Mics", "description": "" },
                "parent": { "id": null, "type": null }, "channels": channels,
                "caps": { "reordering": true, "block_size": 2 }
            } },
            "outputs": { "out-1": {
                "properties": { "name": "Mix", "description": "" }, "source_id": null,
                "channels": channels, "caps": { "routable_inputs": null }
            } }
        });
        MappingState {
            io: serde_json::from_value(io).unwrap(),
            map: entries(map),
        }
    }

    fn entries(map: &[(u32, u32)]) -> MapEntries {
        let map = map.iter().map(|(o, i)| (*o, MapEntry::routed("in-1", *i)));
        [("out-1".to_owned(), map.collect())].into()
    }

    fn check_change(map: &[(u32, u32)], change: &[(u32, u32)]) -> Result<(), RouteError> {
        let request = MapActivationRequest::new(ActivationRequest::immediate(), entries(change));
        check(&request, &state(map))
    }

    #[test]
    fn violations_are_reported_with_names() {
        assert_eq!(check_change(&[], &[(0, 0), (1, 1)]), Ok(()));
        let message = check_change(&[], &[(0, 0)]).unwrap_err().to_string();
        assert!(message.contains("\"Mix\"") && message.contains("\"Mics\""));
        assert!(!message.contains("in-1"), "{message}");
    }

    #[test]
    fn devices_that_violate_their_own_restrictions_decide_themselves() {
        // only the first block is incomplete, and the change doesn't make a difference to it
        assert_eq!(check_change(&[(0, 0)], &[(2, 2), (3, 3)]), Ok(()));
        // but channels that don't exist are never sent
        assert!(check_change(&[(0, 0)], &[(2, 7)]).is_err());
        let nowhere = [("out-2".to_owned(), BTreeMap::new())].into();
        let request = MapActivationRequest::new(ActivationRequest::immediate(), nowhere);
        assert!(check(&request, &state(&[(0, 0)])).is_err());
    }
}
