//! A client for the HTTP APIs of devices: IS-05 and IS-08.

use crate::model::{Device, Kind};
use nmos_rs::{
    common::{ApiVersion, ErrorResponse},
    is_05::v1_1::{Constraints, Receiver, ReceiverPatch, Sender, SenderPatch},
    is_08::v1_0::{ActiveMap, Io, MapActivationRequest},
};
use reqwest::{Client, Method, StatusCode, header};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};
use thiserror::Error;
use tokio::sync::Semaphore;
use tracing::{debug, warn};
use uuid::Uuid;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// Some devices can't handle many requests at a time.
const REQUESTS_PER_DEVICE: usize = 4;

/// An API of a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Api {
    /// IS-05
    Connection,
    /// IS-08
    ChannelMapping,
    /// IS-12, which uses a WebSocket
    Control,
}

impl Api {
    fn control_type(self) -> &'static str {
        match self {
            Self::Connection => "urn:x-nmos:control:sr-ctrl/",
            Self::ChannelMapping => "urn:x-nmos:control:cm-ctrl/",
            Self::Control => "urn:x-nmos:control:ncp/",
        }
    }

    pub fn is_offered_by(self, device: &Device) -> bool {
        !self.urls(device).is_empty()
    }
}

impl fmt::Display for Api {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Connection => "IS-05 Connection API",
            Self::ChannelMapping => "IS-08 Channel Mapping API",
            Self::Control => "IS-12 Control Protocol",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DeviceError {
    #[error("The device can't be controlled, it has no {0}.")]
    NoControl(Api),
    #[error("The device can't be reached: {0}")]
    Unreachable(String),
    #[error("The device rejected the request ({status}): {message}")]
    Rejected { status: u16, message: String },
    #[error("The device sent an invalid response: {0}")]
    Invalid(String),
}

/// An error including its causes, which is where reqwest has the interesting part.
pub(super) fn describe(error: &dyn std::error::Error) -> String {
    let mut description = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        description = format!("{description}: {cause}");
        source = cause.source();
    }
    description
}

#[derive(Clone)]
pub struct ConnectionClient {
    http: Client,
    devices: Arc<Mutex<HashMap<Uuid, DeviceState>>>,
}

#[derive(Clone)]
struct DeviceState {
    limit: Arc<Semaphore>,
    /// The URLs that worked last.
    working: HashMap<Api, String>,
}

impl Default for DeviceState {
    fn default() -> Self {
        Self {
            limit: Arc::new(Semaphore::new(REQUESTS_PER_DEVICE)),
            working: HashMap::new(),
        }
    }
}

impl Api {
    /// The URLs of the API, newest version first, without trailing slash unless it matters. Those that
    /// need authorization come last. They are worth a try because not all devices enforce it, and
    /// otherwise the user gets to see the actual reason.
    pub(super) fn urls(self, device: &Device) -> Vec<String> {
        let mut apis: Vec<(bool, ApiVersion, String)> = device
            .controls
            .iter()
            .filter_map(|control| {
                let version: ApiVersion = control
                    .control_type
                    .strip_prefix(self.control_type())?
                    .parse()
                    .ok()?;
                let href = match self {
                    // used as it is
                    Self::Control => control.href.as_str(),
                    _ => control.href.trim_end_matches('/'),
                };
                (version.major == 1).then(|| {
                    (
                        control.authorization == Some(true),
                        version,
                        href.to_owned(),
                    )
                })
            })
            .collect();
        // stable, i.e. keeps the device's order within a version
        apis.sort_by_key(|(protected, version, _)| (*protected, std::cmp::Reverse(*version)));
        apis.into_iter().map(|(_, _, url)| url).collect()
    }
}

impl ConnectionClient {
    /// Fails if TLS can't be used, e.g. because the system has no CA certificates.
    pub fn new() -> reqwest::Result<Self> {
        let http = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()?;
        Ok(Self {
            http,
            devices: Arc::default(),
        })
    }
}

impl ConnectionClient {
    fn device(&self, id: Uuid) -> DeviceState {
        self.devices
            .lock()
            .expect("lock is never poisoned")
            .entry(id)
            .or_default()
            .clone()
    }

    /// Sends a request to the device, at the first of its URLs that can be reached.
    async fn request(
        &self,
        device: &Device,
        api: Api,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<reqwest::Response, DeviceError> {
        let mut urls = api.urls(device);
        let state = self.device(device.core.id);
        if let Some(working) = state.working.get(&api)
            && let Some(index) = urls.iter().position(|url| url == working)
        {
            urls[..=index].rotate_right(1);
        }
        let _permit = state.limit.acquire().await.expect("never closed");
        let mut error = DeviceError::NoControl(api);
        for base in urls {
            let url = format!("{base}/{path}");
            debug!("{method} {url}");
            let mut request = self.http.request(method.clone(), &url);
            if let Some(body) = &body {
                request = request.json(body);
            }
            match request.send().await {
                Ok(response) => {
                    self.devices
                        .lock()
                        .expect("lock is never poisoned")
                        .entry(device.core.id)
                        .or_default()
                        .working
                        .insert(api, base);
                    return accepted(response).await;
                }
                Err(e) => {
                    // the device may have received the request, so it is not sent again
                    let ambiguous = body.is_some() && !e.is_connect();
                    error = DeviceError::Unreachable(describe(&e));
                    if ambiguous {
                        break;
                    }
                }
            }
        }
        Err(error)
    }

    async fn get<T: DeserializeOwned>(
        &self,
        device: &Device,
        api: Api,
        path: &str,
    ) -> Result<T, DeviceError> {
        self.request(device, api, Method::GET, path, None)
            .await?
            .json()
            .await
            .map_err(|e| DeviceError::Invalid(describe(&e)))
    }

    pub async fn sender(
        &self,
        device: &Device,
        id: Uuid,
        what: &str,
    ) -> Result<Sender, DeviceError> {
        self.get(
            device,
            Api::Connection,
            &format!("single/senders/{id}/{what}"),
        )
        .await
    }

    pub async fn receiver(&self, device: &Device, id: Uuid) -> Result<Receiver, DeviceError> {
        self.get(
            device,
            Api::Connection,
            &format!("single/receivers/{id}/active"),
        )
        .await
    }

    pub async fn constraints(
        &self,
        device: &Device,
        kind: Kind,
        id: Uuid,
    ) -> Result<Constraints, DeviceError> {
        self.get(
            device,
            Api::Connection,
            &format!("single/{}/{id}/constraints", kind.path()),
        )
        .await
    }

    async fn patch(
        &self,
        device: &Device,
        kind: Kind,
        id: Uuid,
        patch: &impl Serialize,
    ) -> Result<(), DeviceError> {
        let body = serde_json::to_value(patch).map_err(|e| DeviceError::Invalid(e.to_string()))?;
        self.request(
            device,
            Api::Connection,
            Method::PATCH,
            &format!("single/{}/{id}/staged", kind.path()),
            Some(body),
        )
        .await
        .map(|_| ())
    }

    pub async fn patch_sender(
        &self,
        device: &Device,
        id: Uuid,
        patch: &SenderPatch,
    ) -> Result<(), DeviceError> {
        self.patch(device, Kind::Sender, id, patch).await
    }

    pub async fn patch_receiver(
        &self,
        device: &Device,
        id: Uuid,
        patch: &ReceiverPatch,
    ) -> Result<(), DeviceError> {
        self.patch(device, Kind::Receiver, id, patch).await
    }

    /// How many seconds the clock of a device is fast, at least, according to its web server. Their
    /// clocks have a resolution of a second. `None` if the device doesn't tell.
    pub async fn clock_error(&self, device: &Device) -> Option<f64> {
        let before = SystemTime::now();
        let response = self
            .request(device, Api::Connection, Method::GET, "", None)
            .await
            .ok()?;
        let after = SystemTime::now();
        let date = response.headers().get(header::DATE)?.to_str().ok()?;
        let date = httpdate::parse_http_date(date).ok()?;
        let seconds = |later: SystemTime, earlier: SystemTime| {
            later
                .duration_since(earlier)
                .map_or(0.0, |it| it.as_secs_f64())
        };
        let fast = seconds(date, after);
        let slow = seconds(before, date + Duration::from_secs(1));
        Some(fast - slow)
    }

    /// The inputs and outputs and how they are mapped.
    pub async fn mapping(&self, device: &Device) -> Result<(Io, ActiveMap), DeviceError> {
        tokio::try_join!(
            self.get(device, Api::ChannelMapping, "io"),
            self.get(device, Api::ChannelMapping, "map/active"),
        )
    }

    pub async fn change_mapping(
        &self,
        device: &Device,
        request: &MapActivationRequest,
    ) -> Result<(), DeviceError> {
        let body =
            serde_json::to_value(request).map_err(|e| DeviceError::Invalid(e.to_string()))?;
        let api = Api::ChannelMapping;
        self.request(device, api, Method::POST, "map/activations", Some(body))
            .await
            .map(|_| ())
    }

    /// The transport file of a sender and its media type.
    pub async fn transport_file(
        &self,
        device: &Device,
        sender: Uuid,
        manifest_href: Option<&str>,
    ) -> Result<(String, String), DeviceError> {
        let path = format!("single/senders/{sender}/transportfile");
        let response = match self
            .request(device, Api::Connection, Method::GET, &path, None)
            .await
        {
            Ok(response) => response,
            Err(e) => {
                // the URL IS-04 has, it also works for devices without IS-05
                let Some(href) = manifest_href else {
                    return Err(e);
                };
                debug!("No transport file from the Connection API ({e}), trying {href} …");
                match self.http.get(href).send().await {
                    Ok(response) => accepted(response).await?,
                    Err(manifest_error) => {
                        warn!("Could not get {href}: {}", describe(&manifest_error));
                        return Err(e);
                    }
                }
            }
        };
        let media_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty() && v != "text/plain")
            .unwrap_or_else(|| "application/sdp".to_owned());
        let data = response
            .text()
            .await
            .map_err(|e| DeviceError::Invalid(describe(&e)))?;
        Ok((data, media_type))
    }
}

/// Turns an error response into an error with the reason the device gave.
async fn accepted(response: reqwest::Response) -> Result<reqwest::Response, DeviceError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = response.text().await.unwrap_or_default();
    let message = serde_json::from_str::<ErrorResponse>(&body)
        .map(|e| e.error)
        .unwrap_or_else(|_| reason(status, &body));
    Err(DeviceError::Rejected {
        status: status.as_u16(),
        message,
    })
}

fn reason(status: StatusCode, body: &str) -> String {
    let body: String = body.trim().chars().take(200).collect();
    if body.is_empty() || body.starts_with('<') {
        status.canonical_reason().unwrap_or("no reason").to_owned()
    } else {
        body
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use serde_json::json;

    #[test]
    fn newest_connection_api_without_authorization_comes_first() {
        let device: Device = serde_json::from_value(json!({
            "id": Uuid::nil(), "version": "1:0", "label": "", "type": "x", "node_id": Uuid::nil(),
            "controls": [
                { "type": "urn:x-nmos:control:sr-ctrl/v1.0", "href": "http://a/v1.0/" },
                { "type": "urn:x-nmos:control:sr-ctrl/v1.1", "href": "http://a/v1.1/" },
                { "type": "urn:x-nmos:control:sr-ctrl/v1.1", "href": "http://b/v1.1" },
                { "type": "urn:x-nmos:control:sr-ctrl/v1.1", "href": "http://c/", "authorization": true },
                { "type": "urn:x-nmos:control:sr-ctrl/v2.0", "href": "http://d/" },
                { "type": "urn:x-nmos:control:cm-ctrl/v1.0", "href": "http://e/" }
            ]
        }))
        .unwrap();
        assert_eq!(
            Api::Connection.urls(&device),
            [
                "http://a/v1.1",
                "http://b/v1.1",
                "http://a/v1.0",
                "http://c"
            ]
        );
        assert_eq!(Api::ChannelMapping.urls(&device), ["http://e"]);
    }
}
