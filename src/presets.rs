//! Presets: the connections and channel mappings of devices as they were at some time, and how the
//! current state differs from them.

use crate::{
    connection::{
        client::Api,
        compat::{self, Compatibility, Properties},
        mapping::ChannelChange,
        route::RouteError,
    },
    model::{Model, Receiver, SharedModel},
    publish::is_outdated,
    settings::SettingsStore,
};
use nmos_rs::is_08::v1_0::{MapEntries, MapEntry};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{SystemTime, UNIX_EPOCH},
};
use ts_rs::TS;
use uuid::Uuid;

/// The names are those at the time it was saved, for what isn't available any more.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preset {
    pub name: String,
    /// Milliseconds since the UNIX epoch.
    pub saved_at: u64,
    /// The devices that were chosen, `None` for all.
    pub devices: Option<BTreeSet<Uuid>>,
    pub receivers: BTreeMap<Uuid, SavedReceiver>,
    /// By device.
    pub mappings: BTreeMap<Uuid, SavedMapping>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedReceiver {
    pub name: String,
    pub source: SavedSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SavedSource {
    NotConnected,
    /// Something that is not a sender in the registry.
    External,
    Sender {
        id: Uuid,
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedMapping {
    pub name: String,
    pub map: MapEntries,
}

/// What recalling a preset changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Differences {
    pub connections: Vec<ConnectionDifference>,
    pub mappings: Vec<MappingDifference>,
    pub skipped: Vec<Skipped>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../web-ui/src/types/")]
pub struct ConnectionDifference {
    pub receiver_id: Uuid,
    /// The sender in the preset, `null` if the receiver was not connected.
    pub sender_id: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../web-ui/src/types/")]
pub struct MappingDifference {
    pub device_id: Uuid,
    pub changes: Vec<ChannelChange>,
}

/// Something in a preset that can't be recalled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../web-ui/src/types/")]
pub struct Skipped {
    pub name: String,
    pub reason: String,
}

fn source_of(model: &Model, receiver: &Receiver) -> SavedSource {
    match receiver.connected_to() {
        Some(id) => match name_of_sender(model, id) {
            Some(name) => SavedSource::Sender { id, name },
            None => SavedSource::External,
        },
        None if receiver.subscription.active == Some(true) => SavedSource::External,
        None => SavedSource::NotConnected,
    }
}

fn full_name(model: &Model, label: &str, endpoint: Uuid) -> String {
    match model.device_of(endpoint) {
        Some(device) => format!("{label} @ {}", device.core.label),
        None => label.to_owned(),
    }
}

fn name_of_sender(model: &Model, id: Uuid) -> Option<String> {
    let sender = model.senders.get(&id)?;
    Some(full_name(model, &sender.data.core.label, id))
}

/// The current mapping of all channels of a device's outputs, if it is known.
fn map_of(model: &Model, device: Uuid) -> Option<MapEntries> {
    let state = model.mappings.get(&device)?.state.as_ref().ok()?;
    let outputs = state.io.outputs.iter().map(|(id, output)| {
        let current = state.map.get(id);
        let channels = (0..output.channels.len() as u32).map(|channel| {
            let source = current
                .and_then(|channels| channels.get(&channel))
                .and_then(|entry| entry.source.as_ref());
            let entry = match source {
                Some(source) => MapEntry::routed(source.input.clone(), source.channel_index),
                None => MapEntry::unrouted(),
            };
            (channel, entry)
        });
        (id.clone(), channels.collect())
    });
    Some(outputs.collect())
}

impl Preset {
    /// Takes the current state.
    fn capture(model: &Model, name: String, devices: Option<BTreeSet<Uuid>>) -> Self {
        let is_chosen = |device: &Uuid| devices.as_ref().is_none_or(|all| all.contains(device));
        let receivers = model
            .receivers
            .iter()
            .filter(|(_, entry)| is_chosen(&entry.data.device_id))
            .map(|(id, entry)| {
                let receiver = SavedReceiver {
                    name: full_name(model, &entry.data.core.label, *id),
                    source: source_of(model, &entry.data),
                };
                (*id, receiver)
            })
            .collect();
        let mappings = model
            .devices
            .iter()
            .filter(|(id, _)| is_chosen(id))
            .filter_map(|(id, entry)| {
                let mapping = SavedMapping {
                    name: entry.data.core.label.clone(),
                    map: map_of(model, *id)?,
                };
                Some((*id, mapping))
            })
            .collect();
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        Self {
            name,
            saved_at: now.unwrap_or_default().as_millis() as u64,
            devices,
            receivers,
            mappings,
        }
    }

    /// Compares it with the current state.
    pub fn differences(&self, model: &Model) -> Differences {
        let mut differences = Differences::default();
        for (id, saved) in &self.receivers {
            match compare_receiver(model, *id, &saved.source) {
                Ok(None) => {}
                Ok(Some(difference)) => differences.connections.push(difference),
                Err(reason) => differences.skipped.push(Skipped {
                    name: saved.name.clone(),
                    reason,
                }),
            }
        }
        for (id, saved) in &self.mappings {
            match compare_mapping(model, *id, &saved.map) {
                Ok((changes, missing)) => {
                    if !changes.is_empty() {
                        differences.mappings.push(MappingDifference {
                            device_id: *id,
                            changes,
                        });
                    }
                    differences
                        .skipped
                        .extend(missing.into_iter().map(|reason| Skipped {
                            name: format!("Channel mapping of {}", saved.name),
                            reason,
                        }));
                }
                Err(reason) => differences.skipped.push(Skipped {
                    name: format!("Channel mapping of {}", saved.name),
                    reason,
                }),
            }
        }
        differences
    }
}

/// How to change a receiver, or why it is left alone.
fn compare_receiver(
    model: &Model,
    id: Uuid,
    saved: &SavedSource,
) -> Result<Option<ConnectionDifference>, String> {
    let Some(receiver) = model.receivers.get(&id).map(|entry| &entry.data) else {
        return Err("It is not available.".to_owned());
    };
    let wanted = match saved {
        SavedSource::External => {
            return Err("It received something that is not in the registry.".to_owned());
        }
        SavedSource::NotConnected => None,
        SavedSource::Sender { id, .. } => Some(*id),
    };
    let current = match source_of(model, receiver) {
        // it could not be connected to that again
        SavedSource::External => {
            return Err("It receives something that is not in the registry.".to_owned());
        }
        SavedSource::NotConnected => None,
        SavedSource::Sender { id, .. } => Some(id),
    };
    if current == wanted && !is_outdated(model, receiver) {
        return Ok(None);
    }
    if let (Some(wanted), SavedSource::Sender { name, .. }) = (wanted, saved) {
        let Some(sender) = model.senders.get(&wanted) else {
            return Err(format!("Its sender {name} is not available."));
        };
        let properties = Properties::of(&sender.data, model);
        if let Compatibility::Incompatible(reason) = compat::check(&properties, receiver) {
            return Err(format!("It can't receive {name} any more: {reason}"));
        }
    }
    Ok(Some(ConnectionDifference {
        receiver_id: id,
        sender_id: wanted,
    }))
}

/// How to change the mapping of a device and what isn't there any more, or why it is left alone.
fn compare_mapping(
    model: &Model,
    device: Uuid,
    saved: &MapEntries,
) -> Result<(Vec<ChannelChange>, Vec<String>), String> {
    let Some(entry) = model.devices.get(&device) else {
        return Err("The device is not available.".to_owned());
    };
    if !Api::ChannelMapping.is_offered_by(&entry.data) {
        return Err("The device doesn't offer channel mapping any more.".to_owned());
    }
    let mapping = model.mappings.get(&device).map(|it| &it.state);
    let io = match mapping {
        Some(Ok(state)) => &state.io,
        Some(Err(e)) => return Err(e.to_string()),
        None => return Err("The current mapping is not known yet.".to_owned()),
    };
    let current = map_of(model, device).unwrap_or_default();
    let mut changes = Vec::new();
    let mut missing = BTreeSet::new();
    for (output, channels) in saved {
        let Some(current) = current.get(output) else {
            missing.insert(format!("There is no output {output} any more."));
            continue;
        };
        for (channel, entry) in channels {
            let Some(now) = current.get(channel) else {
                missing.insert(format!("Output {output} has fewer channels."));
                continue;
            };
            if now.source == entry.source {
                continue;
            }
            // Whether the input has the channel may depend on what its receiver gets, so that is
            // only checked when changing it.
            if let Some(source) = &entry.source
                && !io.inputs.contains_key(&source.input)
            {
                missing.insert(format!("There is no input {} any more.", source.input));
                continue;
            }
            changes.push(ChannelChange::new(output, *channel, entry));
        }
    }
    Ok((changes, missing.into_iter().collect()))
}

#[derive(Clone)]
pub struct Presets {
    model: SharedModel,
    store: SettingsStore,
}

impl Presets {
    pub async fn load(model: SharedModel, store: SettingsStore) -> Self {
        let presets = store.load_presets().await;
        model.update(|m| m.presets = presets.into_iter().collect());
        Self { model, store }
    }

    fn get(&self, id: Uuid) -> Result<Preset, RouteError> {
        let model = self.model.read();
        let preset = model.presets.get(&id).cloned();
        preset.ok_or(RouteError::NotFound("preset"))
    }

    fn checked_name(&self, name: &str, id: Option<Uuid>) -> Result<String, RouteError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(RouteError::Invalid("A preset needs a name.".to_owned()));
        }
        let model = self.model.read();
        let mut others = model.presets.iter().filter(|(it, _)| Some(**it) != id);
        if others.any(|(_, preset)| preset.name == name) {
            return Err(RouteError::Invalid(format!(
                "There already is a preset named {name}."
            )));
        }
        Ok(name.to_owned())
    }

    async fn store(&self, id: Uuid, preset: Preset) -> Result<(), RouteError> {
        self.store
            .save_preset(id, &preset)
            .await
            .map_err(RouteError::Storage)?;
        self.model.update(|m| m.presets.insert(id, preset));
        Ok(())
    }

    /// Saves the current state of the given devices, or of all.
    pub async fn save(
        &self,
        name: &str,
        devices: Option<BTreeSet<Uuid>>,
    ) -> Result<(), RouteError> {
        let name = self.checked_name(name, None)?;
        let preset = Preset::capture(&self.model.read(), name, devices);
        if preset.receivers.is_empty() && preset.mappings.is_empty() {
            return Err(RouteError::Invalid("There is nothing to save.".to_owned()));
        }
        self.store(Uuid::new_v4(), preset).await
    }

    /// Replaces the content of a preset by the current state of the same devices.
    pub async fn overwrite(&self, id: Uuid) -> Result<(), RouteError> {
        let old = self.get(id)?;
        let preset = Preset::capture(&self.model.read(), old.name, old.devices);
        if preset.receivers.is_empty() && preset.mappings.is_empty() {
            return Err(RouteError::Invalid(
                "None of its devices is available.".to_owned(),
            ));
        }
        self.store(id, preset).await
    }

    pub async fn rename(&self, id: Uuid, name: &str) -> Result<(), RouteError> {
        let mut preset = self.get(id)?;
        preset.name = self.checked_name(name, Some(id))?;
        self.store(id, preset).await
    }

    pub async fn delete(&self, id: Uuid) -> Result<(), RouteError> {
        self.get(id)?;
        self.store
            .remove_preset(id)
            .await
            .map_err(RouteError::Storage)?;
        self.model.update(|m| m.presets.remove(&id));
        Ok(())
    }
}
