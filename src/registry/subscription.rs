//! Keeps the model in sync with a registry by means of the Query API's WebSocket subscriptions.

use super::discovery::RegistryService;
use crate::model::{Change, Kind, Origin, RegistryStatus, SharedModel, parse::id_of};
use futures_util::{SinkExt, StreamExt, future::try_join_all};
use nmos_rs::{
    common::ApiVersion,
    is_04::v1_3::query_api::{DataGrain, Subscription, SubscriptionRequest},
};
use reqwest::{Client, StatusCode, Url, header};
use serde_json::{Map, Value, json};
use std::{collections::HashSet, sync::Arc, time::Duration};
use thiserror::Error;
use tokio::{
    net::TcpStream,
    select,
    sync::{Notify, watch},
    time::{Instant, interval, sleep, timeout},
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};
use tosub::Subsystem;
use tracing::{debug, info, warn};
use uuid::Uuid;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_UPDATE_RATE_MS: u64 = 100;
/// How often a WebSocket is probed, so that a registry that vanished is noticed.
const PING_INTERVAL: Duration = Duration::from_secs(5);
const PING_TIMEOUT: Duration = Duration::from_secs(16);
const RETRY_MIN: Duration = Duration::from_millis(500);
const RETRY_MAX: Duration = Duration::from_secs(10);
/// A connection that lasted this long was a working one.
const STABLE: Duration = Duration::from_secs(30);
const PAGE_LIMIT: usize = 1000;

#[derive(Debug, Error)]
pub enum RegistryError {
    #[error("{0}")]
    Http(#[from] reqwest::Error),
    #[error("{url} returned {status}")]
    Status { url: String, status: StatusCode },
    #[error("no common API version, the registry supports {0}")]
    Versions(String),
    #[error("invalid URL '{0}'")]
    Url(String),
    #[error("WebSocket: {0}")]
    WebSocket(Box<tokio_tungstenite::tungstenite::Error>),
    #[error("the WebSocket was closed")]
    Closed,
    #[error("the registry does not respond any more")]
    Timeout,
}

impl From<tokio_tungstenite::tungstenite::Error> for RegistryError {
    fn from(e: tokio_tungstenite::tungstenite::Error) -> Self {
        Self::WebSocket(Box::new(e))
    }
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// The client to use the Query API with.
pub fn http_client() -> reqwest::Result<Client> {
    Client::builder().timeout(REQUEST_TIMEOUT).build()
}

/// Stays connected to one of the `services`, the one with the highest priority that works.
pub async fn run(
    subsys: Subsystem,
    model: SharedModel,
    mut services: watch::Receiver<Vec<RegistryService>>,
    requery: Arc<Notify>,
    http: Client,
) {
    let mut failed: Vec<String> = Vec::new();
    let mut retry = RETRY_MIN;
    loop {
        let mut candidates = services.borrow_and_update().clone();
        candidates.sort_by(|a, b| (a.priority, &a.url).cmp(&(b.priority, &b.url)));
        if candidates.iter().all(|c| failed.contains(&c.url)) {
            // start over
            failed.clear();
        }
        let next = candidates.into_iter().find(|c| !failed.contains(&c.url));
        let Some(service) = next else {
            model.update(|m| {
                m.registry = RegistryStatus {
                    error: Some("No NMOS registry found yet.".to_owned()),
                    ..Default::default()
                }
            });
            select! {
                changed = services.changed() => if changed.is_err() { break } else { continue },
                _ = subsys.shutdown_requested() => break,
            }
        };

        let started = Instant::now();
        let session = Session {
            http: &http,
            model: &model,
            service: &service,
        };
        let error = select! {
            result = session.run() => match result {
                Ok(never) => match never {},
                Err(e) => e,
            },
            // only leave a working registry if it is not to be used any more
            _ = gone(&mut services, &service) => {
                info!("Disconnecting from NMOS registry {}.", service.url);
                model.update(|m| m.registry.connected = false);
                continue;
            }
            _ = subsys.shutdown_requested() => break,
        };
        warn!("Lost NMOS registry {}: {error}", service.url);
        model.update(|m| {
            m.registry = RegistryStatus {
                connected: false,
                url: Some(service.url.clone()),
                name: Some(service.name.clone()),
                api_version: None,
                error: Some(error.to_string()),
            }
        });
        if started.elapsed() > STABLE {
            retry = RETRY_MIN;
            failed.clear();
        }
        failed.push(service.url);
        requery.notify_one();
        select! {
            _ = sleep(retry) => {}
            _ = subsys.shutdown_requested() => break,
        }
        retry = (retry * 2).min(RETRY_MAX);
    }
}

/// Waits until `current` is not among the services any more.
async fn gone(services: &mut watch::Receiver<Vec<RegistryService>>, current: &RegistryService) {
    // an error means that discovery ended, which happens when shutting down
    if services
        .wait_for(|s| !s.iter().any(|s| s.url == current.url))
        .await
        .is_err()
    {
        std::future::pending::<()>().await;
    }
}

enum Never {}

struct Session<'a> {
    http: &'a Client,
    model: &'a SharedModel,
    service: &'a RegistryService,
}

/// What a WebSocket told about a type of resources since it was opened.
#[derive(Default)]
struct Seen {
    present: HashSet<Uuid>,
    removed: HashSet<Uuid>,
}

impl Session<'_> {
    async fn run(&self) -> Result<Never, RegistryError> {
        let version = self.negotiate_version().await?;
        let base = format!("{}/x-nmos/query/{version}", self.service.url);
        info!("Connecting to NMOS registry {base} …");

        let mut sockets = try_join_all(Kind::ALL.map(|kind| self.subscribe(&base, kind))).await?;
        let mut seen: Vec<Seen> = Kind::ALL.iter().map(|_| Seen::default()).collect();

        // The sockets are opened first, so nothing can change unnoticed between listing and
        // subscribing. What they deliver meanwhile is buffered.
        let lists = try_join_all(Kind::ALL.map(|kind| self.list(&base, kind))).await?;

        // drain what is there already, it is at least as recent as the lists
        for ((kind, socket), seen) in Kind::ALL.iter().zip(&mut sockets).zip(&mut seen) {
            while let Ok(message) = timeout(Duration::from_millis(1), socket.next()).await {
                self.handle(*kind, version, message, seen)?;
            }
        }
        for ((kind, list), seen) in Kind::ALL.iter().zip(lists).zip(&seen) {
            let mut listed = HashSet::new();
            for resource in list {
                match id_of(&resource) {
                    Some(id) if seen.present.contains(&id) || seen.removed.contains(&id) => {
                        listed.insert(id);
                    }
                    _ => listed.extend(self.model.upsert(*kind, version, resource, Origin::Sync)),
                }
            }
            let known = self.model.read().ids(*kind);
            for id in known {
                if !listed.contains(&id) && !seen.present.contains(&id) {
                    self.model.remove(*kind, id);
                }
            }
        }

        self.model.update(|m| {
            m.registry = RegistryStatus {
                connected: true,
                url: Some(self.service.url.clone()),
                name: Some(self.service.name.clone()),
                api_version: Some(version.to_string()),
                error: None,
            }
        });
        self.model.notify(Change::Synchronized);
        info!("Connected to NMOS registry {base}.");

        let mut watchers = Vec::new();
        for ((kind, socket), seen) in Kind::ALL.into_iter().zip(sockets).zip(seen) {
            watchers.push(self.watch(kind, version, socket, seen));
        }
        match try_join_all(watchers).await?.into_iter().next() {
            Some(never) => match never {},
            None => Err(RegistryError::Closed),
        }
    }

    /// The newest version that was advertised and that the registry actually has.
    async fn negotiate_version(&self) -> Result<ApiVersion, RegistryError> {
        let url = format!("{}/x-nmos/query/", self.service.url);
        let versions: Vec<String> = ok(self.http.get(url).send().await?)?.json().await?;
        let supported: Vec<ApiVersion> = versions
            .iter()
            .filter_map(|v| v.trim_end_matches('/').parse().ok())
            .collect();
        self.service
            .versions
            .iter()
            .copied()
            .find(|v| supported.contains(v))
            .ok_or_else(|| RegistryError::Versions(versions.join(", ")))
    }

    async fn subscribe(&self, base: &str, kind: Kind) -> Result<Socket, RegistryError> {
        let request = |params: Map<String, Value>| {
            // the attributes all versions have
            let request = SubscriptionRequest {
                max_update_rate_ms: MAX_UPDATE_RATE_MS,
                persist: false,
                secure: None,
                resource_path: kind.resource_path(),
                params,
                authorization: None,
                extensions: Map::new(),
            };
            self.http
                .post(format!("{base}/subscriptions"))
                .json(&request)
                .send()
        };
        let mut downgrade = Map::new();
        downgrade.insert("query.downgrade".to_owned(), json!("v1.0"));
        let mut response = request(downgrade).await?;
        if response.status() == StatusCode::NOT_IMPLEMENTED {
            warn!("The registry can't deliver resources of older API versions.");
            response = request(Map::new()).await?;
        }
        // v1.0 subscriptions lack `secure`, all that matters is the URL
        let subscription: Value = ok(response)?.json().await?;
        let href = serde_json::from_value::<Subscription>(subscription.clone())
            .map(|s| s.ws_href)
            .ok()
            .or_else(|| Some(subscription.get("ws_href")?.as_str()?.to_owned()))
            .ok_or_else(|| RegistryError::Url(subscription.to_string()))?;
        self.open(&href).await
    }

    /// Opens a WebSocket. The registry may advertise itself with an address that can't be reached
    /// from here, so the host that is known to work is tried as well.
    async fn open(&self, href: &str) -> Result<Socket, RegistryError> {
        let error = match timeout(REQUEST_TIMEOUT, connect_async(href)).await {
            Ok(Ok((socket, _))) => return Ok(socket),
            Ok(Err(e)) => e.into(),
            Err(_) => RegistryError::Timeout,
        };
        let mut url = Url::parse(href).map_err(|_| RegistryError::Url(href.to_owned()))?;
        let service = Url::parse(&self.service.url)
            .map_err(|_| RegistryError::Url(self.service.url.clone()))?;
        if url.host() == service.host() || url.set_host(service.host_str()).is_err() {
            return Err(error);
        }
        debug!("Could not connect to {href} ({error}), trying {url} …");
        match timeout(REQUEST_TIMEOUT, connect_async(url.as_str())).await {
            Ok(result) => Ok(result?.0),
            Err(_) => Err(RegistryError::Timeout),
        }
    }

    /// All resources of a type. They are only parsed one by one later on, so that a faulty one
    /// doesn't affect the others.
    async fn list(&self, base: &str, kind: Kind) -> Result<Vec<Value>, RegistryError> {
        let list_url = format!("{base}/{}", kind.path());
        let mut query =
            format!("query.downgrade=v1.0&paging.order=create&paging.limit={PAGE_LIMIT}");
        let mut visited = HashSet::new();
        let mut resources = Vec::new();
        // pages go from the newest resources to the oldest ones
        while visited.insert(query.clone()) {
            let mut response = self.http.get(format!("{list_url}?{query}")).send().await?;
            if response.status() == StatusCode::NOT_IMPLEMENTED && visited.len() == 1 {
                // no downgrade queries or no paging
                response = self.http.get(&list_url).send().await?;
            }
            let response = ok(response)?;
            let header = |name: &str| {
                response
                    .headers()
                    .get(name)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned)
            };
            let complete = header("x-paging-since").is_some_and(|since| since == "0:0");
            // only the query is of interest, the host may not be reachable from here
            let previous = response
                .headers()
                .get_all(header::LINK)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .find_map(|links| link(links, "prev"))
                .and_then(|url| url.split_once('?').map(|(_, query)| query.to_owned()));
            let page: Vec<Value> = response.json().await?;
            let empty = page.is_empty();
            resources.extend(page);
            match previous {
                Some(previous) if !complete && !empty => query = previous,
                _ => break,
            }
        }
        Ok(resources)
    }

    async fn watch(
        &self,
        kind: Kind,
        version: ApiVersion,
        mut socket: Socket,
        mut seen: Seen,
    ) -> Result<Never, RegistryError> {
        let mut ping = interval(PING_INTERVAL);
        let mut last_message = Instant::now();
        loop {
            select! {
                message = socket.next() => {
                    last_message = Instant::now();
                    self.handle(kind, version, message, &mut seen)?;
                }
                _ = ping.tick() => {
                    if last_message.elapsed() > PING_TIMEOUT {
                        return Err(RegistryError::Timeout);
                    }
                    timeout(REQUEST_TIMEOUT, socket.send(Message::Ping(Vec::new().into())))
                        .await
                        .map_err(|_| RegistryError::Timeout)??;
                }
            }
        }
    }

    fn handle(
        &self,
        kind: Kind,
        version: ApiVersion,
        message: Option<Result<Message, tokio_tungstenite::tungstenite::Error>>,
        seen: &mut Seen,
    ) -> Result<(), RegistryError> {
        let text = match message {
            None | Some(Ok(Message::Close(_))) => return Err(RegistryError::Closed),
            Some(Err(e)) => return Err(e.into()),
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(_)) => return Ok(()),
        };
        let grain: DataGrain<Value> = match serde_json::from_str(&text) {
            Ok(grain) => grain,
            Err(e) => {
                warn!("Ignoring faulty message for /{}: {e}", kind.path());
                return Ok(());
            }
        };
        let kind = Kind::from(grain.grain.topic);
        for change in grain.grain.data {
            match change.post {
                Some(resource) => {
                    seen.present.insert(change.path);
                    seen.removed.remove(&change.path);
                    // the initial state has identical `pre` and `post`
                    let origin = match change.pre {
                        Some(_) => Origin::Sync,
                        None => Origin::Live,
                    };
                    self.model.upsert(kind, version, resource, origin);
                }
                None => {
                    seen.present.remove(&change.path);
                    seen.removed.insert(change.path);
                    self.model.remove(kind, change.path);
                }
            }
        }
        Ok(())
    }
}

fn ok(response: reqwest::Response) -> Result<reqwest::Response, RegistryError> {
    if response.status().is_success() {
        Ok(response)
    } else {
        Err(RegistryError::Status {
            url: response.url().to_string(),
            status: response.status(),
        })
    }
}

/// The URL of a relation in a `Link` header.
fn link(header: &str, relation: &str) -> Option<String> {
    // splitting at `<` rather than at `,`, which may be part of a URL
    header.split('<').find_map(|link| {
        let (url, params) = link.split_once('>')?;
        params
            .replace(['"', ' '], "")
            .split([';', ','])
            .any(|p| p == format!("rel={relation}"))
            .then(|| url.to_owned())
    })
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn links_are_found() {
        let header =
            r#"<http://r/x?a=1,2&paging.until=0:0>; rel="prev", <http://r/x?b=2>; rel="next""#;
        assert_eq!(
            link(header, "prev").as_deref(),
            Some("http://r/x?a=1,2&paging.until=0:0")
        );
        assert_eq!(link(header, "next").as_deref(), Some("http://r/x?b=2"));
        assert_eq!(link(header, "first"), None);
    }
}
