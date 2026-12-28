//! Parsing of resources that may have been registered with any version of IS-04.
//!
//! With `query.downgrade`, a Query API also returns resources of older versions, in both REST lists
//! and WebSocket grains. They lack attributes newer versions require, so every resource is parsed on
//! its own, as the newest version it fits.

use super::resources::{Device, Flow, Node, Receiver, Sender, Source};
use nmos_rs::{
    common::ApiVersion,
    is_04::{
        v1_0, v1_1, v1_2,
        v1_3::{
            self,
            query_api::{ResourcePath, Topic},
        },
    },
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::fmt;
use uuid::Uuid;

/// The versions of IS-04 there are types for, newest first.
pub const VERSIONS: [ApiVersion; 4] = [
    v1_3::API_VERSION,
    v1_2::API_VERSION,
    v1_1::API_VERSION,
    v1_0::API_VERSION,
];

/// The types of resources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Node,
    Device,
    Source,
    Flow,
    Sender,
    Receiver,
}

impl Kind {
    pub const ALL: [Kind; 6] = [
        Kind::Node,
        Kind::Device,
        Kind::Source,
        Kind::Flow,
        Kind::Sender,
        Kind::Receiver,
    ];

    /// The name of the type in URLs.
    pub fn path(self) -> &'static str {
        match self {
            Kind::Node => "nodes",
            Kind::Device => "devices",
            Kind::Source => "sources",
            Kind::Flow => "flows",
            Kind::Sender => "senders",
            Kind::Receiver => "receivers",
        }
    }

    pub fn from_path(path: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.path() == path)
    }

    pub fn resource_path(self) -> ResourcePath {
        match self {
            Kind::Node => ResourcePath::Nodes,
            Kind::Device => ResourcePath::Devices,
            Kind::Source => ResourcePath::Sources,
            Kind::Flow => ResourcePath::Flows,
            Kind::Sender => ResourcePath::Senders,
            Kind::Receiver => ResourcePath::Receivers,
        }
    }
}

impl From<Topic> for Kind {
    fn from(topic: Topic) -> Self {
        match topic {
            Topic::Nodes => Kind::Node,
            Topic::Devices => Kind::Device,
            Topic::Sources => Kind::Source,
            Topic::Flows => Kind::Flow,
            Topic::Senders => Kind::Sender,
            Topic::Receivers => Kind::Receiver,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Resource {
    Node(Node),
    Device(Device),
    Source(Source),
    Flow(Flow),
    Sender(Sender),
    Receiver(Receiver),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedResource {
    pub resource: Resource,
    /// The version of IS-04 the resource conforms to.
    pub version: ApiVersion,
    pub fault: Option<Fault>,
}

/// A resource only conforms to an older version than its attributes suggest. It is most likely a
/// faulty resource of a newer version, whose newer attributes can't be relied on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    /// The attributes that are not defined by the version the resource conforms to.
    pub attributes: Vec<String>,
    /// Why it doesn't conform to the newest version.
    pub reason: String,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} (ignoring {})",
            self.reason,
            self.attributes.join(", ")
        )
    }
}

/// The attributes `version` added to a type of resource, see "Version Translations" in the upgrade
/// path document of IS-04. A dot leads into an object or the objects of an array.
fn added_in(kind: Kind, version: ApiVersion) -> &'static [&'static str] {
    if version == v1_3::API_VERSION {
        match kind {
            Kind::Node => &[
                "interfaces.attached_network_device",
                "api.endpoints.authorization",
                "services.authorization",
            ],
            Kind::Device => &["controls.authorization"],
            Kind::Source | Kind::Flow => &["event_type"],
            Kind::Sender | Kind::Receiver => &[],
        }
    } else if version == v1_2::API_VERSION {
        match kind {
            Kind::Node => &["interfaces"],
            Kind::Sender => &["caps", "interface_bindings", "subscription"],
            Kind::Receiver => &["interface_bindings", "subscription.active"],
            Kind::Device | Kind::Source | Kind::Flow => &[],
        }
    } else if version == v1_1::API_VERSION {
        match kind {
            Kind::Node => &["api", "clocks", "description", "tags"],
            Kind::Device => &["controls", "description", "tags"],
            Kind::Source => &["channels", "clock_name", "grain_rate"],
            Kind::Flow => &[
                "bit_depth",
                "colorspace",
                "components",
                "device_id",
                "DID_SDID",
                "frame_height",
                "frame_width",
                "grain_rate",
                "interlace_mode",
                "media_type",
                "sample_rate",
                "transfer_characteristic",
            ],
            Kind::Sender | Kind::Receiver => &[],
        }
    } else {
        &[]
    }
}

/// Removes the attribute at `path`. Returns whether there was one.
fn remove(value: &mut Value, path: &str) -> bool {
    match value {
        Value::Object(object) => match path.split_once('.') {
            Some((key, rest)) => object.get_mut(key).is_some_and(|value| remove(value, rest)),
            None => object.remove(path).is_some(),
        },
        Value::Array(items) => {
            let mut found = false;
            for item in items {
                found |= remove(item, path);
            }
            found
        }
        _ => false,
    }
}

/// Checks whether a resource conforms to a version of IS-04.
fn conforms(kind: Kind, version: ApiVersion, value: &Value) -> Result<(), serde_json::Error> {
    fn check<T: DeserializeOwned>(value: &Value) -> Result<(), serde_json::Error> {
        T::deserialize(value).map(|_| ())
    }
    macro_rules! check_version {
        ($version:ident) => {
            match kind {
                Kind::Node => check::<$version::Node>(value),
                Kind::Device => check::<$version::Device>(value),
                Kind::Source => check::<$version::Source>(value),
                Kind::Flow => check::<$version::Flow>(value),
                Kind::Sender => check::<$version::Sender>(value),
                Kind::Receiver => check::<$version::Receiver>(value),
            }
        };
    }
    if version == v1_3::API_VERSION {
        check_version!(v1_3)
    } else if version == v1_2::API_VERSION {
        check_version!(v1_2)
    } else if version == v1_1::API_VERSION {
        check_version!(v1_1)
    } else {
        check_version!(v1_0)
    }
}

/// The ID of a resource, even if it is faulty otherwise.
pub fn id_of(value: &Value) -> Option<Uuid> {
    value.get("id")?.as_str()?.parse().ok()
}

/// Parses a resource returned by version `queried` of a Query API as the newest version it conforms
/// to. The error is the reason why it doesn't conform to the newest one.
pub fn parse(
    kind: Kind,
    queried: ApiVersion,
    value: &Value,
) -> Result<ParsedResource, serde_json::Error> {
    let mut first_error = None;
    let mut newer: Vec<&str> = Vec::new();
    for version in VERSIONS.into_iter().filter(|v| *v <= queried) {
        match conforms(kind, version, value) {
            Ok(()) => {
                let mut value = value.clone();
                // what the version doesn't define has not been checked, so it is not used either
                newer.retain(|path| remove(&mut value, path));
                let fault =
                    first_error
                        .filter(|_| !newer.is_empty())
                        .map(|e: serde_json::Error| Fault {
                            attributes: newer.iter().map(|path| path.to_string()).collect(),
                            reason: e.to_string(),
                        });
                return Ok(ParsedResource {
                    resource: extract(kind, value)?,
                    version,
                    fault,
                });
            }
            Err(e) => {
                first_error.get_or_insert(e);
                newer.extend(added_in(kind, version));
            }
        }
    }
    Err(first_error.unwrap_or_else(|| {
        serde::de::Error::custom(format!("API version {queried} is not supported"))
    }))
}

fn extract(kind: Kind, value: Value) -> Result<Resource, serde_json::Error> {
    Ok(match kind {
        Kind::Node => Resource::Node(serde_json::from_value(value)?),
        Kind::Device => Resource::Device(serde_json::from_value(value)?),
        Kind::Source => Resource::Source(serde_json::from_value(value)?),
        Kind::Flow => Resource::Flow(serde_json::from_value(value)?),
        Kind::Sender => Resource::Sender(serde_json::from_value(value)?),
        Kind::Receiver => Resource::Receiver(serde_json::from_value(value)?),
    })
}

#[cfg(test)]
mod test {
    use super::*;
    use serde_json::json;

    const ID: &str = "d34d33b1-2bd1-5ab4-86ee-83afc2e6df90";

    fn sender_v1_1() -> Value {
        json!({
            "id": ID, "version": "1:0", "label": "s", "description": "", "tags": {},
            "device_id": ID, "flow_id": ID, "transport": "urn:x-nmos:transport:rtp.mcast",
            "manifest_href": "http://device/sdp"
        })
    }

    fn sender_v1_3() -> Value {
        let mut sender = sender_v1_1();
        sender["interface_bindings"] = json!(["eth0"]);
        sender["subscription"] = json!({ "active": true, "receiver_id": null });
        sender
    }

    fn receiver_v1_3() -> Value {
        json!({
            "id": ID, "version": "1:0", "label": "r", "description": "", "tags": {},
            "device_id": ID, "transport": "urn:x-nmos:transport:rtp",
            "format": "urn:x-nmos:format:audio", "caps": { "media_types": ["audio/L24"] },
            "interface_bindings": ["eth0"], "subscription": { "active": true, "sender_id": ID }
        })
    }

    fn sender(parsed: &ParsedResource) -> &Sender {
        match &parsed.resource {
            Resource::Sender(sender) => sender,
            other => panic!("not a sender: {other:?}"),
        }
    }

    #[test]
    fn current_resources_are_parsed() {
        let parsed = parse(Kind::Sender, v1_3::API_VERSION, &sender_v1_3()).unwrap();
        assert_eq!(parsed.version, v1_3::API_VERSION);
        assert_eq!(parsed.fault, None);
        assert_eq!(sender(&parsed).subscription.active, Some(true));
    }

    #[test]
    fn old_resources_are_not_faulty() {
        let parsed = parse(Kind::Sender, v1_3::API_VERSION, &sender_v1_1()).unwrap();
        assert_eq!(parsed.version, v1_1::API_VERSION);
        assert_eq!(parsed.fault, None);
        assert_eq!(sender(&parsed).subscription.active, None);

        let node = json!({
            "id": ID, "version": "1:0", "label": "n", "href": "http://node/", "caps": {},
            "services": []
        });
        let parsed = parse(Kind::Node, v1_3::API_VERSION, &node).unwrap();
        assert_eq!(parsed.version, v1_0::API_VERSION);
        assert_eq!(parsed.fault, None);
    }

    #[test]
    fn faulty_attributes_are_reported_and_unknown() {
        let mut value = sender_v1_3();
        value["subscription"]["active"] = json!("yes");
        let parsed = parse(Kind::Sender, v1_3::API_VERSION, &value).unwrap();
        assert_eq!(parsed.version, v1_1::API_VERSION);
        let fault = parsed.fault.clone().expect("faulty");
        assert_eq!(fault.attributes, ["interface_bindings", "subscription"]);
        assert!(fault.reason.contains("yes"), "{}", fault.reason);
        assert_eq!(sender(&parsed).subscription.active, None);
    }

    #[test]
    fn faulty_nested_attributes_are_found() {
        let mut value = receiver_v1_3();
        value.as_object_mut().unwrap().remove("interface_bindings");
        let parsed = parse(Kind::Receiver, v1_3::API_VERSION, &value).unwrap();
        let fault = parsed.fault.expect("faulty");
        assert_eq!(fault.attributes, ["subscription.active"]);
        let Resource::Receiver(receiver) = parsed.resource else {
            panic!("not a receiver");
        };
        assert_eq!(receiver.subscription.active, None);
        assert_eq!(receiver.subscription.sender_id, Some(ID.parse().unwrap()));
    }

    #[test]
    fn resources_that_fit_no_version_are_rejected() {
        let mut value = sender_v1_3();
        value.as_object_mut().unwrap().remove("device_id");
        assert!(parse(Kind::Sender, v1_3::API_VERSION, &value).is_err());
        assert_eq!(id_of(&value), Some(ID.parse().unwrap()));
    }

    #[test]
    fn versions_newer_than_the_queried_one_are_not_tried() {
        let parsed = parse(Kind::Sender, v1_1::API_VERSION, &sender_v1_3()).unwrap();
        assert_eq!(parsed.version, v1_1::API_VERSION);
        assert_eq!(parsed.fault, None);
    }
}
