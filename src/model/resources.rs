//! The resources in terms of what nmouse needs. Attributes are `None` if they are not known, e.g.
//! because the resource was registered with an API version that doesn't define them.

use nmos_rs::{
    bcp_002_01::v1_0::{GroupHint, natural_group},
    common::{Extensions, Rational, Tags, TaiTimestamp, Transport},
    is_04::v1_3::{Clock, Format, MediaType},
};
use serde::{Deserialize, Deserializer};
use tracing::debug;
use uuid::Uuid;

/// The natural group from the tags of a sender or receiver (BCP-002-01).
fn group<'de, D: Deserializer<'de>>(tags: D) -> Result<Option<GroupHint>, D::Error> {
    Ok(
        natural_group(&Tags::deserialize(tags)?).unwrap_or_else(|e| {
            debug!("Ignoring a natural group: {e}");
            None
        }),
    )
}

/// The attributes all resources have.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Core {
    pub id: Uuid,
    pub version: TaiTimestamp,
    pub label: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Node {
    #[serde(flatten)]
    pub core: Core,
    pub href: String,
    pub hostname: Option<String>,
    #[serde(default)]
    pub clocks: Vec<Clock>,
    #[serde(default)]
    pub interfaces: Vec<Interface>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Interface {
    pub name: String,
    pub port_id: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Device {
    #[serde(flatten)]
    pub core: Core,
    #[serde(rename = "type")]
    pub device_type: String,
    pub node_id: Uuid,
    #[serde(default)]
    pub controls: Vec<Control>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Control {
    pub href: String,
    #[serde(rename = "type")]
    pub control_type: String,
    #[serde(default)]
    pub authorization: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Source {
    #[serde(flatten)]
    pub core: Core,
    pub device_id: Uuid,
    pub clock_name: Option<String>,
    pub channels: Option<Vec<Channel>>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Channel {
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Flow {
    #[serde(flatten)]
    pub core: Core,
    pub source_id: Uuid,
    pub format: Format,
    pub media_type: Option<MediaType>,
    pub grain_rate: Option<Rational>,
    pub sample_rate: Option<Rational>,
    pub bit_depth: Option<u32>,
    pub frame_width: Option<u32>,
    pub frame_height: Option<u32>,
    pub interlace_mode: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Sender {
    #[serde(flatten)]
    pub core: Core,
    pub device_id: Uuid,
    pub flow_id: Option<Uuid>,
    #[serde(default, rename = "tags", deserialize_with = "group")]
    pub group: Option<GroupHint>,
    pub transport: Transport,
    pub manifest_href: Option<String>,
    #[serde(default)]
    pub interface_bindings: Vec<String>,
    #[serde(default)]
    pub subscription: SenderSubscription,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct SenderSubscription {
    pub active: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Receiver {
    #[serde(flatten)]
    pub core: Core,
    pub device_id: Uuid,
    #[serde(default, rename = "tags", deserialize_with = "group")]
    pub group: Option<GroupHint>,
    pub transport: Transport,
    pub format: Format,
    #[serde(default)]
    pub interface_bindings: Vec<String>,
    #[serde(default)]
    pub caps: ReceiverCaps,
    #[serde(default)]
    pub subscription: ReceiverSubscription,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct ReceiverCaps {
    pub media_types: Option<Vec<MediaType>>,
    /// BCP-004-01
    pub constraint_sets: Option<Vec<Extensions>>,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct ReceiverSubscription {
    /// Before v1.2, a sender is only given while the receiver is connected.
    pub active: Option<bool>,
    pub sender_id: Option<Uuid>,
}

impl Receiver {
    /// The NMOS sender the receiver is connected to, according to its device.
    pub fn connected_to(&self) -> Option<Uuid> {
        match self.subscription.active {
            Some(false) => None,
            _ => self.subscription.sender_id,
        }
    }
}
