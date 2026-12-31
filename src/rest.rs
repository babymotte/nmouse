//! The commands of the web UI.

use crate::{
    auth::Tokens,
    connection::{
        client::DeviceError,
        mapping::{ChannelChange, Mapper},
        monitor::Monitors,
        route::{LegChange, RouteError, Router},
        switch::{Plan, Switcher},
    },
    model::{Kind, SharedModel},
    presets::Presets,
    settings::{Settings, SettingsStore},
};
use axum::{
    Json, Router as HttpRouter,
    extract::{Path, State},
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post, put},
};
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeSet, net::Ipv4Addr};
use ts_rs::TS;
use uuid::Uuid;

#[derive(Clone)]
pub struct Api {
    pub model: SharedModel,
    pub router: Router,
    pub mapper: Mapper,
    pub switcher: Switcher,
    pub presets: Presets,
    pub monitors: Monitors,
    pub settings: SettingsStore,
    /// None if worterbuch can be accessed without one.
    pub tokens: Option<Tokens>,
}

#[derive(Debug, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../web-ui/src/types/")]
pub struct ApiError {
    /// Identifies the kind of error, e.g. `sender_inactive`.
    pub code: &'static str,
    pub message: String,
    #[serde(skip)]
    #[ts(skip)]
    status: StatusCode,
}

impl ApiError {
    fn new(status: StatusCode, code: &'static str, message: impl ToString) -> Self {
        Self {
            code,
            message: message.to_string(),
            status,
        }
    }
}

impl From<RouteError> for ApiError {
    fn from(e: RouteError) -> Self {
        let (status, code) = match &e {
            RouteError::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            RouteError::SenderInactive => (StatusCode::CONFLICT, "sender_inactive"),
            RouteError::Incompatible(_) => (StatusCode::UNPROCESSABLE_ENTITY, "incompatible"),
            RouteError::Constraint(_) => (StatusCode::UNPROCESSABLE_ENTITY, "constraint"),
            RouteError::Invalid(_) => (StatusCode::UNPROCESSABLE_ENTITY, "invalid"),
            RouteError::Switch(_) => (StatusCode::BAD_GATEWAY, "switch"),
            RouteError::Incomplete(_) => (StatusCode::BAD_GATEWAY, "incomplete"),
            RouteError::Storage(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
            RouteError::Device(DeviceError::Unreachable(_)) => {
                (StatusCode::GATEWAY_TIMEOUT, "device_unreachable")
            }
            RouteError::Device(_) => (StatusCode::BAD_GATEWAY, "device"),
        };
        Self::new(status, code, e)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self)).into_response()
    }
}

type Result<T> = std::result::Result<T, ApiError>;

#[derive(Debug, Serialize, TS)]
#[ts(export, export_to = "../web-ui/src/types/")]
pub struct Session {
    /// Permits reading nmouse's state from worterbuch. None if that doesn't need a token.
    token: Option<String>,
}

#[derive(Debug, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "../web-ui/src/types/")]
pub struct ConnectionRequest {
    sender_id: Uuid,
    receiver_id: Uuid,
    /// Whether to enable the sender if it is inactive. The settings decide if missing.
    #[serde(default)]
    #[ts(optional)]
    enable_sender: Option<bool>,
}

/// Changes several connections at exactly the same time, and channel mappings right after.
#[derive(Debug, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "../web-ui/src/types/")]
pub struct SwitchRequest {
    changes: Vec<ConnectionChange>,
    #[serde(default)]
    #[ts(optional, as = "Option<Vec<DeviceMapping>>")]
    mappings: Vec<DeviceMapping>,
    /// In milliseconds since the UNIX epoch. As soon as possible if missing.
    #[serde(default)]
    #[ts(optional, type = "number")]
    at: Option<u64>,
    /// Whether to enable inactive senders. The settings decide if missing.
    #[serde(default)]
    #[ts(optional, as = "Option<bool>")]
    enable_senders: bool,
    /// Changes one connection after the other. Those that fail don't affect the others.
    #[serde(default)]
    #[ts(optional, as = "Option<bool>")]
    one_by_one: bool,
    /// The preset it comes from.
    #[serde(default)]
    #[ts(optional)]
    name: Option<String>,
}

#[derive(Debug, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "../web-ui/src/types/")]
pub struct ConnectionChange {
    receiver_id: Uuid,
    /// `null` to disconnect the receiver.
    sender_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "../web-ui/src/types/")]
pub struct SenderRequest {
    #[serde(default)]
    #[ts(optional)]
    active: Option<bool>,
    #[serde(default)]
    #[ts(optional, as = "Option<Vec<LegRequest>>")]
    legs: Vec<LegRequest>,
}

#[derive(Debug, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "../web-ui/src/types/")]
pub struct LegRequest {
    #[serde(default)]
    #[ts(optional, type = "string")]
    destination_ip: Option<Ipv4Addr>,
    #[serde(default)]
    #[ts(optional)]
    destination_port: Option<u16>,
}

#[derive(Debug, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "../web-ui/src/types/")]
pub struct MappingRequest {
    /// Other channels stay as they are.
    changes: Vec<ChannelChange>,
}

/// The channels of a device to map.
#[derive(Debug, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "../web-ui/src/types/")]
pub struct DeviceMapping {
    device_id: Uuid,
    changes: Vec<ChannelChange>,
}

/// Saves the current state as a preset.
#[derive(Debug, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "../web-ui/src/types/")]
pub struct PresetRequest {
    name: String,
    /// All if missing.
    #[serde(default)]
    #[ts(optional)]
    device_ids: Option<BTreeSet<Uuid>>,
}

#[derive(Debug, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export, export_to = "../web-ui/src/types/")]
pub struct PresetChange {
    name: String,
}

/// The web UI. `build.rs` makes sure that the folder exists.
#[derive(RustEmbed)]
#[folder = "web-ui/dist"]
struct Assets;

pub fn routes(api: Api) -> HttpRouter {
    HttpRouter::new()
        .route("/api/v1/session", get(session))
        .route("/api/v1/connections", post(connect))
        .route("/api/v1/connections/{receiver}", delete(disconnect))
        .route("/api/v1/switches", post(switch))
        .route("/api/v1/switches/{id}", delete(cancel_switch))
        .route("/api/v1/presets", post(save_preset))
        .route(
            "/api/v1/presets/{id}",
            patch(change_preset).delete(delete_preset),
        )
        .route("/api/v1/presets/{id}/overwrite", post(overwrite_preset))
        .route("/api/v1/senders/{id}", patch(change_sender))
        .route("/api/v1/devices/{id}/mapping", post(change_mapping))
        .route(
            "/api/v1/devices/{id}/mapping/refresh",
            post(refresh_mapping),
        )
        .route("/api/v1/statuses/{id}/reset", post(reset_status))
        .route("/api/v1/settings", put(save_settings))
        .route("/api/v1/resources/{kind}/{id}", get(resource))
        .fallback(get(asset))
        .with_state(api)
}

async fn session(State(api): State<Api>) -> Result<Response> {
    let token = api
        .tokens
        .as_ref()
        .map(Tokens::read_only)
        .transpose()
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", e))?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(Session { token }),
    )
        .into_response())
}

async fn connect(
    State(api): State<Api>,
    Json(request): Json<ConnectionRequest>,
) -> Result<StatusCode> {
    // not cancelled if the browser goes away, or else a half-finished change would be left behind
    finish(async move {
        api.router
            .connect(
                request.sender_id,
                request.receiver_id,
                request.enable_sender,
            )
            .await
    })
    .await
}

async fn disconnect(State(api): State<Api>, Path(receiver): Path<Uuid>) -> Result<StatusCode> {
    finish(async move { api.router.disconnect(receiver).await }).await
}

async fn switch(State(api): State<Api>, Json(request): Json<SwitchRequest>) -> Result<StatusCode> {
    let changes = request.changes.into_iter();
    let mappings = request.mappings.into_iter();
    let plan = Plan {
        at: request.at,
        changes: changes.map(|it| (it.receiver_id, it.sender_id)).collect(),
        mappings: mappings
            .map(|it| (it.device_id, ChannelChange::entries(it.changes)))
            .collect(),
        enable_senders: request.enable_senders,
        one_by_one: request.one_by_one,
        name: request.name,
    };
    finish(async move { api.switcher.start(plan).await }).await
}

async fn save_preset(
    State(api): State<Api>,
    Json(request): Json<PresetRequest>,
) -> Result<StatusCode> {
    finish(async move { api.presets.save(&request.name, request.device_ids).await }).await
}

async fn change_preset(
    State(api): State<Api>,
    Path(id): Path<Uuid>,
    Json(request): Json<PresetChange>,
) -> Result<StatusCode> {
    finish(async move { api.presets.rename(id, &request.name).await }).await
}

/// Replaces its content by the current state.
async fn overwrite_preset(State(api): State<Api>, Path(id): Path<Uuid>) -> Result<StatusCode> {
    finish(async move { api.presets.overwrite(id).await }).await
}

async fn delete_preset(State(api): State<Api>, Path(id): Path<Uuid>) -> Result<StatusCode> {
    finish(async move { api.presets.delete(id).await }).await
}

async fn cancel_switch(State(api): State<Api>, Path(id): Path<Uuid>) -> Result<StatusCode> {
    finish(async move { api.switcher.cancel(id).await }).await
}

async fn change_sender(
    State(api): State<Api>,
    Path(id): Path<Uuid>,
    Json(request): Json<SenderRequest>,
) -> Result<StatusCode> {
    let legs: Vec<LegChange> = request
        .legs
        .into_iter()
        .map(|leg| LegChange {
            destination_ip: leg.destination_ip,
            destination_port: leg.destination_port,
        })
        .collect();
    finish(async move { api.router.change_sender(id, request.active, &legs).await }).await
}

async fn change_mapping(
    State(api): State<Api>,
    Path(device): Path<Uuid>,
    Json(request): Json<MappingRequest>,
) -> Result<StatusCode> {
    let changes = ChannelChange::entries(request.changes);
    finish(async move { api.mapper.change(device, changes).await }).await
}

async fn refresh_mapping(State(api): State<Api>, Path(device): Path<Uuid>) -> Result<StatusCode> {
    finish(async move { api.mapper.refresh(device).await }).await
}

/// Resets the messages and counters of a sender or receiver.
async fn reset_status(State(api): State<Api>, Path(id): Path<Uuid>) -> Result<StatusCode> {
    finish(async move { api.monitors.reset(id).await }).await
}

async fn finish(
    change: impl Future<Output = std::result::Result<(), RouteError>> + Send + 'static,
) -> Result<StatusCode> {
    tokio::spawn(change)
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", e))??;
    Ok(StatusCode::NO_CONTENT)
}

async fn save_settings(
    State(api): State<Api>,
    Json(mut settings): Json<Settings>,
) -> Result<StatusCode> {
    settings.registry_url = settings
        .registry_url
        .map(|url| url.trim().to_owned())
        .filter(|url| !url.is_empty());
    if let Some(url) = &settings.registry_url
        && crate::registry::discovery::configured(url).is_none()
    {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid",
            format!("'{url}' is not a valid registry URL."),
        ));
    }
    api.settings
        .save(settings)
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", e))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn resource(
    State(api): State<Api>,
    Path((kind, id)): Path<(String, Uuid)>,
) -> Result<Json<Value>> {
    Kind::from_path(&kind)
        .and_then(|kind| api.model.read().raw(kind, id).cloned())
        .map(Json)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "not_found",
                "There is no such resource.",
            )
        })
}

async fn asset(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path.starts_with("api/") {
        return ApiError::new(StatusCode::NOT_FOUND, "not_found", "There is no such API.")
            .into_response();
    }
    // everything else is a page of the web UI
    let (path, file) = match Assets::get(path) {
        Some(file) => (path, file),
        None => match Assets::get("index.html") {
            Some(file) => ("index.html", file),
            None => {
                return (
                    StatusCode::NOT_FOUND,
                    "The web UI is not part of this build.",
                )
                    .into_response();
            }
        },
    };
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    // the names of the other files change with their content
    let cache = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    (
        [
            (header::CONTENT_TYPE, mime.as_ref().to_owned()),
            (header::CACHE_CONTROL, cache.to_owned()),
        ],
        file.data,
    )
        .into_response()
}
