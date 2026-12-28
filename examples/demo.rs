//! Runs nmouse with a registry and devices that only exist in this process, for trying the web UI
//! without NMOS equipment: `cargo run --example demo [NUMBER_OF_DEVICES]`

#[allow(dead_code)]
#[path = "../tests/common/mod.rs"]
mod common;

use common::{FakeDevice, FakeRegistry, Nmouse};
use serde_json::json;

#[tokio::main]
async fn main() {
    let count = std::env::args()
        .nth(1)
        .map_or(8, |arg| arg.parse().expect("a number of devices"));
    let (registry, _task) = FakeRegistry::start().await;
    let mut devices = Vec::new();
    for i in 1..=count {
        devices.push(FakeDevice::start(&registry, &format!("Device {i}")).await);
    }
    // some special cases
    if let [first, second, third, fourth, ..] = &devices[..] {
        first.activate(first.sender, json!({ "master_enable": false }));
        second.state.behaviour.lock().unwrap().error = Some("The device is locked".to_owned());
        let mut receiver = registry.get("receivers", third.receiver);
        receiver["format"] = json!("urn:x-nmos:format:video");
        receiver["caps"] = json!({ "media_types": ["video/raw"] });
        registry.put("receivers", receiver);
        fourth.activate(
            fourth.receiver,
            json!({ "master_enable": true, "sender_id": null }),
        );
    }
    for (device, channels) in devices.iter().step_by(2).zip([8, 64]) {
        device.add_mapping(channels);
        device.map("speakers", 0, "rx", 0);
        device.map("speakers", 1, "rx", 1);
    }
    // some connections with and without problems
    for (tx, rx) in [(3, 4), (4, 5), (5, 6)] {
        if let (Some(tx), Some(rx)) = (devices.get(tx), devices.get(rx)) {
            rx.add_monitors();
            rx.activate(
                rx.receiver,
                json!({ "master_enable": true, "sender_id": tx.sender }),
            );
        }
    }
    let problem = |device: Option<&FakeDevice>, status: u64, message: &str| {
        if let Some(device) = device {
            for (level, index) in [(3, 1), (4, 4)] {
                device.set_status(12, (level, index), json!(status));
                device.set_status(12, (level, index + 1), json!(message));
            }
            device.set_status(12, (4, 6), json!(1));
        }
    };
    problem(devices.get(5), 2, "One of two streams is missing");
    problem(devices.get(6), 3, "Packets arrive too late for playout");
    if let Some(device) = devices.last() {
        for camera in ["Camera 1", "Camera 2"] {
            for (role, label) in [
                ("Video", "Picture"),
                ("Audio 1", "Sound"),
                ("Audio 2", "Atmo"),
            ] {
                device.add("senders", label, &format!("{camera}:{role}"));
                device.add("receivers", label, &format!("{camera}:{role}"));
            }
        }
    }
    let nmouse = Nmouse::start(&registry).await;
    println!("http://{}", nmouse.address);
    tokio::signal::ctrl_c().await.ok();
    nmouse.stop().await;
}
