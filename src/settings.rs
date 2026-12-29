//! What users can configure, and the persistent storage of it.

use crate::{
    connection::{restore::Routes, switch::Plan},
    keys,
    presets::Preset,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::sync::watch;
use tracing::{error, warn};
use ts_rs::TS;
use uuid::Uuid;
use worterbuch_client::Worterbuch;

/// What to do if a receiver is to be connected to a sender that doesn't send.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../web-ui/src/types/")]
pub enum IdleSenderPolicy {
    /// Ask the user whether to enable it.
    #[default]
    Ask,
    /// Enable it.
    Enable,
    /// Connect the receiver nevertheless.
    Never,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export, export_to = "../web-ui/src/types/")]
pub struct Settings {
    pub idle_sender: IdleSenderPolicy,
    /// Whether to connect receivers again that come back without their connection.
    pub restore_routes: bool,
    /// The registry to use instead of discovering one.
    pub registry_url: Option<String>,
}

#[derive(Clone)]
pub struct SettingsStore {
    wb: Worterbuch,
    settings: watch::Sender<Settings>,
}

impl SettingsStore {
    pub async fn load(wb: Worterbuch) -> Self {
        let settings = match wb.get::<Settings>(keys::SETTINGS.to_owned()).await {
            Ok(settings) => settings.unwrap_or_default(),
            Err(e) => {
                warn!("Could not load the settings, using the defaults: {e}");
                Settings::default()
            }
        };
        let store = Self {
            wb,
            settings: watch::Sender::new(settings.clone()),
        };
        // so that the web UI has them, too
        if let Err(e) = store.save(settings).await {
            error!("Could not store the settings: {e}");
        }
        store
    }

    pub fn subscribe(&self) -> watch::Receiver<Settings> {
        self.settings.subscribe()
    }

    pub async fn save(&self, settings: Settings) -> Result<(), String> {
        self.wb
            .set(keys::SETTINGS.to_owned(), &settings)
            .await
            .map_err(|e| e.to_string())?;
        self.settings.send_if_modified(|current| {
            let modified = *current != settings;
            *current = settings;
            modified
        });
        Ok(())
    }

    pub async fn load_routes(&self) -> Routes {
        match self
            .wb
            .pget::<uuid::Uuid>(format!("{}/?", keys::ROUTES))
            .await
        {
            Ok(routes) => routes
                .into_iter()
                .filter_map(|route| {
                    Some((route.key.rsplit('/').next()?.parse().ok()?, route.value))
                })
                .collect(),
            Err(e) => {
                error!("Could not load the remembered connections: {e}");
                Routes::new()
            }
        }
    }

    /// Loads what is stored by ID.
    async fn load_all<T: DeserializeOwned>(&self, key: &str, name: &str) -> Vec<(Uuid, T)> {
        match self.wb.pget::<Value>(format!("{key}/?")).await {
            Ok(all) => all
                .into_iter()
                .filter_map(|it| {
                    let id = it.key.rsplit('/').next()?.parse().ok()?;
                    // a single one that can't be read must not affect the others
                    match serde_json::from_value(it.value) {
                        Ok(value) => Some((id, value)),
                        Err(e) => {
                            error!("Could not read {}: {e}", it.key);
                            None
                        }
                    }
                })
                .collect(),
            Err(e) => {
                error!("Could not load the {name}: {e}");
                Vec::new()
            }
        }
    }

    pub async fn load_switches(&self) -> Vec<(Uuid, Plan)> {
        self.load_all(keys::SWITCHES, "scheduled changes").await
    }

    pub async fn load_presets(&self) -> Vec<(Uuid, Preset)> {
        self.load_all(keys::PRESETS, "presets").await
    }

    pub async fn save_preset(&self, id: Uuid, preset: &Preset) -> Result<(), String> {
        self.wb
            .set(format!("{}/{id}", keys::PRESETS), preset)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn remove_preset(&self, id: Uuid) -> Result<(), String> {
        self.wb
            .delete_generic(format!("{}/{id}", keys::PRESETS))
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub async fn save_switch(&self, id: Uuid, plan: &Plan) -> Result<(), String> {
        self.wb
            .set(format!("{}/{id}", keys::SWITCHES), plan)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn remove_switch(&self, id: Uuid) {
        let key = format!("{}/{id}", keys::SWITCHES);
        if let Err(e) = self.wb.delete_generic(key).await {
            error!("Could not forget the scheduled change {id}: {e}");
        }
    }

    pub async fn save_routes(&self, before: &Routes, after: &Routes) {
        for (receiver, sender) in after {
            if before.get(receiver) != Some(sender)
                && let Err(e) = self
                    .wb
                    .set(format!("{}/{receiver}", keys::ROUTES), sender)
                    .await
            {
                error!("Could not store the connection of receiver {receiver}: {e}");
            }
        }
        for receiver in before.keys().filter(|r| !after.contains_key(r)) {
            if let Err(e) = self
                .wb
                .delete_generic(format!("{}/{receiver}", keys::ROUTES))
                .await
            {
                error!("Could not forget the connection of receiver {receiver}: {e}");
            }
        }
    }
}
