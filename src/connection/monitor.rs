//! The health of senders and receivers (BCP-008-01 and BCP-008-02), which devices report by means of
//! the control protocol (IS-12).

use super::{
    client::{Api, DeviceError, describe},
    route::RouteError,
};
use crate::model::{Kind, Model, SharedModel};
use futures_util::{SinkExt, StreamExt};
use nmos_rs::{
    bcp_008_01::v1_0::{self as receivers, NcCounter, classes::nc_receiver_monitor},
    bcp_008_02::v1_0::{self as senders, classes::nc_sender_monitor},
    is_12::v1_0::{Command, CommandResponse, Message, Notification},
    ms_05_02::v1_0::{
        Method, MethodError, NcBlockMemberDescriptor, NcOid, NcPropertyChangeType, NcPropertyId,
        NcTouchpoint,
        classes::{nc_block, nc_object},
    },
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    net::TcpStream,
    select,
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::{Instant, interval, sleep, timeout},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message as Frame,
};
use tosub::Subsystem;
use tracing::{debug, info, warn};
use uuid::Uuid;

const RETRY_MIN: Duration = Duration::from_secs(2);
const RETRY_MAX: Duration = Duration::from_secs(60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// How often counters are read, which devices don't report changes of.
const COUNTER_INTERVAL: Duration = Duration::from_secs(10);
/// A device that doesn't send anything for this long, not even an answer to a ping, is gone.
const SILENCE_LIMIT: Duration = Duration::from_secs(25);
/// No more commands are sent while this many are unanswered.
const MAX_UNANSWERED: usize = 40;

/// The properties of status monitors are numbered the same for senders and receivers: a status is
/// followed by its message and the number of transitions to a less healthy one.
const STATUS_PROPERTIES: [(u16, u16); 16] = [
    (3, 1),
    (3, 2),
    (4, 1),
    (4, 2),
    (4, 3),
    (4, 4),
    (4, 5),
    (4, 6),
    (4, 7),
    (4, 8),
    (4, 9),
    (4, 10),
    (4, 11),
    (4, 12),
    (4, 13),
    (1, 7),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CounterKind {
    Lost,
    Late,
    TransmissionError,
}

/// What the monitor of a sender or receiver reports.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub device: Uuid,
    pub kind: Kind,
    pub properties: BTreeMap<NcPropertyId, Value>,
    pub counters: BTreeMap<CounterKind, Vec<NcCounter>>,
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// A request to reset the messages and counters of the monitor of a sender or receiver.
struct Reset {
    resource: Uuid,
    result: oneshot::Sender<Result<(), RouteError>>,
}

/// The connections to all devices that offer the control protocol.
#[derive(Clone)]
pub struct Monitors {
    model: SharedModel,
    sessions: Arc<Mutex<HashMap<Uuid, mpsc::UnboundedSender<Reset>>>>,
}

struct Running {
    urls: Vec<String>,
    task: JoinHandle<()>,
}

impl Monitors {
    pub fn new(model: SharedModel) -> Self {
        Self {
            model,
            sessions: Arc::default(),
        }
    }

    /// Resets the messages and counters of a sender or receiver.
    pub async fn reset(&self, resource: Uuid) -> Result<(), RouteError> {
        let missing = RouteError::NotFound("status monitor");
        let status = self.model.read().statuses.get(&resource).map(|s| s.device);
        let device = status.ok_or(missing.clone())?;
        let session = {
            let sessions = self.sessions.lock().expect("lock is never poisoned");
            sessions.get(&device).cloned().ok_or(missing.clone())?
        };
        let (result, answer) = oneshot::channel();
        session.send(Reset { resource, result }).ok();
        match timeout(REQUEST_TIMEOUT, answer).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(DeviceError::Unreachable("the connection was lost".into()).into()),
            Err(_) => Err(DeviceError::Unreachable("it doesn't respond".into()).into()),
        }
    }

    /// Stays connected to all devices that offer the control protocol.
    pub async fn run(self, subsys: Subsystem) {
        let mut changes = self.model.subscribe();
        let mut running: HashMap<Uuid, Running> = HashMap::new();
        loop {
            changes.borrow_and_update();
            let wanted: HashMap<Uuid, Vec<String>> = {
                let model = self.model.read();
                let devices = model.devices.iter();
                devices
                    .map(|(id, e)| (*id, Api::Control.urls(&e.data)))
                    .filter(|(_, urls)| !urls.is_empty())
                    .collect()
            };
            let outdated: Vec<Uuid> = running
                .iter()
                .filter(|(id, it)| wanted.get(id) != Some(&it.urls))
                .map(|(id, _)| *id)
                .collect();
            for id in outdated {
                if let Some(it) = running.remove(&id) {
                    it.task.abort();
                    it.task.await.ok();
                }
                self.sessions
                    .lock()
                    .expect("lock is never poisoned")
                    .remove(&id);
                forget(&self.model, id, None);
            }
            for (id, urls) in wanted {
                if running.contains_key(&id) {
                    continue;
                }
                let (tx, rx) = mpsc::unbounded_channel();
                self.sessions
                    .lock()
                    .expect("lock is never poisoned")
                    .insert(id, tx);
                let task = tokio::spawn(monitor(self.model.clone(), id, urls.clone(), rx));
                running.insert(id, Running { urls, task });
            }
            select! {
                changed = changes.changed() => if changed.is_err() { break },
                _ = subsys.shutdown_requested() => break,
            }
        }
        for it in running.into_values() {
            it.task.abort();
        }
    }
}

/// Forgets what is known about the senders and receivers of a device, since it may have changed.
fn forget(model: &SharedModel, device: Uuid, error: Option<DeviceError>) {
    let is_known = {
        let model = model.read();
        model.monitoring_errors.get(&device) == error.as_ref()
            && !model.statuses.values().any(|s| s.device == device)
    };
    if !is_known {
        model.update(|m: &mut Model| {
            m.statuses.retain(|_, status| status.device != device);
            match error {
                Some(error) => m.monitoring_errors.insert(device, error),
                None => m.monitoring_errors.remove(&device),
            };
        });
    }
}

/// Stays connected to a device.
async fn monitor(
    model: SharedModel,
    device: Uuid,
    urls: Vec<String>,
    mut resets: mpsc::UnboundedReceiver<Reset>,
) {
    let mut delay = RETRY_MIN;
    loop {
        let mut error = DeviceError::NoControl(Api::Control);
        for url in &urls {
            let socket = match timeout(REQUEST_TIMEOUT, connect_async(url.as_str())).await {
                Ok(Ok((socket, _))) => socket,
                Ok(Err(e)) => {
                    error = DeviceError::Unreachable(describe(&e));
                    continue;
                }
                Err(_) => {
                    error = DeviceError::Unreachable("it doesn't respond".to_owned());
                    continue;
                }
            };
            debug!("Connected to {url}.");
            // nobody waits for the results of these any more
            while resets.try_recv().is_ok() {}
            let mut session = Session::new(&model, device, socket);
            error = match session.run(&mut resets).await {
                Err(e) => e,
                Ok(()) => return,
            };
            if session.is_loaded {
                delay = RETRY_MIN;
            }
            break;
        }
        debug!("No connection to the control protocol of device {device}: {error}");
        forget(&model, device, Some(error));
        sleep(delay).await;
        delay = (delay * 2).min(RETRY_MAX);
    }
}

/// What a command was sent for.
enum Purpose {
    Members,
    Property(NcOid, NcPropertyId),
    Counters(NcOid, CounterKind),
    Reset(NcOid, oneshot::Sender<Result<(), RouteError>>),
}

enum Request {
    Subscribe(Vec<NcOid>),
    /// Sent in a single message.
    Commands(Vec<(Command, Purpose)>),
}

struct Monitor {
    kind: Kind,
    /// The number of properties that are still to be read for the first time.
    loading: usize,
    resource: Option<Uuid>,
    properties: BTreeMap<NcPropertyId, Value>,
    counters: BTreeMap<CounterKind, Vec<NcCounter>>,
}

struct Session<'a> {
    model: &'a SharedModel,
    device: Uuid,
    socket: Socket,
    /// What is to be sent, in this order.
    requests: VecDeque<Request>,
    unanswered: HashMap<u16, (Instant, Purpose)>,
    next_handle: u16,
    monitors: HashMap<NcOid, Monitor>,
    is_loaded: bool,
    last_error: Option<DeviceError>,
}

/// The handle is set when sending it.
fn command<M: Method>(oid: NcOid, method: &M) -> Command {
    Command::new(0, oid, method).expect("arguments are valid JSON")
}

impl<'a> Session<'a> {
    fn new(model: &'a SharedModel, device: Uuid, socket: Socket) -> Self {
        Self {
            model,
            device,
            socket,
            requests: VecDeque::new(),
            unanswered: HashMap::new(),
            next_handle: 1,
            monitors: HashMap::new(),
            is_loaded: false,
            last_error: None,
        }
    }

    /// Returns when the connection is not usable any more, or if nmouse is shutting down.
    async fn run(
        &mut self,
        resets: &mut mpsc::UnboundedReceiver<Reset>,
    ) -> Result<(), DeviceError> {
        self.request_members();
        let mut last_received = Instant::now();
        let mut ticks = interval(COUNTER_INTERVAL);
        ticks.tick().await;
        loop {
            self.send_requests().await?;
            select! {
                frame = self.socket.next() => {
                    last_received = Instant::now();
                    match frame {
                        Some(Ok(Frame::Text(text))) => self.receive(&text)?,
                        Some(Ok(Frame::Close(_))) | None => {
                            return Err(DeviceError::Unreachable("it closed the connection".into()));
                        }
                        Some(Ok(_)) => {}
                        Some(Err(e)) => return Err(DeviceError::Unreachable(describe(&e))),
                    }
                }
                reset = resets.recv() => match reset {
                    Some(reset) => self.request_reset(reset),
                    None => return Ok(()),
                },
                _ = ticks.tick() => {
                    let now = Instant::now();
                    let is_overdue = |sent: Instant| now - sent > COUNTER_INTERVAL;
                    let silence = || DeviceError::Unreachable("it doesn't respond".into());
                    if now - last_received > SILENCE_LIMIT {
                        return Err(silence());
                    }
                    if self.unanswered.values().any(|(sent, _)| is_overdue(*sent)) {
                        return Err(self.last_error.take().unwrap_or_else(silence));
                    }
                    self.send(Frame::Ping(Vec::new().into())).await?;
                    // otherwise the device can't keep up
                    if self.requests.is_empty() {
                        let all: Vec<NcOid> = self.monitors.keys().copied().collect();
                        for oid in all {
                            self.request_counters(oid);
                        }
                    }
                }
            }
        }
    }

    async fn send(&mut self, frame: Frame) -> Result<(), DeviceError> {
        match timeout(REQUEST_TIMEOUT, self.socket.send(frame)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(DeviceError::Unreachable(describe(&e))),
            Err(_) => Err(DeviceError::Unreachable("it doesn't respond".to_owned())),
        }
    }

    async fn send_requests(&mut self) -> Result<(), DeviceError> {
        while self.unanswered.len() < MAX_UNANSWERED
            && let Some(request) = self.requests.pop_front()
        {
            let message = match request {
                Request::Subscribe(oids) => Message::subscription(oids),
                Request::Commands(commands) => {
                    let mut numbered = Vec::with_capacity(commands.len());
                    for (mut command, purpose) in commands {
                        command.handle = self.next_handle;
                        self.next_handle = self.next_handle.checked_add(1).unwrap_or(1);
                        self.unanswered
                            .insert(command.handle, (Instant::now(), purpose));
                        numbered.push(command);
                    }
                    Message::command(numbered)
                }
            };
            let text =
                serde_json::to_string(&message).map_err(|e| DeviceError::Invalid(e.to_string()))?;
            self.send(Frame::Text(text.into())).await?;
        }
        Ok(())
    }

    fn request(&mut self, commands: Vec<(Command, Purpose)>) {
        self.requests.push_back(Request::Commands(commands));
    }

    fn request_members(&mut self) {
        let method = nc_block::GetMemberDescriptors { recurse: true };
        self.request(vec![(
            command(nc_block::ROOT_OID, &method),
            Purpose::Members,
        )]);
    }

    fn request_counters(&mut self, oid: NcOid) {
        let Some(monitor) = self.monitors.get(&oid) else {
            return;
        };
        let commands = if monitor.kind == Kind::Sender {
            vec![(
                command(oid, &nc_sender_monitor::GetTransmissionErrorCounters {}),
                Purpose::Counters(oid, CounterKind::TransmissionError),
            )]
        } else {
            vec![
                (
                    command(oid, &nc_receiver_monitor::GetLostPacketCounters {}),
                    Purpose::Counters(oid, CounterKind::Lost),
                ),
                (
                    command(oid, &nc_receiver_monitor::GetLatePacketCounters {}),
                    Purpose::Counters(oid, CounterKind::Late),
                ),
            ]
        };
        self.request(commands);
    }

    fn request_reset(&mut self, Reset { resource, result }: Reset) {
        let monitor = self
            .monitors
            .iter()
            .find(|(_, m)| m.resource == Some(resource));
        let Some((&oid, monitor)) = monitor else {
            result
                .send(Err(RouteError::NotFound("status monitor")))
                .ok();
            return;
        };
        info!("Resetting the messages and counters of {resource} …");
        let command = if monitor.kind == Kind::Sender {
            command(oid, &nc_sender_monitor::ResetCountersAndMessages {})
        } else {
            command(oid, &nc_receiver_monitor::ResetCountersAndMessages {})
        };
        self.request(vec![(command, Purpose::Reset(oid, result))]);
    }

    fn receive(&mut self, text: &str) -> Result<(), DeviceError> {
        let message = match serde_json::from_str::<Message>(text) {
            Ok(message) => message,
            Err(e) => {
                // a missing response is noticed anyway
                warn!("Ignoring an invalid message of device {}: {e}", self.device);
                return Ok(());
            }
        };
        match message {
            Message::CommandResponse { responses, .. } => {
                for response in responses {
                    self.handle_response(response)?;
                }
            }
            Message::Notification { notifications, .. } => self.handle_changes(notifications),
            Message::Error {
                status,
                error_message,
                ..
            } => {
                // it isn't known what caused it, unless something remains unanswered
                warn!("Device {} reports: {status}: {error_message}", self.device);
                self.last_error = Some(DeviceError::Rejected {
                    status: status.into(),
                    message: error_message,
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_response(&mut self, response: CommandResponse) -> Result<(), DeviceError> {
        let Some((_, purpose)) = self.unanswered.remove(&response.handle) else {
            return Ok(());
        };
        match purpose {
            Purpose::Members => {
                let members = response
                    .result_of::<nc_block::GetMemberDescriptors>()
                    .map_err(rejection)?;
                self.set_members(members);
            }
            Purpose::Property(oid, property) => {
                let value = response.result_of::<nc_object::Get>().unwrap_or_else(|e| {
                    debug!("No property {property} of object {oid}: {e}");
                    Value::Null
                });
                if let Some(monitor) = self.monitors.get_mut(&oid) {
                    monitor.loading = monitor.loading.saturating_sub(1);
                    monitor.set(property, value);
                    self.publish(oid);
                }
            }
            Purpose::Counters(oid, kind) => {
                // all of them have the same kind of result
                let counters = response
                    .result_of::<nc_receiver_monitor::GetLostPacketCounters>()
                    .unwrap_or_else(|e| {
                        debug!("No {kind:?} counters of object {oid}: {e}");
                        Vec::new()
                    });
                if let Some(monitor) = self.monitors.get_mut(&oid) {
                    monitor.counters.insert(kind, counters);
                    self.publish(oid);
                }
            }
            Purpose::Reset(oid, result) => {
                let outcome = response
                    .result_of::<nc_receiver_monitor::ResetCountersAndMessages>()
                    .map_err(|e| rejection(e).into());
                result.send(outcome).ok();
                self.request_counters(oid);
            }
        }
        Ok(())
    }

    fn set_members(&mut self, members: Vec<NcBlockMemberDescriptor>) {
        // answers regarding the previous members would be mistaken for those to the new requests
        let is_reset = |purpose: &Purpose| matches!(purpose, Purpose::Reset(..));
        self.unanswered.retain(|_, (_, purpose)| is_reset(purpose));
        self.requests.retain(|request| match request {
            Request::Subscribe(_) => false,
            Request::Commands(commands) => commands.iter().any(|(_, it)| is_reset(it)),
        });
        self.monitors.clear();
        let mut oids = vec![nc_block::ROOT_OID];
        for member in members {
            let class = &member.class_id;
            let kind = if class.is_or_derives_from(&nc_receiver_monitor::CLASS_ID) {
                Some(Kind::Receiver)
            } else if class.is_or_derives_from(&nc_sender_monitor::CLASS_ID) {
                Some(Kind::Sender)
            } else if class.is_or_derives_from(&nc_block::CLASS_ID) {
                None
            } else {
                continue;
            };
            oids.push(member.oid);
            if let Some(kind) = kind {
                let monitor = Monitor {
                    kind,
                    loading: STATUS_PROPERTIES.len(),
                    resource: None,
                    properties: BTreeMap::new(),
                    counters: BTreeMap::new(),
                };
                self.monitors.insert(member.oid, monitor);
            }
        }
        // first, so that no change is missed
        self.requests.push_back(Request::Subscribe(oids));
        let monitors: Vec<NcOid> = self.monitors.keys().copied().collect();
        for oid in monitors {
            let commands = STATUS_PROPERTIES.map(|(level, index)| {
                let id = NcPropertyId::new(level, index);
                let get = nc_object::Get { id };
                (command(oid, &get), Purpose::Property(oid, id))
            });
            self.request(commands.into());
            self.request_counters(oid);
        }
        self.publish_loaded();
    }

    fn handle_changes(&mut self, notifications: Vec<Notification>) {
        let mut changed = HashSet::new();
        for notification in notifications {
            let (oid, data) = (notification.oid, notification.event_data);
            if notification.event_id != nc_object::events::PROPERTY_CHANGED {
                continue;
            }
            if let Some(monitor) = self.monitors.get_mut(&oid) {
                if data.change_type == NcPropertyChangeType::ValueChanged {
                    monitor.set(data.property_id, data.value);
                    changed.insert(oid);
                }
            } else if data.property_id == nc_block::properties::MEMBERS {
                self.request_members();
            }
        }
        for oid in changed {
            self.publish(oid);
            self.request_counters(oid);
        }
    }

    fn publish(&mut self, oid: NcOid) {
        let Some(monitor) = self.monitors.get(&oid).filter(|m| m.loading == 0) else {
            return;
        };
        if let Some(resource) = monitor.resource {
            let status = Status {
                device: self.device,
                kind: monitor.kind,
                properties: monitor.properties.clone(),
                counters: monitor.counters.clone(),
            };
            let is_known = self.model.read().statuses.get(&resource) == Some(&status);
            if !is_known {
                self.model.update(|m| m.statuses.insert(resource, status));
            }
        }
        self.publish_loaded();
    }

    /// Once everything has been read, removes what isn't there any more, and an old error.
    fn publish_loaded(&mut self) {
        if self.monitors.values().any(|m| m.loading > 0) {
            return;
        }
        self.is_loaded = true;
        let current: HashSet<Uuid> = self.monitors.values().filter_map(|m| m.resource).collect();
        let device = self.device;
        let is_gone = |id: &Uuid, status: &Status| status.device == device && !current.contains(id);
        let has_changed = {
            let model = self.model.read();
            model.monitoring_errors.contains_key(&device)
                || model.statuses.iter().any(|(id, s)| is_gone(id, s))
        };
        if has_changed {
            self.model.update(|m| {
                m.monitoring_errors.remove(&device);
                m.statuses.retain(|id, status| !is_gone(id, status));
            });
        }
    }
}

impl Monitor {
    fn set(&mut self, property: NcPropertyId, value: Value) {
        if property == nc_object::properties::TOUCHPOINTS {
            let touchpoints: Vec<NcTouchpoint> = serde_json::from_value(value).unwrap_or_default();
            self.resource = if self.kind == Kind::Sender {
                senders::sender_id(&touchpoints)
            } else {
                receivers::receiver_id(&touchpoints)
            };
        } else {
            self.properties.insert(property, value);
        }
    }
}

fn rejection(e: MethodError) -> DeviceError {
    match e {
        MethodError::Failed { status, message } => DeviceError::Rejected {
            status: status.into(),
            message,
        },
        e => DeviceError::Invalid(e.to_string()),
    }
}
