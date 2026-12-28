//! Tells whether a receiver can receive what a sender sends.
//!
//! Many senders have the same properties, so receivers are matched against those instead of against
//! each sender.

use crate::model::{Model, Receiver, Sender};
use nmos_rs::{
    common::{Extensions, Rational, Transport},
    is_04::v1_3::Format,
};
use serde_json::Value;

const CAP: &str = "urn:x-nmos:cap:";

/// What matters for compatibility.
#[derive(Debug, Clone, PartialEq)]
pub struct Properties {
    pub transport: Transport,
    pub format: Option<Format>,
    pub media_type: Option<String>,
    pub grain_rate: Option<Rational>,
    pub sample_rate: Option<Rational>,
    pub bit_depth: Option<u32>,
    pub channels: Option<usize>,
    pub frame_width: Option<u32>,
    pub frame_height: Option<u32>,
    pub interlace_mode: Option<String>,
}

impl Properties {
    pub fn of(sender: &Sender, model: &Model) -> Self {
        let flow = model.flow_of(sender);
        let source = flow.and_then(|flow| model.source_of(flow));
        Self {
            transport: sender.transport.clone(),
            format: flow.map(|f| f.format),
            media_type: flow.and_then(|f| Some(f.media_type.as_ref()?.as_str().to_owned())),
            grain_rate: flow.and_then(|f| f.grain_rate),
            sample_rate: flow.and_then(|f| f.sample_rate),
            bit_depth: flow.and_then(|f| f.bit_depth),
            channels: source.and_then(|s| Some(s.channels.as_ref()?.len())),
            frame_width: flow.and_then(|f| f.frame_width),
            frame_height: flow.and_then(|f| f.frame_height),
            interlace_mode: flow.and_then(|f| f.interlace_mode.clone()),
        }
    }

    /// Identifies senders with the same properties.
    pub fn signature(&self) -> String {
        let rate = |r: &Option<Rational>| {
            r.map(|r| format!("{}/{}", r.numerator, r.denominator))
                .unwrap_or_default()
        };
        let number = |n: Option<u64>| n.map(|n| n.to_string()).unwrap_or_default();
        [
            self.transport.as_str().to_owned(),
            self.format.map(format_name).unwrap_or_default().to_owned(),
            self.media_type.clone().unwrap_or_default(),
            rate(&self.grain_rate),
            rate(&self.sample_rate),
            number(self.bit_depth.map(Into::into)),
            number(self.channels.map(|c| c as u64)),
            number(self.frame_width.map(Into::into)),
            number(self.frame_height.map(Into::into)),
            self.interlace_mode.clone().unwrap_or_default(),
        ]
        .join("|")
    }
}

pub fn format_name(format: Format) -> &'static str {
    match format {
        Format::Video => "video",
        Format::Audio => "audio",
        Format::Data => "data",
        Format::Mux => "mux",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Compatibility {
    Compatible,
    /// There is not enough information. It is worth a try.
    Unknown,
    Incompatible(String),
}

/// Why a sender or receiver can't be routed by nmouse at all, if so.
pub fn unsupported(transport: &Transport) -> Option<String> {
    match transport {
        Transport::Rtp | Transport::RtpMulticast => None,
        Transport::RtpUnicast => Some("RTP unicast can't be routed yet.".to_owned()),
        other => Some(format!(
            "The transport '{}' can't be routed.",
            other.as_str().trim_start_matches("urn:x-nmos:transport:")
        )),
    }
}

pub fn check(sender: &Properties, receiver: &Receiver) -> Compatibility {
    if let Some(reason) =
        unsupported(&sender.transport).or_else(|| unsupported(&receiver.transport))
    {
        return Compatibility::Incompatible(reason);
    }
    let Some(format) = sender.format else {
        return Compatibility::Unknown;
    };
    if format != receiver.format {
        return Compatibility::Incompatible(format!(
            "The sender sends {}, the receiver expects {}.",
            format_name(format),
            format_name(receiver.format)
        ));
    }
    let mut unknown = false;
    if let Some(accepted) = &receiver.caps.media_types {
        match &sender.media_type {
            // media types are not case sensitive
            Some(sent)
                if !accepted
                    .iter()
                    .any(|m| m.as_str().eq_ignore_ascii_case(sent)) =>
            {
                let accepted: Vec<_> = accepted.iter().map(|m| m.as_str()).collect();
                return Compatibility::Incompatible(format!(
                    "The sender sends {sent}, the receiver accepts {}.",
                    accepted.join(", ")
                ));
            }
            Some(_) => {}
            None => unknown = true,
        }
    }
    let sets: Vec<_> = receiver
        .caps
        .constraint_sets
        .iter()
        .flatten()
        .filter(|set| set.get(&format!("{CAP}meta:enabled")) != Some(&Value::Bool(false)))
        .collect();
    if !sets.is_empty() {
        // one of them has to be satisfied
        let mut reason = None;
        let mut undecided = false;
        for set in sets {
            match satisfies(sender, set) {
                Compatibility::Compatible => {
                    reason = None;
                    undecided = false;
                    break;
                }
                Compatibility::Unknown => undecided = true,
                Compatibility::Incompatible(r) => reason = reason.or(Some(r)),
            }
        }
        if undecided {
            unknown = true;
        } else if let Some(reason) = reason {
            return Compatibility::Incompatible(reason);
        }
    }
    if unknown {
        Compatibility::Unknown
    } else {
        Compatibility::Compatible
    }
}

/// Checks a constraint set according to BCP-004-01.
fn satisfies(sender: &Properties, set: &Extensions) -> Compatibility {
    let rational = |r: Rational| r.numerator as f64 / r.denominator.max(1) as f64;
    let mut unknown = false;
    for (urn, constraint) in set {
        let Some(name) = urn.strip_prefix(CAP) else {
            unknown = true;
            continue;
        };
        if name.starts_with("meta:") {
            continue;
        }
        enum Actual {
            Number(f64),
            Text(String),
        }
        let actual = match name {
            "format:media_type" => sender.media_type.clone().map(Actual::Text),
            "format:interlace_mode" => sender.interlace_mode.clone().map(Actual::Text),
            "format:grain_rate" => sender.grain_rate.map(rational).map(Actual::Number),
            "format:sample_rate" => sender.sample_rate.map(rational).map(Actual::Number),
            "format:sample_depth" => sender.bit_depth.map(|v| Actual::Number(v.into())),
            "format:channel_count" => sender.channels.map(|v| Actual::Number(v as f64)),
            "format:frame_width" => sender.frame_width.map(|v| Actual::Number(v.into())),
            "format:frame_height" => sender.frame_height.map(|v| Actual::Number(v.into())),
            _ => None,
        };
        let Some(actual) = actual else {
            unknown = true;
            continue;
        };
        let (satisfied, shown) = match &actual {
            Actual::Text(actual) => {
                let permitted = constraint.get("enum").and_then(Value::as_array);
                let satisfied = permitted.is_none_or(|permitted| {
                    permitted
                        .iter()
                        .filter_map(Value::as_str)
                        .any(|p| p.eq_ignore_ascii_case(actual))
                });
                (satisfied, actual.clone())
            }
            Actual::Number(actual) => {
                let equal = |v: f64| (v - actual).abs() < 1e-6;
                let bound = |key: &str| constraint.get(key).and_then(number);
                let permitted = constraint.get("enum").and_then(Value::as_array);
                let satisfied = permitted.is_none_or(|p| p.iter().filter_map(number).any(equal))
                    && bound("minimum").is_none_or(|min| *actual >= min || equal(min))
                    && bound("maximum").is_none_or(|max| *actual <= max || equal(max));
                (satisfied, format!("{}", (actual * 1000.0).round() / 1000.0))
            }
        };
        if !satisfied {
            let name = name.trim_start_matches("format:").replace('_', " ");
            return Compatibility::Incompatible(format!(
                "The receiver does not accept the sender's {name} ({shown})."
            ));
        }
    }
    if unknown {
        Compatibility::Unknown
    } else {
        Compatibility::Compatible
    }
}

/// A number or a rational.
fn number(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| {
        let rational: Rational = serde_json::from_value(value.clone()).ok()?;
        Some(rational.numerator as f64 / rational.denominator.max(1) as f64)
    })
}

#[cfg(test)]
mod test {
    use super::*;
    use serde_json::json;
    use uuid::Uuid;

    fn sender() -> Properties {
        Properties {
            transport: Transport::RtpMulticast,
            format: Some(Format::Audio),
            media_type: Some("audio/L24".to_owned()),
            grain_rate: None,
            sample_rate: Some(48000.into()),
            bit_depth: Some(24),
            channels: Some(2),
            frame_width: None,
            frame_height: None,
            interlace_mode: None,
        }
    }

    fn receiver(transport: &str, format: &str, caps: Value) -> Receiver {
        serde_json::from_value(json!({
            "id": Uuid::nil(), "version": "1:0", "label": "", "device_id": Uuid::nil(),
            "transport": format!("urn:x-nmos:transport:{transport}"),
            "format": format!("urn:x-nmos:format:{format}"), "caps": caps
        }))
        .unwrap()
    }

    fn incompatible(compatibility: Compatibility) -> bool {
        matches!(compatibility, Compatibility::Incompatible(_))
    }

    #[test]
    fn transport_format_and_media_type_have_to_match() {
        let caps = json!({ "media_types": ["audio/L16", "audio/l24"] });
        let ok = receiver("rtp", "audio", caps.clone());
        assert_eq!(check(&sender(), &ok), Compatibility::Compatible);
        assert!(incompatible(check(
            &sender(),
            &receiver("rtp.ucast", "audio", caps.clone())
        )));
        assert!(incompatible(check(
            &sender(),
            &receiver("mqtt", "audio", caps.clone())
        )));
        assert!(incompatible(check(
            &sender(),
            &receiver("rtp", "video", caps)
        )));
        let l16 = receiver("rtp", "audio", json!({ "media_types": ["audio/L16"] }));
        assert!(incompatible(check(&sender(), &l16)));
    }

    #[test]
    fn missing_information_is_not_incompatible() {
        let any = receiver("rtp", "audio", json!({ "media_types": ["audio/L24"] }));
        let no_flow = Properties {
            format: None,
            ..sender()
        };
        assert_eq!(check(&no_flow, &any), Compatibility::Unknown);
        let no_media_type = Properties {
            media_type: None,
            ..sender()
        };
        assert_eq!(check(&no_media_type, &any), Compatibility::Unknown);
    }

    #[test]
    fn one_constraint_set_has_to_be_satisfied() {
        let with = |sets: Value| receiver("rtp", "audio", json!({ "constraint_sets": sets }));
        let channels = |max: u32| json!({ "urn:x-nmos:cap:format:channel_count": { "minimum": 1, "maximum": max } });
        let rate =
            json!({ "urn:x-nmos:cap:format:sample_rate": { "enum": [{ "numerator": 96000 }] } });
        let unknown = json!({ "urn:x-nmos:cap:transport:packet_time": { "enum": [0.125] } });
        assert_eq!(
            check(&sender(), &with(json!([channels(2)]))),
            Compatibility::Compatible
        );
        assert!(incompatible(check(
            &sender(),
            &with(json!([channels(1), rate]))
        )));
        assert_eq!(
            check(&sender(), &with(json!([rate, channels(8)]))),
            Compatibility::Compatible
        );
        assert_eq!(
            check(&sender(), &with(json!([rate, unknown]))),
            Compatibility::Unknown
        );
        let mut disabled = channels(1);
        disabled["urn:x-nmos:cap:meta:enabled"] = json!(false);
        assert_eq!(
            check(&sender(), &with(json!([disabled]))),
            Compatibility::Compatible
        );
    }
}
