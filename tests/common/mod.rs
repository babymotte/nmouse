//! A small NMOS registry and device, and a client that sees what the web UI sees.

use axum::{
    Json, Router,
    extract::{
        Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt};
use nmouse::config::Config;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{net::TcpListener, sync::broadcast, task::JoinHandle, time::Instant};
use uuid::Uuid;

type Resources = BTreeMap<(String, String), Value>;

pub struct RegistryState {
    resources: Mutex<Resources>,
    events: broadcast::Sender<Value>,
    disconnect: broadcast::Sender<()>,
    address: Mutex<Option<SocketAddr>>,
    pub downgrade: bool,
    pub requests: Mutex<Vec<String>>,
    page: usize,
}

#[derive(Clone)]
pub struct FakeRegistry {
    pub state: Arc<RegistryState>,
}

fn grain(kind: &str, data: Vec<Value>) -> Value {
    json!({
        "grain_type": "event", "source_id": Uuid::nil(), "flow_id": Uuid::nil(),
        "origin_timestamp": "1:0", "sync_timestamp": "1:0", "creation_timestamp": "1:0",
        "rate": { "numerator": 0, "denominator": 1 },
        "duration": { "numerator": 0, "denominator": 1 },
        "grain": { "type": "urn:x-nmos:format:data.event", "topic": format!("/{kind}/"), "data": data }
    })
}

impl FakeRegistry {
    pub async fn start() -> (Self, JoinHandle<()>) {
        Self::with(true).await
    }

    pub async fn with(downgrade: bool) -> (Self, JoinHandle<()>) {
        let registry = Self {
            state: Arc::new(RegistryState {
                resources: Mutex::default(),
                events: broadcast::channel(1000).0,
                disconnect: broadcast::channel(10).0,
                address: Mutex::default(),
                downgrade,
                requests: Mutex::default(),
                page: 2,
            }),
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let task = registry.serve(listener);
        (registry, task)
    }

    fn serve(&self, listener: TcpListener) -> JoinHandle<()> {
        *self.state.address.lock().unwrap() = Some(listener.local_addr().unwrap());
        let app = Router::new()
            .route(
                "/x-nmos/query/",
                get(async || Json(json!(["v1.2/", "v1.3/"]))),
            )
            .route("/x-nmos/query/v1.3/subscriptions", post(subscribe))
            .route("/x-nmos/query/v1.3/{kind}", get(list))
            .route("/ws/{kind}", get(socket))
            .with_state(self.state.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() })
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.state.address.lock().unwrap().unwrap())
    }

    /// Closes all WebSockets.
    pub fn drop_connections(&self) {
        self.state.disconnect.send(()).ok();
    }

    pub fn put(&self, kind: &str, resource: Value) {
        let id = resource["id"].as_str().unwrap().to_owned();
        let old = self.put_silently(kind, resource.clone());
        let mut change = json!({ "path": id, "post": resource });
        if let Some(old) = old {
            change["pre"] = old;
        }
        self.state.events.send(grain(kind, vec![change])).ok();
    }

    /// Changes a resource without telling anyone.
    pub fn put_silently(&self, kind: &str, resource: Value) -> Option<Value> {
        let id = resource["id"].as_str().unwrap().to_owned();
        let mut resources = self.state.resources.lock().unwrap();
        resources.insert((kind.to_owned(), id), resource)
    }

    pub fn get(&self, kind: &str, id: Uuid) -> Value {
        self.state.resources.lock().unwrap()[&(kind.to_owned(), id.to_string())].clone()
    }

    pub fn remove(&self, kind: &str, id: Uuid) {
        if let Some(old) = self.remove_silently(kind, id) {
            let change = json!({ "path": id, "pre": old });
            self.state.events.send(grain(kind, vec![change])).ok();
        }
    }

    pub fn remove_silently(&self, kind: &str, id: Uuid) -> Option<Value> {
        let mut resources = self.state.resources.lock().unwrap();
        resources.remove(&(kind.to_owned(), id.to_string()))
    }
}

async fn subscribe(
    State(state): State<Arc<RegistryState>>,
    Json(request): Json<Value>,
) -> Response {
    if !state.downgrade && !request["params"].as_object().unwrap().is_empty() {
        return StatusCode::NOT_IMPLEMENTED.into_response();
    }
    let kind = request["resource_path"].as_str().unwrap().to_owned();
    let port = state.address.lock().unwrap().unwrap().port();
    // a host that can't be reached, the client has to fall back to the one it knows
    let subscription = json!({
        "id": Uuid::new_v4(), "ws_href": format!("ws://registry.invalid:{port}/ws{kind}"),
        "max_update_rate_ms": request["max_update_rate_ms"], "persist": false, "secure": false,
        "resource_path": kind, "params": request["params"]
    });
    (StatusCode::CREATED, Json(subscription)).into_response()
}

/// Pages from newest to oldest, like nmos-cpp does.
async fn list(
    State(state): State<Arc<RegistryState>>,
    Path(kind): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if !state.downgrade && query.contains_key("query.downgrade") {
        return StatusCode::NOT_IMPLEMENTED.into_response();
    }
    state.requests.lock().unwrap().push(kind.clone());
    let all: Vec<Value> = {
        let resources = state.resources.lock().unwrap();
        resources
            .iter()
            .filter(|((k, _), _)| *k == kind)
            .map(|(_, r)| r.clone())
            .collect()
    };
    let end = query.get("paging.until").map_or(all.len(), |until| {
        until.split(':').next().unwrap().parse().unwrap()
    });
    let start = end.saturating_sub(state.page);
    let mut headers = HeaderMap::new();
    headers.insert("X-Paging-Since", format!("{start}:0").parse().unwrap());
    let link = format!(
        "<http://registry.invalid/x-nmos/query/v1.3/{kind}?paging.until={start}:0>; rel=\"prev\""
    );
    headers.insert("Link", link.parse().unwrap());
    (headers, Json(all[start..end].to_vec())).into_response()
}

async fn socket(
    State(state): State<Arc<RegistryState>>,
    Path(kind): Path<String>,
    upgrade: WebSocketUpgrade,
) -> Response {
    upgrade.on_upgrade(async move |mut socket: WebSocket| {
        let mut events = state.events.subscribe();
        let mut disconnect = state.disconnect.subscribe();
        let initial: Vec<Value> = {
            let resources = state.resources.lock().unwrap();
            resources
                .iter()
                .filter(|((k, _), _)| *k == kind)
                .map(|((_, id), r)| json!({ "path": id, "pre": r, "post": r }))
                .collect()
        };
        if !initial.is_empty() {
            let text = grain(&kind, initial).to_string();
            socket.send(Message::Text(text.into())).await.ok();
        }
        loop {
            tokio::select! {
                event = events.recv() => {
                    let event = event.unwrap();
                    if event["grain"]["topic"] == format!("/{kind}/")
                        && socket.send(Message::Text(event.to_string().into())).await.is_err()
                    {
                        break;
                    }
                }
                message = socket.recv() => if message.is_none() { break },
                _ = disconnect.recv() => break,
            }
        }
    })
}

/// How a fake device behaves.
#[derive(Default)]
pub struct Behaviour {
    /// Fails all requests with this message.
    pub error: Option<String>,
    /// Doesn't tell the registry about changes.
    pub silent: bool,
    pub delay: Duration,
    /// Accepts scheduled activations but answers too late.
    pub hangs: bool,
    /// Accepts scheduled activations but doesn't perform them.
    pub is_forgetful: bool,
    /// How many seconds the clock is slow.
    pub is_slow_by: u64,
}

pub struct DeviceState {
    registry: FakeRegistry,
    pub behaviour: Mutex<Behaviour>,
    active: Mutex<HashMap<String, Value>>,
    /// The scheduled activations by sender or receiver.
    pub scheduled: Mutex<HashMap<String, Value>>,
    /// The requests to change something.
    pub patches: Mutex<Vec<(String, Value)>>,
    pub constraints: Mutex<Value>,
    /// The inputs and outputs of the Channel Mapping API.
    pub io: Mutex<Value>,
    /// The mapping by output and channel.
    map: Mutex<Value>,
    device: Uuid,
    /// The objects of the control protocol by ID.
    pub monitors: Mutex<BTreeMap<u64, FakeMonitor>>,
    /// Notifications for everyone who is connected, `None` closes the connections.
    control: broadcast::Sender<Option<Value>>,
}

/// The status monitor of a sender or receiver.
#[derive(Clone)]
pub struct FakeMonitor {
    is_sender: bool,
    /// By level and index.
    properties: BTreeMap<(u64, u64), Value>,
    /// Lost packets or transmission errors.
    pub counter: u64,
}

/// A device with a sender and a receiver.
pub struct FakeDevice {
    pub state: Arc<DeviceState>,
    pub device: Uuid,
    pub sender: Uuid,
    pub receiver: Uuid,
    pub url: String,
}

static NEXT_VERSION: AtomicU64 = AtomicU64::new(1);

pub fn version() -> String {
    let version = NEXT_VERSION.fetch_add(1, Ordering::Relaxed);
    format!("{version}:0")
}

impl FakeDevice {
    /// Starts a device and registers it.
    pub async fn start(registry: &FakeRegistry, label: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let id = Uuid::new_v4();
        let device = Self {
            state: Arc::new(DeviceState {
                io: Mutex::default(),
                map: Mutex::default(),
                monitors: Mutex::default(),
                control: broadcast::channel(100).0,
                device: id,
                registry: registry.clone(),
                behaviour: Mutex::default(),
                active: Mutex::default(),
                scheduled: Mutex::default(),
                patches: Mutex::default(),
                constraints: Mutex::new(json!([
                    { "destination_ip": {}, "destination_port": {}, "rtp_enabled": {} },
                    { "destination_ip": {}, "destination_port": {}, "rtp_enabled": {} }
                ])),
            }),
            device: id,
            sender: Uuid::new_v4(),
            receiver: Uuid::new_v4(),
            url,
        };
        let app = Router::new()
            .route("/c/v1.1/", get(base))
            .route("/c/v1.1/single/{kind}/{id}/{what}", get(read).patch(stage))
            .route("/ncp/", get(control))
            .route("/m/v1.0/{*path}", get(read_mapping).post(change_mapping))
            .with_state(device.state.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        {
            let mut active = device.state.active.lock().unwrap();
            let activation =
                json!({ "mode": null, "requested_time": null, "activation_time": null });
            active.insert(device.sender.to_string(), json!({
                "receiver_id": null, "master_enable": true, "activation": activation,
                "transport_params": [
                    { "source_ip": "10.0.0.1", "destination_ip": "239.0.0.1", "destination_port": 5004, "rtp_enabled": true },
                    { "source_ip": "10.0.0.1", "destination_ip": "239.0.0.2", "destination_port": 5004, "rtp_enabled": false }
                ]
            }));
            active.insert(device.receiver.to_string(), json!({
                "sender_id": null, "master_enable": false, "activation": activation,
                "transport_file": { "data": null, "type": null },
                "transport_params": [
                    { "source_ip": null, "multicast_ip": null, "interface_ip": "auto", "destination_port": 5004, "rtp_enabled": true },
                    { "source_ip": null, "multicast_ip": null, "interface_ip": "auto", "destination_port": 5004, "rtp_enabled": true }
                ]
            }));
        }
        device.register(label);
        device
    }

    pub fn register(&self, label: &str) {
        let registry = &self.state.registry;
        let node = Uuid::new_v4();
        registry.put("nodes", json!({
            "id": node, "version": version(), "label": label, "description": "", "tags": {},
            "href": self.url, "caps": {}, "api": { "versions": ["v1.3"], "endpoints": [] },
            "services": [], "clocks": [{ "name": "clk0", "ref_type": "internal" }],
            "interfaces": [{ "name": "eth0", "chassis_id": null, "port_id": "00-00-00-00-00-01" }]
        }));
        registry.put("devices", json!({
            "id": self.device, "version": version(), "label": label, "description": "", "tags": {},
            "type": "urn:x-nmos:device:generic", "node_id": node, "senders": [], "receivers": [],
            "controls": [{ "type": "urn:x-nmos:control:sr-ctrl/v1.1", "href": format!("{}/c/v1.1/", self.url) }]
        }));
        let (source, flow) = (Uuid::new_v4(), Uuid::new_v4());
        registry.put("sources", json!({
            "id": source, "version": version(), "label": label, "description": "", "tags": {},
            "caps": {}, "device_id": self.device, "parents": [], "clock_name": "clk0",
            "format": "urn:x-nmos:format:audio", "channels": [{ "label": "L" }, { "label": "R" }]
        }));
        registry.put(
            "flows",
            json!({
                "id": flow, "version": version(), "label": label, "description": "", "tags": {},
                "source_id": source, "device_id": self.device, "parents": [],
                "format": "urn:x-nmos:format:audio", "media_type": "audio/L24",
                "sample_rate": { "numerator": 48000 }, "bit_depth": 24
            }),
        );
        self.register_sender(Some(flow));
        self.register_receiver();
    }

    pub fn register_sender(&self, flow: Option<Uuid>) {
        let active =
            self.state.active.lock().unwrap()[&self.sender.to_string()]["master_enable"].clone();
        self.state.registry.put("senders", json!({
            "id": self.sender, "version": version(), "label": "out", "description": "", "tags": {},
            "device_id": self.device, "flow_id": flow, "transport": "urn:x-nmos:transport:rtp.mcast",
            "manifest_href": null, "interface_bindings": ["eth0"],
            "subscription": { "active": active, "receiver_id": null }
        }));
    }

    pub fn register_receiver(&self) {
        let active = self.state.active.lock().unwrap()[&self.receiver.to_string()].clone();
        self.state.registry.put("receivers", json!({
            "id": self.receiver, "version": version(), "label": "in", "description": "", "tags": {},
            "device_id": self.device, "transport": "urn:x-nmos:transport:rtp",
            "format": "urn:x-nmos:format:audio", "caps": { "media_types": ["audio/L24"] },
            "interface_bindings": ["eth0"],
            "subscription": { "active": active["master_enable"], "sender_id": active["sender_id"] }
        }));
    }

    /// Adds a sender or receiver like the one the device already has, with a group hint.
    pub fn add(&self, kind: &str, label: &str, group: &str) -> Uuid {
        let template = if kind == "senders" {
            self.sender
        } else {
            self.receiver
        };
        let id = Uuid::new_v4();
        {
            let mut active = self.state.active.lock().unwrap();
            let state = active[&template.to_string()].clone();
            active.insert(id.to_string(), state);
        }
        let mut resource = self.state.registry.get(kind, template);
        resource["id"] = json!(id);
        resource["label"] = json!(label);
        resource["tags"] = json!({ "urn:x-nmos:tag:grouphint/v1.0": [group] });
        self.state.registry.put(kind, resource);
        id
    }

    /// Adds a Channel Mapping API: an input for the receiver, one with `channels` local channels that
    /// can only be mapped in pairs, an output for the sender, and one with `channels` local
    /// channels which are all mapped to nothing.
    pub fn add_mapping(&self, channels: usize) {
        let registry = &self.state.registry;
        let labels = |count: usize| -> Vec<Value> {
            (1..=count)
                .map(|i| json!({ "label": format!("Ch {i}") }))
                .collect()
        };
        let properties = |name: &str| json!({ "name": name, "description": "" });
        let stereo = json!([{ "label": "Left" }, { "label": "Right" }]);
        let source = registry.get("senders", self.sender)["flow_id"]
            .as_str()
            .map(|flow| registry.get("flows", flow.parse().unwrap())["source_id"].clone());
        *self.state.io.lock().unwrap() = json!({
            "inputs": {
                "rx": {
                    "properties": properties("in"), "channels": stereo,
                    "parent": { "id": self.receiver, "type": "receiver" },
                    "caps": { "reordering": true, "block_size": 1 }
                },
                "mics": {
                    "properties": properties("Mics"), "channels": labels(channels),
                    "parent": { "id": null, "type": null },
                    "caps": { "reordering": true, "block_size": 2 }
                }
            },
            "outputs": {
                "tx": {
                    "properties": properties("out"), "channels": stereo, "source_id": source,
                    "caps": { "routable_inputs": ["mics", null] }
                },
                "speakers": {
                    "properties": properties("Speakers"), "channels": labels(channels),
                    "source_id": null, "caps": { "routable_inputs": null }
                }
            }
        });
        let unrouted = |count: usize| -> Value {
            let channels = (0..count).map(|i| {
                let entry = json!({ "input": null, "channel_index": null });
                (i.to_string(), entry)
            });
            Value::Object(channels.collect())
        };
        *self.state.map.lock().unwrap() =
            json!({ "tx": unrouted(2), "speakers": unrouted(channels) });
        let mut device = registry.get("devices", self.device);
        device["version"] = json!(version());
        device["controls"].as_array_mut().unwrap().push(json!({
            "type": "urn:x-nmos:control:cm-ctrl/v1.0", "href": format!("{}/m/v1.0/", self.url)
        }));
        registry.put("devices", device);
    }

    /// Changes the channel mapping like another controller would.
    pub fn map(&self, output: &str, channel: u32, input: &str, input_channel: u32) {
        let entry = json!({ "input": input, "channel_index": input_channel });
        apply_mapping(
            &self.state,
            &json!({ output: { channel.to_string(): entry } }),
        );
    }

    /// Adds the control protocol with monitors for the sender (object 11) and receiver (object 12),
    /// which are healthy.
    pub fn add_monitors(&self) {
        self.add_monitor(11, true, self.sender);
        self.add_monitor(12, false, self.receiver);
        let registry = &self.state.registry;
        let mut device = registry.get("devices", self.device);
        device["version"] = json!(version());
        device["controls"].as_array_mut().unwrap().push(json!({
            "type": "urn:x-nmos:control:ncp/v1.0",
            "href": format!("{}/ncp/", self.url.replace("http", "ws"))
        }));
        registry.put("devices", device);
    }

    /// Adds the monitor of a sender or receiver to a block.
    pub fn add_monitor(&self, oid: u64, is_sender: bool, resource: Uuid) {
        let kind = if is_sender { "sender" } else { "receiver" };
        let mut properties: BTreeMap<_, _> = [((3, 1), json!(1)), ((3, 2), Value::Null)].into();
        for index in [1, 4, 7, 11] {
            properties.insert((4, index), json!(1));
            properties.insert((4, index + 1), Value::Null);
            properties.insert((4, index + 2), json!(0));
        }
        properties.insert((4, 10), json!("00-01"));
        let touchpoint = json!([{ "contextNamespace": "x-nmos",
            "resource": { "resourceType": kind, "id": resource } }]);
        properties.insert((1, 7), touchpoint);
        let monitor = FakeMonitor {
            is_sender,
            properties,
            counter: 0,
        };
        self.state.monitors.lock().unwrap().insert(oid, monitor);
        // the members of the block have changed
        self.notify(10, (2, 2), json!([]));
    }

    pub fn set_status(&self, oid: u64, property: (u64, u64), value: Value) {
        let mut monitors = self.state.monitors.lock().unwrap();
        let monitor = monitors.get_mut(&oid).unwrap();
        monitor.properties.insert(property, value.clone());
        drop(monitors);
        self.notify(oid, property, value);
    }

    fn notify(&self, oid: u64, (level, index): (u64, u64), value: Value) {
        let notification = json!({
            "oid": oid, "eventId": { "level": 1, "index": 1 },
            "eventData": { "propertyId": { "level": level, "index": index },
                "changeType": 0, "value": value, "sequenceItemIndex": null }
        });
        self.state.control.send(Some(notification)).ok();
    }

    /// Closes the connections of the control protocol.
    pub fn drop_control(&self) {
        self.state.control.send(None).ok();
    }

    /// Changes what a sender or receiver does like another controller would.
    pub fn activate(&self, id: Uuid, change: Value) {
        let is_sender = self.state.active.lock().unwrap()[&id.to_string()]
            .get("receiver_id")
            .is_some();
        let kind = if is_sender { "senders" } else { "receivers" };
        apply(&self.state, kind, &id.to_string(), &change);
    }

    /// Loses the receiver's connection without telling anyone.
    pub fn reset_receiver(&self) {
        let mut active = self.state.active.lock().unwrap();
        let receiver = active.get_mut(&self.receiver.to_string()).unwrap();
        receiver["master_enable"] = json!(false);
        receiver["sender_id"] = json!(null);
    }

    pub fn patches(&self) -> Vec<(String, Value)> {
        self.state.patches.lock().unwrap().clone()
    }
}

async fn read(
    State(state): State<Arc<DeviceState>>,
    Path((kind, id, what)): Path<(String, String, String)>,
) -> Response {
    if let Some(response) = misbehave(&state).await {
        return response;
    }
    let Some(active) = state.active.lock().unwrap().get(&id).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match what.as_str() {
        "active" | "staged" => Json(active).into_response(),
        "constraints" => Json(state.constraints.lock().unwrap().clone()).into_response(),
        "transportfile" if kind == "senders" && active["master_enable"] == true => {
            let leg = &active["transport_params"][0];
            let sdp = format!(
                "v=0\r\nm=audio {} RTP/AVP 98\r\nc=IN IP4 {}/32\r\n",
                leg["destination_port"],
                leg["destination_ip"].as_str().unwrap()
            );
            ([("content-type", "application/sdp")], sdp).into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn control(State(state): State<Arc<DeviceState>>, upgrade: WebSocketUpgrade) -> Response {
    if let Some(response) = misbehave(&state).await {
        return response;
    }
    upgrade.on_upgrade(async move |mut socket: WebSocket| {
        let mut events = state.control.subscribe();
        let mut subscriptions = Vec::new();
        loop {
            let answer = tokio::select! {
                event = events.recv() => match event.unwrap() {
                    Some(it) if subscriptions.contains(&it["oid"]) => {
                        json!({ "messageType": 2, "notifications": [it] })
                    }
                    Some(_) => continue,
                    None => break,
                },
                message = socket.recv() => {
                    let Some(Ok(message)) = message else { break };
                    let Message::Text(text) = message else { continue };
                    let request: Value = serde_json::from_str(&text).unwrap();
                    if request["messageType"] == 3 {
                        subscriptions = request["subscriptions"].as_array().unwrap().clone();
                        json!({ "messageType": 4, "subscriptions": subscriptions })
                    } else {
                        let commands = request["commands"].as_array().unwrap().iter();
                        let responses: Vec<_> = commands
                            .map(|it| json!({ "handle": it["handle"], "result": execute(&state, it) }))
                            .collect();
                        json!({ "messageType": 1, "responses": responses })
                    }
                }
            };
            if socket.send(Message::Text(answer.to_string().into())).await.is_err() {
                break;
            }
        }
    })
}

fn execute(state: &DeviceState, command: &Value) -> Value {
    let mut monitors = state.monitors.lock().unwrap();
    let number = |value: &Value| value.as_u64().unwrap();
    let id = |value: &Value| (number(&value["level"]), number(&value["index"]));
    let (oid, method) = (number(&command["oid"]), id(&command["methodId"]));
    if (oid, method) == (1, (2, 1)) {
        let member = |oid: u64, owner: u64, class: Value| {
            json!({ "role": format!("object-{oid}"), "oid": oid, "constantOid": true,
                "classId": class, "userLabel": null, "owner": owner, "description": null })
        };
        let mut members = vec![member(2, 1, json!([1, 3, 1])), member(10, 1, json!([1, 1]))];
        members.extend(monitors.iter().map(|(oid, monitor)| {
            let class = if monitor.is_sender { 2 } else { 1 };
            member(*oid, 10, json!([1, 2, 2, class]))
        }));
        return json!({ "status": 200, "value": members });
    }
    let Some(monitor) = monitors.get_mut(&oid) else {
        return json!({ "status": 404, "errorMessage": "There is no such object" });
    };
    let counter = json!([{ "name": "eth0", "value": monitor.counter, "description": null }]);
    match (method, monitor.is_sender) {
        ((1, 1), _) => match monitor.properties.get(&id(&command["arguments"]["id"])) {
            Some(value) => json!({ "status": 200, "value": value }),
            None => json!({ "status": 502, "errorMessage": "There is no such property" }),
        },
        ((4, 1), _) => json!({ "status": 200, "value": counter }),
        ((4, 2), false) => json!({ "status": 200, "value": [] }),
        ((4, 3), false) | ((4, 2), true) => {
            monitor.counter = 0;
            json!({ "status": 200 })
        }
        _ => json!({ "status": 501, "errorMessage": "There is no such method" }),
    }
}

async fn read_mapping(State(state): State<Arc<DeviceState>>, Path(path): Path<String>) -> Response {
    if let Some(response) = misbehave(&state).await {
        return response;
    }
    match path.as_str() {
        "io" => Json(state.io.lock().unwrap().clone()).into_response(),
        "map/active" => {
            let activation =
                json!({ "mode": null, "requested_time": null, "activation_time": null });
            let map = state.map.lock().unwrap().clone();
            Json(json!({ "activation": activation, "map": map })).into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn change_mapping(
    State(state): State<Arc<DeviceState>>,
    Path(path): Path<String>,
    Json(request): Json<Value>,
) -> Response {
    assert_eq!(path, "map/activations");
    let change = ("mapping".to_owned(), request.clone());
    state.patches.lock().unwrap().push(change);
    if let Some(response) = misbehave(&state).await {
        return response;
    }
    apply_mapping(&state, &request["action"]);
    Json(json!({ "1": request })).into_response()
}

fn apply_mapping(state: &DeviceState, action: &Value) {
    {
        let mut map = state.map.lock().unwrap();
        for (output, channels) in action.as_object().unwrap() {
            for (channel, entry) in channels.as_object().unwrap() {
                map[output][channel] = entry.clone();
            }
        }
    }
    if !state.behaviour.lock().unwrap().silent {
        let mut device = state.registry.get("devices", state.device);
        device["version"] = json!(version());
        state.registry.put("devices", device);
    }
}

async fn misbehave(state: &DeviceState) -> Option<Response> {
    let (delay, error) = {
        let behaviour = state.behaviour.lock().unwrap();
        (behaviour.delay, behaviour.error.clone())
    };
    tokio::time::sleep(delay).await;
    let error = json!({ "code": 500, "error": error?, "debug": null });
    Some((StatusCode::INTERNAL_SERVER_ERROR, Json(error)).into_response())
}

async fn stage(
    State(state): State<Arc<DeviceState>>,
    Path((kind, id, _)): Path<(String, String, String)>,
    Json(change): Json<Value>,
) -> Response {
    state
        .patches
        .lock()
        .unwrap()
        .push((kind.clone(), change.clone()));
    if let Some(response) = misbehave(&state).await {
        return response;
    }
    let activation = &change["activation"];
    if activation["mode"].is_null() {
        // it is not known here whether there was one
        state.scheduled.lock().unwrap().remove(&id);
        return Json(change).into_response();
    }
    if state.scheduled.lock().unwrap().contains_key(&id) {
        let error = json!({ "code": 423, "error": "An activation is pending", "debug": null });
        return (StatusCode::LOCKED, Json(error)).into_response();
    }
    if activation["mode"] == "activate_immediate" {
        return Json(apply(&state, &kind, &id, &change)).into_response();
    }
    assert_eq!(activation["mode"], "activate_scheduled_absolute");
    let time = activation["requested_time"].as_str().unwrap();
    let (seconds, nanos) = time.split_once(':').unwrap();
    let time = Duration::new(seconds.parse().unwrap(), nanos.parse().unwrap());
    let remaining = time.checked_sub(tai_now()).expect("is in the future");
    let accepted = change.clone();
    state.scheduled.lock().unwrap().insert(id.clone(), accepted);
    let (hangs, is_forgetful) = {
        let behaviour = state.behaviour.lock().unwrap();
        (behaviour.hangs, behaviour.is_forgetful)
    };
    if !is_forgetful {
        let change = change.clone();
        tokio::spawn(async move {
            tokio::time::sleep(remaining).await;
            let is_valid = state.scheduled.lock().unwrap().get(&id) == Some(&change);
            if is_valid {
                state.scheduled.lock().unwrap().remove(&id);
                apply(&state, &kind, &id, &change);
            }
        });
    }
    if hangs {
        tokio::time::sleep(Duration::from_secs(4)).await;
    }
    (StatusCode::ACCEPTED, Json(change)).into_response()
}

pub fn tai_now() -> Duration {
    let now = std::time::SystemTime::now();
    now.duration_since(std::time::UNIX_EPOCH).unwrap() + Duration::from_secs(37)
}

async fn base(State(state): State<Arc<DeviceState>>) -> Response {
    let slow = Duration::from_secs(state.behaviour.lock().unwrap().is_slow_by);
    let date = httpdate::fmt_http_date(std::time::SystemTime::now() - slow);
    ([("date", date)], Json(json!(["bulk/", "single/"]))).into_response()
}

fn apply(state: &DeviceState, kind: &str, id: &str, change: &Value) -> Value {
    let active = {
        let mut active = state.active.lock().unwrap();
        let active = active.get_mut(id).unwrap();
        for key in [
            "master_enable",
            "sender_id",
            "receiver_id",
            "transport_file",
        ] {
            if let Some(value) = change.get(key) {
                active[key] = value.clone();
            }
        }
        if let Some(sdp) = change["transport_file"]["data"].as_str() {
            let word = |line: &str, i: usize| {
                let line = sdp.lines().find(|l| l.starts_with(line)).unwrap();
                line.split([' ', '/']).nth(i).unwrap().to_owned()
            };
            let leg = &mut active["transport_params"][0];
            leg["multicast_ip"] = json!(word("c=", 2));
            leg["destination_port"] = json!(word("m=", 1).parse::<u16>().unwrap());
        }
        for (i, leg) in change["transport_params"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            for (key, value) in leg.as_object().unwrap() {
                active["transport_params"][i][key] = value.clone();
            }
        }
        active.clone()
    };
    if !state.behaviour.lock().unwrap().silent {
        let mut resource = state.registry.get(kind, id.parse().unwrap());
        resource["version"] = json!(version());
        resource["subscription"]["active"] = active["master_enable"].clone();
        if kind == "receivers" {
            resource["subscription"]["sender_id"] = active["sender_id"].clone();
        }
        state.registry.put(kind, resource);
    }
    active
}

/// nmouse, seen through its REST API and worterbuch's WebSocket like the web UI does.
pub struct Nmouse {
    pub address: SocketAddr,
    pub http: reqwest::Client,
    state: Arc<Mutex<BTreeMap<String, Value>>>,
    data_dir: Arc<DataDir>,
    stop: tokio::sync::oneshot::Sender<()>,
    task: JoinHandle<()>,
}

/// Where nmouse keeps its data, removed when no longer used.
pub struct DataDir(PathBuf);

impl DataDir {
    fn new() -> Arc<Self> {
        let parent = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp");
        Arc::new(Self(parent.join(format!("nmouse-{}", Uuid::new_v4()))))
    }
}

impl Drop for DataDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

impl Nmouse {
    pub async fn start(registry: &FakeRegistry) -> Self {
        Self::start_in(registry, DataDir::new()).await
    }

    /// With worterbuch being read-only for others, as in release builds.
    pub async fn start_protected(registry: &FakeRegistry) -> Self {
        Self::start_with(registry, DataDir::new(), true).await
    }

    pub async fn start_in(registry: &FakeRegistry, data_dir: Arc<DataDir>) -> Self {
        Self::start_with(registry, data_dir, !cfg!(debug_assertions)).await
    }

    async fn start_with(
        registry: &FakeRegistry,
        data_dir: Arc<DataDir>,
        access_control: bool,
    ) -> Self {
        let config = Config {
            bind_address: "127.0.0.1".parse().unwrap(),
            port: 0,
            data_dir: data_dir.0.clone(),
            registry_url: Some(registry.url()),
            dns_sd_domain: None,
            access_control,
        };
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let (started_tx, started) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            tosub::build_root("nmouse-test")
                .catch_no_signals()
                .with_timeout(Duration::from_secs(5))
                .start(async move |subsys: tosub::Subsystem| {
                    let address = nmouse::start(&subsys, config).await?;
                    started_tx.send(address).unwrap();
                    stopped.await.ok();
                    subsys.request_global_shutdown();
                    Ok::<(), miette::Report>(())
                })
                .await
                .ok();
        });
        let address = started.await.expect("nmouse started");
        let nmouse = Self {
            address,
            http: reqwest::Client::new(),
            state: Arc::default(),
            data_dir,
            stop,
            task,
        };
        let mut socket = nmouse.socket(nmouse.token().await.as_deref()).await;
        let subscribe = json!({ "pSubscribe": {
            "transactionId": 1, "requestPattern": "nmouse/#", "unique": false
        } });
        socket.send(tungstenite_text(&subscribe)).await.unwrap();
        let state = nmouse.state.clone();
        tokio::spawn(async move {
            while let Some(Ok(message)) = socket.next().await {
                let Ok(message) = serde_json::from_str::<Value>(message.to_text().unwrap_or(""))
                else {
                    continue;
                };
                let mut state = state.lock().unwrap();
                let list = |key: &str| {
                    message["pState"][key]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                };
                for kvp in list("keyValuePairs") {
                    state.insert(
                        kvp["key"].as_str().unwrap().to_owned(),
                        kvp["value"].clone(),
                    );
                }
                for kvp in list("deleted") {
                    state.remove(kvp["key"].as_str().unwrap());
                }
            }
        });
        nmouse
    }

    /// Stops nmouse. The data can be used by another one.
    pub async fn stop(self) -> Arc<DataDir> {
        self.stop.send(()).ok();
        self.task.await.unwrap();
        self.data_dir
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}/api/v1/{path}", self.address)
    }

    pub async fn token(&self) -> Option<String> {
        let session: Value = self
            .http
            .get(self.url("session"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        session["token"].as_str().map(str::to_owned)
    }

    /// Connects to worterbuch.
    pub async fn socket(&self, token: Option<&str>) -> Socket {
        let url = format!("ws://{}/ws", self.address);
        let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        // welcome
        socket.next().await.unwrap().unwrap();
        if let Some(token) = token {
            let request = json!({ "authorizationRequest": { "authToken": token } });
            socket.send(tungstenite_text(&request)).await.unwrap();
            let response = socket.next().await.unwrap().unwrap();
            assert!(
                response.to_text().unwrap().contains("authorized"),
                "{response}"
            );
        }
        socket
    }

    pub fn get(&self, key: &str) -> Option<Value> {
        self.state
            .lock()
            .unwrap()
            .get(&format!("nmouse/{key}"))
            .cloned()
    }

    pub fn preset(&self, name: &str) -> Option<Uuid> {
        let state = self.state.lock().unwrap();
        let mut presets = state.iter().filter_map(|(key, value)| {
            let id = key.strip_prefix("nmouse/state/presets/")?;
            (value["name"] == name.trim()).then(|| id.parse().unwrap())
        });
        presets.next()
    }

    /// The connections that are to be switched together.
    pub fn switches(&self) -> Vec<(Uuid, Value)> {
        let state = self.state.lock().unwrap();
        let switches = state.iter().filter_map(|(key, value)| {
            let id = key.strip_prefix("nmouse/state/switches/")?;
            Some((id.parse().unwrap(), value.clone()))
        });
        switches.collect()
    }

    /// Waits until a value meets a condition.
    pub async fn wait_for(
        &self,
        key: &str,
        condition: impl Fn(Option<&Value>) -> bool,
    ) -> Option<Value> {
        self.wait_at_most(Duration::from_secs(8), key, condition)
            .await
    }

    pub async fn wait_at_most(
        &self,
        limit: Duration,
        key: &str,
        condition: impl Fn(Option<&Value>) -> bool,
    ) -> Option<Value> {
        let deadline = Instant::now() + limit;
        loop {
            let value = self.get(key);
            if condition(value.as_ref()) {
                return value;
            }
            assert!(Instant::now() < deadline, "{key} is {value:?}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Waits until the route of a receiver has a state.
    pub async fn wait_for_route(&self, receiver: Uuid, state: &str) -> Value {
        self.wait_for(&format!("state/routes/{receiver}"), |r| {
            r.is_some_and(|r| r["state"] == state)
        })
        .await
        .unwrap()
    }

    pub async fn wait_for_device(&self, device: &FakeDevice) {
        for key in [
            format!("state/devices/{}", device.device),
            format!("state/receivers/{}", device.receiver),
        ] {
            self.wait_for(&key, |v| v.is_some()).await;
        }
        // including the state of the Connection API and the flow
        self.wait_for(&format!("state/senders/{}", device.sender), |s| {
            s.is_some_and(|s| s["format"] == "audio" && s["legs"][0].is_object())
        })
        .await;
    }

    pub async fn connect(
        &self,
        sender: Uuid,
        receiver: Uuid,
        enable: Option<bool>,
    ) -> (StatusCode, Value) {
        let mut body = json!({ "senderId": sender, "receiverId": receiver });
        if let Some(enable) = enable {
            body["enableSender"] = json!(enable);
        }
        self.send(self.http.post(self.url("connections")).json(&body))
            .await
    }

    /// Changes several connections at once, now or at a time in milliseconds.
    pub async fn switch(
        &self,
        changes: &[(Uuid, Option<Uuid>)],
        at: Option<u64>,
    ) -> (StatusCode, Value) {
        let changes: Vec<Value> = changes
            .iter()
            .map(|(receiver, sender)| json!({ "receiverId": receiver, "senderId": sender }))
            .collect();
        let mut body = json!({ "changes": changes });
        if let Some(at) = at {
            body["at"] = json!(at);
        }
        self.send(self.http.post(self.url("switches")).json(&body))
            .await
    }

    /// Changes the channel mapping of a device.
    pub async fn map(&self, device: Uuid, changes: Value) -> (StatusCode, Value) {
        let url = self.url(&format!("devices/{device}/mapping"));
        let request = self.http.post(url).json(&json!({ "changes": changes }));
        self.send(request).await
    }

    pub async fn send(&self, request: reqwest::RequestBuilder) -> (StatusCode, Value) {
        let response = request.send().await.unwrap();
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    pub async fn save_settings(&self, settings: Value) {
        let (status, body) = self
            .send(self.http.put(self.url("settings")).json(&settings))
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }
}

pub fn tungstenite_text(value: &Value) -> tokio_tungstenite::tungstenite::Message {
    tokio_tungstenite::tungstenite::Message::Text(value.to_string().into())
}
