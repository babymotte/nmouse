mod common;

use axum::http::StatusCode;
use common::{FakeDevice, FakeRegistry, Nmouse, tai_now, tungstenite_text, version};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::sleep;
use uuid::Uuid;

const NO_CONTENT: StatusCode = StatusCode::NO_CONTENT;

fn sender_v1_1(id: Uuid) -> Value {
    json!({
        "id": id, "version": version(), "label": "old", "description": "", "tags": {},
        "device_id": Uuid::nil(), "flow_id": null, "manifest_href": "http://127.0.0.1:1/sdp",
        "transport": "urn:x-nmos:transport:rtp.mcast"
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn resources_follow_the_registry() {
    let (registry, _task) = FakeRegistry::start().await;
    let first = FakeDevice::start(&registry, "first").await;
    let nmouse = Nmouse::start(&registry).await;
    nmouse.wait_for_device(&first).await;
    let sender = nmouse
        .get(&format!("state/senders/{}", first.sender))
        .unwrap();
    assert_eq!(sender["summary"], "L24, 48 kHz, 2 ch");
    assert_eq!(sender["channels"], json!(["L", "R"]));
    assert_eq!(sender["legs"][0]["destinationIp"], "239.0.0.1");
    // only after all types of resources have been read
    nmouse
        .wait_for("state/registry", |r| {
            r.is_some_and(|r| r["connected"] == true)
        })
        .await;

    // added, changed and removed while connected
    let second = FakeDevice::start(&registry, "second").await;
    nmouse.wait_for_device(&second).await;
    let mut device = registry.get("devices", second.device);
    device["label"] = json!("renamed");
    registry.put("devices", device);
    let key = format!("state/devices/{}", second.device);
    nmouse
        .wait_for(&key, |d| d.unwrap()["label"] == "renamed")
        .await;
    registry.remove("devices", second.device);
    nmouse.wait_for(&key, |d| d.is_none()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn missed_changes_are_found_after_reconnecting() {
    let (registry, _task) = FakeRegistry::start().await;
    let first = FakeDevice::start(&registry, "first").await;
    let second = FakeDevice::start(&registry, "second").await;
    let nmouse = Nmouse::start(&registry).await;
    nmouse.wait_for_device(&first).await;
    nmouse.wait_for_device(&second).await;

    // the last one of its type, for which the registry doesn't send anything at all
    for device in [&first, &second] {
        registry.remove_silently("receivers", device.receiver);
    }
    registry.remove_silently("senders", first.sender);
    let mut device = registry.get("devices", first.device);
    device["label"] = json!("renamed");
    registry.put_silently("devices", device);
    registry.drop_connections();

    for key in [
        format!("receivers/{}", first.receiver),
        format!("receivers/{}", second.receiver),
        format!("senders/{}", first.sender),
    ] {
        nmouse
            .wait_for(&format!("state/{key}"), |r| r.is_none())
            .await;
    }
    let key = format!("state/devices/{}", first.device);
    nmouse
        .wait_for(&key, |d| d.unwrap()["label"] == "renamed")
        .await;
    assert!(
        nmouse
            .get(&format!("state/senders/{}", second.sender))
            .is_some()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn last_known_state_stays_while_the_registry_is_gone() {
    let (registry, task) = FakeRegistry::start().await;
    let device = FakeDevice::start(&registry, "device").await;
    let nmouse = Nmouse::start(&registry).await;
    nmouse.wait_for_device(&device).await;
    task.abort();
    registry.drop_connections();
    let status = nmouse
        .wait_for("state/registry", |r| r.unwrap()["connected"] == false)
        .await
        .unwrap();
    assert!(status["error"].is_string());
    assert!(
        nmouse
            .get(&format!("state/devices/{}", device.device))
            .is_some()
    );
}

/// Both in the initial state and in changes.
#[tokio::test(flavor = "multi_thread")]
async fn old_and_faulty_resources_do_not_affect_others() {
    let (registry, _task) = FakeRegistry::start().await;
    let device = FakeDevice::start(&registry, "device").await;
    let ids: Vec<Uuid> = (0..8).map(|_| Uuid::new_v4()).collect();
    let put_all = |ids: &[Uuid]| {
        registry.put("senders", sender_v1_1(ids[0]));
        let mut faulty = registry.get("senders", device.sender);
        faulty["id"] = json!(ids[1]);
        faulty["subscription"] = json!({ "active": "yes" });
        registry.put("senders", faulty);
        let mut broken = sender_v1_1(ids[2]);
        broken["device_id"] = json!(17);
        registry.put("senders", broken);
        registry.put("senders", sender_v1_1(ids[3]));
    };
    put_all(&ids[..4]);
    let nmouse = Nmouse::start(&registry).await;
    nmouse.wait_for_device(&device).await;
    put_all(&ids[4..]);
    for ids in ids.chunks(4) {
        let sender = async |id: Uuid| {
            let key = format!("state/senders/{id}");
            nmouse.wait_for(&key, |s| s.is_some()).await.unwrap()
        };
        let old = sender(ids[0]).await;
        assert_eq!(
            (&old["apiVersion"], &old["fault"]),
            (&json!("v1.1"), &Value::Null)
        );
        let faulty = sender(ids[1]).await;
        assert!(faulty["fault"].as_str().unwrap().contains("subscription"));
        sender(ids[3]).await;
        assert!(nmouse.get(&format!("state/senders/{}", ids[2])).is_none());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn registry_without_downgrade_queries_works() {
    let (registry, _task) = FakeRegistry::with(false).await;
    let device = FakeDevice::start(&registry, "device").await;
    let nmouse = Nmouse::start(&registry).await;
    nmouse.wait_for_device(&device).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn receivers_are_connected_and_disconnected() {
    let (registry, _task) = FakeRegistry::start().await;
    let tx = FakeDevice::start(&registry, "tx").await;
    let rx = FakeDevice::start(&registry, "rx").await;
    let nmouse = Nmouse::start(&registry).await;
    nmouse.wait_for_device(&tx).await;
    nmouse.wait_for_device(&rx).await;

    let (status, body) = nmouse.connect(tx.sender, rx.receiver, None).await;
    assert_eq!(status, NO_CONTENT, "{body}");
    let route = nmouse.wait_for_route(rx.receiver, "connected").await;
    assert_eq!(route["senderId"], json!(tx.sender));
    let (kind, patch) = rx.patches().pop().unwrap();
    assert_eq!(kind, "receivers");
    assert_eq!(patch["sender_id"], json!(tx.sender));
    assert_eq!(patch["activation"]["mode"], "activate_immediate");
    assert_eq!(patch["transport_file"]["type"], "application/sdp");
    assert_eq!(
        patch["transport_params"],
        json!([{ "rtp_enabled": true }, { "rtp_enabled": false }])
    );

    // the sender moves to another address, which the receiver doesn't know about
    let (status, body) = nmouse
        .send(
            nmouse
                .http
                .patch(nmouse.url(&format!("senders/{}", tx.sender)))
                .json(
                    &json!({ "legs": [{ "destinationIp": "239.1.1.1", "destinationPort": 5010 }] }),
                ),
        )
        .await;
    assert_eq!(status, NO_CONTENT, "{body}");
    let key = format!("state/routes/{}", rx.receiver);
    nmouse.wait_for(&key, |r| r.unwrap()["stale"] == true).await;
    nmouse.connect(tx.sender, rx.receiver, None).await;
    nmouse
        .wait_for(&key, |r| r.unwrap()["stale"] == false)
        .await;

    let url = nmouse.url(&format!("connections/{}", rx.receiver));
    let (status, _) = nmouse.send(nmouse.http.delete(url)).await;
    assert_eq!(status, NO_CONTENT);
    nmouse.wait_for(&key, |r| r.is_none()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_by_other_controllers_are_shown() {
    let (registry, _task) = FakeRegistry::start().await;
    let device = FakeDevice::start(&registry, "device").await;
    let nmouse = Nmouse::start(&registry).await;
    nmouse.wait_for_device(&device).await;
    device.activate(
        device.receiver,
        json!({ "master_enable": true, "sender_id": device.sender }),
    );
    nmouse.wait_for_route(device.receiver, "connected").await;
    device.activate(device.receiver, json!({ "sender_id": null }));
    nmouse.wait_for_route(device.receiver, "external").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_route_is_not_stale_until_its_address_is_known() {
    let (registry, _task) = FakeRegistry::start().await;
    let first = FakeDevice::start(&registry, "first").await;
    let second = FakeDevice::start(&registry, "second").await;
    let nmouse = Nmouse::start(&registry).await;
    nmouse.wait_for_device(&first).await;
    nmouse.wait_for_device(&second).await;
    let address = async |key: &str, ip: &str| {
        nmouse
            .wait_for(key, |v| v.unwrap()["legs"][0]["destinationIp"] == ip)
            .await;
    };
    second.activate(
        second.sender,
        json!({ "transport_params": [{ "destination_ip": "239.0.0.9" }] }),
    );
    address(&format!("state/senders/{}", second.sender), "239.0.0.9").await;
    let receiver = format!("state/receivers/{}", first.receiver);
    let connect = |sender, ip: &str| {
        first.activate(
            first.receiver,
            json!({
                "master_enable": true, "sender_id": sender,
                "transport_params": [{ "multicast_ip": ip }, { "rtp_enabled": false }]
            }),
        );
    };
    connect(first.sender, "239.0.0.1");
    address(&receiver, "239.0.0.1").await;

    // the registry reports the new sender before the device has been asked for the address
    first.state.behaviour.lock().unwrap().delay = Duration::from_millis(500);
    connect(second.sender, "239.0.0.9");
    let route = format!("state/routes/{}", first.receiver);
    let changed = nmouse
        .wait_for(&route, |r| r.unwrap()["senderId"] == json!(second.sender))
        .await
        .unwrap();
    assert_eq!(changed["stale"], false);
    address(&receiver, "239.0.0.9").await;
    assert_eq!(nmouse.get(&route).unwrap()["stale"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn natural_groups_are_shown() {
    let (registry, _task) = FakeRegistry::start().await;
    let first = FakeDevice::start(&registry, "first").await;
    let second = FakeDevice::start(&registry, "second").await;
    // both belong to the same node
    let mut device = registry.get("devices", second.device);
    device["node_id"] = registry.get("devices", first.device)["node_id"].clone();
    registry.put("devices", device);
    let nmouse = Nmouse::start(&registry).await;
    nmouse.wait_for_device(&first).await;
    nmouse.wait_for_device(&second).await;
    let group = async |device: &FakeDevice, kind: &str, hint: &str| {
        let id = device.add(kind, "x", hint);
        let view = nmouse
            .wait_for(&format!("state/{kind}/{id}"), |v| v.is_some())
            .await;
        view.unwrap()["group"].clone()
    };

    let video = group(&first, "senders", "Camera:Video").await;
    assert_eq!(video["name"], "Camera");
    assert_eq!(video["role"], "Video");
    let audio = group(&first, "receivers", "Camera:Audio 1:device").await;
    assert_eq!(audio["id"], video["id"]);
    let other = group(&second, "senders", "Camera:Video").await;
    assert_ne!(other["id"], video["id"]);

    let left = group(&first, "senders", "Wall:Left:node").await;
    let right = group(&second, "senders", "Wall:Right:node").await;
    assert_eq!(left["id"], right["id"]);

    for none in ["", "no role", "a:b:system"] {
        assert_eq!(group(&first, "senders", none).await, Value::Null, "{none}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn inactive_senders_are_handled_according_to_the_policy() {
    let (registry, _task) = FakeRegistry::start().await;
    let device = FakeDevice::start(&registry, "device").await;
    let nmouse = Nmouse::start(&registry).await;
    nmouse.wait_for_device(&device).await;
    let sender_key = format!("state/senders/{}", device.sender);
    let disable = async || {
        device.activate(device.sender, json!({ "master_enable": false }));
        nmouse
            .wait_for(&sender_key, |s| s.unwrap()["active"] == false)
            .await;
    };

    disable().await;
    let (status, body) = nmouse.connect(device.sender, device.receiver, None).await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::CONFLICT, &json!("sender_inactive"))
    );
    assert!(device.patches().is_empty());

    let (status, body) = nmouse
        .connect(device.sender, device.receiver, Some(true))
        .await;
    assert_eq!(status, NO_CONTENT, "{body}");
    nmouse
        .wait_for(&sender_key, |s| s.unwrap()["active"] == true)
        .await;
    nmouse.wait_for_route(device.receiver, "connected").await;

    disable().await;
    nmouse
        .save_settings(json!({ "idleSender": "enable" }))
        .await;
    let (status, body) = nmouse.connect(device.sender, device.receiver, None).await;
    assert_eq!(status, NO_CONTENT, "{body}");
    nmouse
        .wait_for(&sender_key, |s| s.unwrap()["active"] == true)
        .await;

    disable().await;
    nmouse.save_settings(json!({ "idleSender": "never" })).await;
    let (status, body) = nmouse.connect(device.sender, device.receiver, None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body["message"].as_str().unwrap().contains("inactive"),
        "{body}"
    );
    assert_eq!(nmouse.get(&sender_key).unwrap()["active"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn failures_are_reported() {
    let (registry, _task) = FakeRegistry::start().await;
    let tx = FakeDevice::start(&registry, "tx").await;
    let rx = FakeDevice::start(&registry, "rx").await;
    let nmouse = Nmouse::start(&registry).await;
    nmouse.wait_for_device(&tx).await;
    nmouse.wait_for_device(&rx).await;

    // violates a constraint, so nothing is sent
    *rx.state.constraints.lock().unwrap() = json!([{ "rtp_enabled": { "enum": [false] } }]);
    let (status, body) = nmouse.connect(tx.sender, rx.receiver, None).await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("constraint"))
    );
    assert!(rx.patches().is_empty());
    *rx.state.constraints.lock().unwrap() = json!([{ "rtp_enabled": {} }]);

    rx.state.behaviour.lock().unwrap().error = Some("out of cheese".to_owned());
    let (status, body) = nmouse.connect(tx.sender, rx.receiver, None).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body["message"].as_str().unwrap().contains("out of cheese"));
    // not that of the previous attempt, which may still be shown for a moment
    nmouse
        .wait_for(&format!("state/routes/{}", rx.receiver), |r| {
            r.is_some_and(|r| {
                r["error"]
                    .as_str()
                    .is_some_and(|e| e.contains("out of cheese"))
            })
        })
        .await;

    // incompatible
    let mut receiver = registry.get("receivers", rx.receiver);
    receiver["caps"] = json!({ "media_types": ["audio/L16"] });
    receiver["version"] = json!(version());
    registry.put("receivers", receiver);
    let key = format!("state/receivers/{}", rx.receiver);
    let receiver = nmouse
        .wait_for(&key, |r| {
            !r.unwrap()["incompatible"].as_object().unwrap().is_empty()
        })
        .await
        .unwrap();
    let sender = nmouse.get(&format!("state/senders/{}", tx.sender)).unwrap();
    assert!(receiver["incompatible"][sender["signature"].as_str().unwrap()].is_string());
    let (_, body) = nmouse.connect(tx.sender, rx.receiver, None).await;
    assert_eq!(body["code"], "incompatible");

    let (status, _) = nmouse.connect(tx.sender, Uuid::new_v4(), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn slow_devices_do_not_block_others() {
    let (registry, _task) = FakeRegistry::start().await;
    let slow = FakeDevice::start(&registry, "slow").await;
    let fast = FakeDevice::start(&registry, "fast").await;
    slow.state.behaviour.lock().unwrap().delay = Duration::from_secs(60);
    let nmouse = Nmouse::start(&registry).await;
    nmouse.wait_for_device(&fast).await;
    let (status, body) = nmouse.connect(fast.sender, fast.receiver, None).await;
    assert_eq!(status, NO_CONTENT, "{body}");
    let key = format!("state/devices/{}", slow.device);
    nmouse
        .wait_for(&key, |d| d.unwrap()["control"] == "unreachable")
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_confirmation_is_shown() {
    let (registry, _task) = FakeRegistry::start().await;
    let device = FakeDevice::start(&registry, "device").await;
    device.state.behaviour.lock().unwrap().silent = true;
    let nmouse = Nmouse::start(&registry).await;
    nmouse.wait_for_device(&device).await;
    nmouse.connect(device.sender, device.receiver, None).await;
    nmouse.wait_for_route(device.receiver, "pending").await;
    let key = format!("state/routes/{}", device.receiver);
    let unconfirmed = |r: Option<&Value>| r.is_some_and(|r| r["state"] == "unconfirmed");
    nmouse
        .wait_at_most(Duration::from_secs(15), &key, unconfirmed)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn connections_are_only_restored_if_enabled() {
    let (registry, _task) = FakeRegistry::start().await;
    let device = FakeDevice::start(&registry, "device").await;
    let nmouse = Nmouse::start(&registry).await;
    nmouse.wait_for_device(&device).await;
    nmouse.connect(device.sender, device.receiver, None).await;
    nmouse.wait_for_route(device.receiver, "connected").await;

    let receiver_key = format!("state/receivers/{}", device.receiver);
    let restart = async || {
        registry.remove("receivers", device.receiver);
        nmouse.wait_for(&receiver_key, |r| r.is_none()).await;
        device.reset_receiver();
        device.register_receiver();
        nmouse.wait_for(&receiver_key, |r| r.is_some()).await;
    };
    let before = device.patches().len();
    restart().await;
    sleep(Duration::from_millis(500)).await;
    assert_eq!(device.patches().len(), before);
    assert_eq!(
        nmouse.get(&format!("state/routes/{}", device.receiver)),
        None
    );

    nmouse.save_settings(json!({ "restoreRoutes": true })).await;
    nmouse.connect(device.sender, device.receiver, None).await;
    nmouse.wait_for_route(device.receiver, "connected").await;
    let route_key = format!("config/routes/{}", device.receiver);
    nmouse
        .wait_for(&route_key, |r| r == Some(&json!(device.sender)))
        .await;
    restart().await;
    nmouse.wait_for_route(device.receiver, "connected").await;

    // the receiver restarts while nmouse isn't running and only comes back later
    let data_dir = nmouse.stop().await;
    registry.remove("receivers", device.receiver);
    device.reset_receiver();
    let nmouse = Nmouse::start_in(&registry, data_dir.clone()).await;
    nmouse
        .wait_for("state/registry", |r| {
            r.is_some_and(|r| r["connected"] == true)
        })
        .await;
    assert_eq!(
        nmouse.get("config/settings").unwrap()["restoreRoutes"],
        true
    );
    device.register_receiver();
    nmouse.wait_for_route(device.receiver, "connected").await;
    nmouse.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn browsers_can_not_write() {
    let (registry, _task) = FakeRegistry::start().await;
    let nmouse = Nmouse::start_protected(&registry).await;
    let token = nmouse.token().await.expect("a token");
    nmouse.wait_for("config/settings", |s| s.is_some()).await;

    let set = |key: &str| json!({ "set": { "transactionId": 1, "key": key, "value": "hacked" } });
    let delete = json!({ "delete": { "transactionId": 1, "key": "nmouse/config/settings" } });
    let read_other = json!({ "pGet": { "transactionId": 1, "requestPattern": "#" } });
    for token in [None, Some(token.as_str())] {
        for request in [
            &set("nmouse/config/settings"),
            &set("other"),
            &delete,
            &read_other,
        ] {
            let mut socket = nmouse.socket(token).await;
            socket.send(tungstenite_text(request)).await.unwrap();
            // either an error or a closed connection
            if let Some(Ok(response)) = socket.next().await
                && let Ok(text) = response.to_text()
                && !text.is_empty()
            {
                assert!(text.contains("\"err\""), "{request}: {text}");
            }
        }
    }
    for token in [None, Some(token.as_str())] {
        let mut requests = vec![
            nmouse
                .http
                .post(nmouse.url("set/nmouse/config/settings"))
                .json(&json!("hacked")),
            nmouse
                .http
                .delete(nmouse.url("delete/nmouse/config/settings")),
            nmouse.http.delete(nmouse.url("pdelete/nmouse/%23")),
            nmouse.http.post(nmouse.url("import")).json(&json!({})),
            nmouse.http.get(nmouse.url("export")),
        ];
        for request in requests.drain(..) {
            let request = match token {
                Some(token) => request.bearer_auth(token),
                None => request,
            };
            let response = request.send().await.unwrap();
            assert!(!response.status().is_success(), "{response:?}");
        }
    }
    sleep(Duration::from_millis(200)).await;
    assert_eq!(nmouse.get("config/settings").unwrap()["idleSender"], "ask");
}

#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread")]
async fn debug_builds_have_no_access_control() {
    let (registry, _task) = FakeRegistry::start().await;
    let nmouse = Nmouse::start(&registry).await;
    assert_eq!(nmouse.token().await, None);

    let mut socket = nmouse.socket(None).await;
    let set = json!({ "set": { "transactionId": 1, "key": "nmouse/ws", "value": 1 } });
    socket.send(tungstenite_text(&set)).await.unwrap();
    let request = nmouse.http.post(nmouse.url("set/nmouse/rest"));
    let response = request.json(&json!(2)).send().await.unwrap();
    assert!(response.status().is_success(), "{response:?}");
    nmouse.wait_for("ws", |v| v == Some(&json!(1))).await;
    nmouse.wait_for("rest", |v| v == Some(&json!(2))).await;
}

/// The published output with this ID.
fn output<'a>(mapping: Option<&'a Value>, id: &str) -> Option<&'a Value> {
    let mut outputs = mapping?["outputs"].as_array()?.iter();
    outputs.find(|output| output["id"] == id)
}

#[tokio::test(flavor = "multi_thread")]
async fn channels_are_mapped() {
    let (registry, _task) = FakeRegistry::start().await;
    let device = FakeDevice::start(&registry, "device").await;
    device.add_mapping(8);
    let nmouse = Nmouse::start(&registry).await;
    nmouse.wait_for_device(&device).await;
    let key = format!("state/mappings/{}", device.device);
    let mapping = nmouse
        .wait_for(&key, |m| {
            output(m, "tx").is_some_and(|o| o["senderIds"] == json!([device.sender]))
        })
        .await
        .unwrap();
    let tx = output(Some(&mapping), "tx").unwrap();
    assert_eq!(tx["map"], json!([null, null]));
    assert_eq!(tx["routableInputs"], json!(["mics"]));
    assert_eq!(tx["unroutable"], true);
    assert_eq!(tx["hasSource"], true);
    assert_eq!(
        output(Some(&mapping), "speakers").unwrap()["hasSource"],
        false
    );
    let inputs = mapping["inputs"].as_array().unwrap();
    let rx = inputs.iter().find(|i| i["id"] == "rx").unwrap();
    assert_eq!(rx["receiverId"], json!(device.receiver));
    assert_eq!(rx["channels"], json!(["Left", "Right"]));

    // only what changes is sent
    let source = |input: &str, channel: u32| json!({ "input": input, "channel": channel });
    let changes = json!([
        { "output": "tx", "channel": 0, "source": source("mics", 3) },
        { "output": "tx", "channel": 1, "source": source("mics", 2) }
    ]);
    let (status, body) = nmouse.map(device.device, changes).await;
    assert_eq!(status, NO_CONTENT, "{body}");
    let (_, request) = device.patches().pop().unwrap();
    assert_eq!(request["activation"]["mode"], "activate_immediate");
    assert_eq!(
        request["action"],
        json!({ "tx": {
            "0": { "input": "mics", "channel_index": 3 },
            "1": { "input": "mics", "channel_index": 2 }
        } })
    );
    let is = |id: &'static str, map: Value| {
        move |m: Option<&Value>| output(m, id).is_some_and(|o| o["map"] == map)
    };
    let swapped = json!([source("mics", 3), source("mics", 2)]);
    nmouse.wait_for(&key, is("tx", swapped)).await;

    let changes = json!([
        { "output": "tx", "channel": 0, "source": null },
        { "output": "tx", "channel": 1, "source": null }
    ]);
    let (status, body) = nmouse.map(device.device, changes).await;
    assert_eq!(status, NO_CONTENT, "{body}");
    nmouse.wait_for(&key, is("tx", json!([null, null]))).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mapping_changes_by_other_controllers_are_shown() {
    let (registry, _task) = FakeRegistry::start().await;
    let device = FakeDevice::start(&registry, "device").await;
    device.add_mapping(2);
    let nmouse = Nmouse::start(&registry).await;
    let key = format!("state/mappings/{}", device.device);
    nmouse.wait_for(&key, |m| m.is_some()).await;
    let first = |m: Option<&Value>| output(m, "speakers").unwrap()["map"][0]["channel"].clone();

    device.map("speakers", 0, "rx", 1);
    nmouse.wait_for(&key, |m| first(m) == 1).await;

    // a device that doesn't tell the registry needs a refresh
    device.state.behaviour.lock().unwrap().silent = true;
    device.map("speakers", 0, "rx", 0);
    let url = nmouse.url(&format!("devices/{}/mapping/refresh", device.device));
    let (status, body) = nmouse.send(nmouse.http.post(url)).await;
    assert_eq!(status, NO_CONTENT, "{body}");
    nmouse.wait_for(&key, |m| first(m) == 0).await;

    registry.remove("devices", device.device);
    nmouse.wait_for(&key, |m| m.is_none()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn impossible_mappings_are_rejected() {
    let (registry, _task) = FakeRegistry::start().await;
    let device = FakeDevice::start(&registry, "device").await;
    let other = FakeDevice::start(&registry, "other").await;
    device.add_mapping(4);
    let nmouse = Nmouse::start(&registry).await;
    let key = format!("state/mappings/{}", device.device);
    nmouse.wait_for(&key, |m| m.is_some()).await;
    nmouse.wait_for_device(&other).await;
    let change = |output: &str, input: &str, channel: u32| {
        json!([{ "output": output, "channel": 0,
            "source": { "input": input, "channel": channel } }])
    };

    for (output, input, channel) in [
        ("tx", "rx", 0),       // not routable
        ("tx", "mics", 0),     // half a pair
        ("speakers", "rx", 2), // there are only two channels
        ("nothing", "rx", 0),
    ] {
        let (status, body) = nmouse
            .map(device.device, change(output, input, channel))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["code"], "constraint");
    }
    let (status, _) = nmouse.map(device.device, json!([])).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(device.patches().is_empty());

    let (status, body) = nmouse.map(other.device, change("tx", "rx", 0)).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body["message"].as_str().unwrap().contains("IS-08"));
    let (status, _) = nmouse.map(Uuid::nil(), change("tx", "rx", 0)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    device.state.behaviour.lock().unwrap().error = Some("The device is locked".to_owned());
    let (status, body) = nmouse.map(device.device, change("speakers", "rx", 0)).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body["message"].as_str().unwrap().contains("locked"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_health_of_senders_and_receivers_is_shown() {
    let (registry, _task) = FakeRegistry::start().await;
    let device = FakeDevice::start(&registry, "device").await;
    device.add_monitors();
    let nmouse = Nmouse::start(&registry).await;
    let key = |id: Uuid| format!("state/statuses/{id}");
    let (sender, receiver) = (key(device.sender), key(device.receiver));
    let is =
        |health: &'static str| move |s: Option<&Value>| s.is_some_and(|s| s["health"] == health);
    let status = nmouse.wait_for(&receiver, is("healthy")).await.unwrap();
    let domains = |status: &Value| -> Vec<Value> {
        let domains = status["domains"].as_array().unwrap().iter();
        domains.map(|d| d["domain"].clone()).collect()
    };
    assert_eq!(
        domains(&status),
        ["link", "connection", "synchronization", "stream"]
    );
    let status = nmouse.wait_for(&sender, is("healthy")).await.unwrap();
    assert_eq!(
        domains(&status),
        ["link", "transmission", "synchronization", "essence"]
    );

    // counters are read along with a changed status
    let counter = |s: Option<&Value>| s.unwrap()["counters"][0]["value"].clone();
    device
        .state
        .monitors
        .lock()
        .unwrap()
        .get_mut(&12)
        .unwrap()
        .counter = 7;
    device.set_status(12, (4, 4), json!(2));
    device.set_status(12, (4, 5), json!("One leg is down"));
    device.set_status(12, (3, 1), json!(2));
    let status = nmouse
        .wait_for(&receiver, |s| is("partiallyHealthy")(s) && counter(s) == 7)
        .await
        .unwrap();
    assert_eq!(status["counters"][0]["kind"], "lostPackets");
    assert_eq!(status["domains"][1]["message"], "One leg is down");
    assert!(is("healthy")(nmouse.get(&sender).as_ref()));

    let reset = async |id: Uuid| {
        let url = nmouse.url(&format!("statuses/{id}/reset"));
        nmouse.send(nmouse.http.post(url)).await
    };
    let (code, body) = reset(device.receiver).await;
    assert_eq!(code, NO_CONTENT, "{body}");
    nmouse.wait_for(&receiver, |s| counter(s) == 0).await;
    assert_eq!(reset(Uuid::nil()).await.0, StatusCode::NOT_FOUND);

    // a receiver that is added and another one that is removed later on
    let other = device.add("receivers", "other", "a:b");
    device.add_monitor(13, false, other);
    nmouse.wait_for(&key(other), is("healthy")).await;
    device.state.monitors.lock().unwrap().remove(&13);
    device.add_monitor(12, false, device.receiver);
    nmouse.wait_for(&key(other), |s| s.is_none()).await;
    nmouse.wait_for(&receiver, is("healthy")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_health_is_unknown_without_a_connection() {
    let (registry, _task) = FakeRegistry::start().await;
    let device = FakeDevice::start(&registry, "device").await;
    device.add_monitors();
    let nmouse = Nmouse::start(&registry).await;
    let key = format!("state/statuses/{}", device.receiver);
    let device_key = format!("state/devices/{}", device.device);
    nmouse.wait_for(&key, |s| s.is_some()).await;

    device.state.behaviour.lock().unwrap().error = Some("no".to_owned());
    device.drop_control();
    nmouse.wait_for(&key, |s| s.is_none()).await;
    nmouse
        .wait_for(&device_key, |d| d.unwrap()["monitoringError"].is_string())
        .await;

    // what changed in the meantime is found out after reconnecting
    device.set_status(12, (3, 1), json!(3));
    device.state.behaviour.lock().unwrap().error = None;
    nmouse
        .wait_for(&key, |s| s.is_some_and(|s| s["health"] == "unhealthy"))
        .await;
    nmouse
        .wait_for(&device_key, |d| d.unwrap()["monitoringError"].is_null())
        .await;

    registry.remove("devices", device.device);
    nmouse.wait_for(&key, |s| s.is_none()).await;
}

fn in_millis(duration: Duration) -> u64 {
    let utc = tai_now() - Duration::from_secs(37);
    (utc + duration).as_millis().try_into().unwrap()
}

/// When a device was told to change its receiver.
fn requested_times(device: &FakeDevice) -> Vec<Value> {
    let patches = device.patches();
    let activations = patches.iter().map(|(_, patch)| &patch["activation"]);
    activations
        .filter(|it| it["mode"] == "activate_scheduled_absolute")
        .map(|it| it["requested_time"].clone())
        .collect()
}

async fn wait_for_switch(nmouse: &Nmouse, state: &str) -> (Uuid, Value) {
    for _ in 0..100 {
        if let Some((id, switch)) = nmouse.switches().pop()
            && switch["state"] == state
        {
            return (id, switch);
        }
        sleep(Duration::from_millis(100)).await;
    }
    panic!("there is no switch that is {state}");
}

async fn wait_for_no_switch(nmouse: &Nmouse) {
    // or else there may not be any state yet
    nmouse.wait_for("state/registry", |r| r.is_some()).await;
    for _ in 0..50 {
        if nmouse.switches().is_empty() {
            return;
        }
        sleep(Duration::from_millis(100)).await;
    }
    panic!("there are still {:?}", nmouse.switches());
}

async fn two_devices() -> (FakeRegistry, FakeDevice, FakeDevice, Nmouse) {
    let (registry, _task) = FakeRegistry::start().await;
    let first = FakeDevice::start(&registry, "first").await;
    let second = FakeDevice::start(&registry, "second").await;
    let nmouse = Nmouse::start(&registry).await;
    nmouse.wait_for_device(&first).await;
    nmouse.wait_for_device(&second).await;
    (registry, first, second, nmouse)
}

#[tokio::test(flavor = "multi_thread")]
async fn connections_are_switched_together() {
    let (_registry, first, second, nmouse) = two_devices().await;
    let swapped = [
        (first.receiver, Some(second.sender)),
        (second.receiver, Some(first.sender)),
    ];
    let (status, body) = nmouse.switch(&swapped, None).await;
    assert_eq!(status, NO_CONTENT, "{body}");
    for (receiver, sender) in swapped {
        let route = nmouse.wait_for_route(receiver, "connected").await;
        assert_eq!(route["senderId"], json!(sender));
    }
    assert_eq!(requested_times(&first).len(), 1);
    assert_eq!(requested_times(&first), requested_times(&second));

    // at a given time, one of them is disconnected
    let at = in_millis(Duration::from_secs(4));
    let changes = [
        (first.receiver, Some(first.sender)),
        (second.receiver, None),
    ];
    let (status, body) = nmouse.switch(&changes, Some(at)).await;
    assert_eq!(status, NO_CONTENT, "{body}");
    let (_, switch) = wait_for_switch(&nmouse, "scheduled").await;
    assert_eq!(switch["at"], at);
    let is_connected_to = async |sender: Uuid| {
        let key = format!("state/routes/{}", first.receiver);
        nmouse
            .wait_for(&key, |r| {
                r.is_some_and(|r| r["senderId"] == json!(sender) && r["state"] == "connected")
            })
            .await;
    };
    is_connected_to(second.sender).await;
    is_connected_to(first.sender).await;
    assert!(in_millis(Duration::ZERO) >= at);
    let key = format!("state/routes/{}", second.receiver);
    nmouse.wait_for(&key, |r| r.is_none()).await;
    let expected = format!("{}:{:09}", at / 1000 + 37, at % 1000 * 1_000_000);
    for device in [&first, &second] {
        let time = requested_times(device)[1].as_str().unwrap().to_owned();
        let (seconds, nanos) = time.split_once(':').unwrap();
        assert_eq!(format!("{seconds}:{nanos:0>9}"), expected);
    }
    wait_for_no_switch(&nmouse).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn either_all_connections_are_switched_or_none() {
    let (_registry, first, second, nmouse) = two_devices().await;
    let changes = [
        (first.receiver, Some(first.sender)),
        (second.receiver, Some(first.sender)),
    ];
    let fails = async |reason: &str| {
        let (status, body) = nmouse.switch(&changes, None).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        let message = body["message"].as_str().unwrap();
        assert!(message.contains(reason), "{message}");
        assert!(first.state.scheduled.lock().unwrap().is_empty());
        message.to_owned()
    };

    second.state.behaviour.lock().unwrap().error = Some("Broken".into());
    assert!(fails("Broken").await.contains("in @ second: "));
    second.state.behaviour.lock().unwrap().error = None;
    second.state.behaviour.lock().unwrap().is_slow_by = 30;
    fails("s slow").await;
    second.state.behaviour.lock().unwrap().is_slow_by = 0;
    assert!(requested_times(&first).is_empty());

    // the change of another controller is not cancelled
    let id = second.receiver.to_string();
    let foreign = json!({ "master_enable": false });
    let set = |value: &Value| {
        let mut scheduled = second.state.scheduled.lock().unwrap();
        scheduled.insert(id.clone(), value.clone());
    };
    set(&foreign);
    let message = fails("An activation is pending").await;
    assert!(!message.contains("nevertheless"), "{message}");
    let remaining = second.state.scheduled.lock().unwrap().remove(&id);
    assert_eq!(remaining, Some(foreign));

    second.state.behaviour.lock().unwrap().hangs = true;
    fails("didn't answer in time").await;
    assert!(second.state.scheduled.lock().unwrap().is_empty());
    sleep(Duration::from_secs(1)).await;
    for device in [&first, &second] {
        let key = format!("state/routes/{}", device.receiver);
        assert_eq!(nmouse.get(&key), None);
    }

    // nothing of that prevents another attempt
    second.state.behaviour.lock().unwrap().hangs = false;
    let (status, body) = nmouse.switch(&changes, None).await;
    assert_eq!(status, NO_CONTENT, "{body}");
    nmouse.wait_for_route(second.receiver, "connected").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn devices_that_do_not_switch_are_noticed() {
    let (_registry, first, second, nmouse) = two_devices().await;
    second.state.behaviour.lock().unwrap().is_forgetful = true;
    let changes = [
        (first.receiver, Some(first.sender)),
        (second.receiver, Some(first.sender)),
    ];
    let (status, body) = nmouse.switch(&changes, None).await;
    assert_eq!(status, NO_CONTENT, "{body}");
    nmouse.wait_for_route(first.receiver, "connected").await;
    let route = nmouse.wait_for_route(second.receiver, "failed").await;
    assert!(route["error"].as_str().unwrap().contains("clock"));
    assert!(second.state.scheduled.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn inactive_senders_are_only_enabled_for_a_switch_if_wanted() {
    let (_registry, first, second, nmouse) = two_devices().await;
    first.activate(first.sender, json!({ "master_enable": false }));
    let key = format!("state/senders/{}", first.sender);
    nmouse
        .wait_for(&key, |s| s.unwrap()["active"] == false)
        .await;
    let changes = [(second.receiver, Some(first.sender))];
    let (status, body) = nmouse.switch(&changes, None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "sender_inactive");
    let request = json!({
        "changes": [{ "receiverId": second.receiver, "senderId": first.sender }],
        "enableSenders": true
    });
    let request = nmouse.http.post(nmouse.url("switches")).json(&request);
    let (status, body) = nmouse.send(request).await;
    assert_eq!(status, NO_CONTENT, "{body}");
    nmouse.wait_for_route(second.receiver, "connected").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn scheduled_changes_can_be_cancelled_and_survive_a_restart() {
    let (registry, first, second, nmouse) = two_devices().await;
    let changes = [
        (first.receiver, Some(first.sender)),
        (second.receiver, None),
    ];
    let cancel = async |nmouse: &Nmouse, id: Uuid| {
        let url = nmouse.url(&format!("switches/{id}"));
        nmouse.send(nmouse.http.delete(url)).await.0
    };
    let (status, _) = nmouse.switch(&[], None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let past = in_millis(Duration::ZERO) - 1000;
    let (status, _) = nmouse.switch(&changes, Some(past)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // the devices have already accepted it
    let soon = in_millis(Duration::from_secs(5));
    nmouse.switch(&changes, Some(soon)).await;
    let (id, _) = wait_for_switch(&nmouse, "scheduled").await;
    assert_eq!(first.state.scheduled.lock().unwrap().len(), 1);
    assert_eq!(cancel(&nmouse, id).await, NO_CONTENT);
    assert!(first.state.scheduled.lock().unwrap().is_empty());
    assert!(second.state.scheduled.lock().unwrap().is_empty());
    wait_for_no_switch(&nmouse).await;
    assert_eq!(cancel(&nmouse, id).await, StatusCode::NOT_FOUND);

    // devices don't know about it yet
    let requests = first.patches().len();
    let later = in_millis(Duration::from_secs(3600));
    let (status, _) = nmouse.switch(&changes, Some(later)).await;
    assert_eq!(status, NO_CONTENT);
    let (id, before) = wait_for_switch(&nmouse, "waiting").await;
    let nmouse = Nmouse::start_in(&registry, nmouse.stop().await).await;
    assert_eq!(wait_for_switch(&nmouse, "waiting").await, (id, before));
    assert_eq!(cancel(&nmouse, id).await, NO_CONTENT);
    assert_eq!(first.patches().len(), requests);

    // missed while not running
    nmouse.wait_for_device(&first).await;
    nmouse.wait_for_device(&second).await;
    let missed = in_millis(Duration::from_secs(12));
    let (status, _) = nmouse.switch(&changes, Some(missed)).await;
    assert_eq!(status, NO_CONTENT);
    let data_dir = nmouse.stop().await;
    sleep(Duration::from_secs(12)).await;
    let nmouse = Nmouse::start_in(&registry, data_dir).await;
    let (id, switch) = wait_for_switch(&nmouse, "failed").await;
    assert!(switch["error"].as_str().unwrap().contains("not running"));
    assert_eq!(cancel(&nmouse, id).await, NO_CONTENT);
    let nmouse = Nmouse::start_in(&registry, nmouse.stop().await).await;
    wait_for_no_switch(&nmouse).await;
}

async fn save_preset(nmouse: &Nmouse, name: &str) -> (Uuid, String) {
    let request = nmouse.http.post(nmouse.url("presets"));
    let (status, body) = nmouse.send(request.json(&json!({ "name": name }))).await;
    assert_eq!(status, NO_CONTENT, "{body}");
    for _ in 0..50 {
        if let Some(id) = nmouse.preset(name) {
            return (id, format!("state/presets/{id}"));
        }
        sleep(Duration::from_millis(100)).await;
    }
    panic!("the preset was not saved");
}

/// Everything that a preset shows as different, as a request to change it.
fn recall(preset: &Value) -> Value {
    json!({
        "changes": preset["connectionDifferences"],
        "mappings": preset["mappingDifferences"],
        "name": preset["name"]
    })
}

fn is_current(preset: Option<&Value>) -> bool {
    preset.is_some_and(|p| {
        p["connectionDifferences"] == json!([]) && p["mappingDifferences"] == json!([])
    })
}

fn has_differences(connections: usize, mappings: usize) -> impl Fn(Option<&Value>) -> bool {
    move |preset| {
        preset.is_some_and(|p| {
            p["connectionDifferences"].as_array().unwrap().len() == connections
                && p["mappingDifferences"].as_array().unwrap().len() == mappings
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn presets_are_saved_and_recalled() {
    let (registry, first, second, nmouse) = two_devices().await;
    first.add_mapping(4);
    first.map("speakers", 0, "rx", 1);
    let mapping_key = format!("state/mappings/{}", first.device);
    nmouse
        .wait_for(&mapping_key, |m| {
            output(m, "speakers").is_some_and(|o| o["map"][0]["channel"] == 1)
        })
        .await;
    nmouse.connect(second.sender, first.receiver, None).await;
    nmouse.wait_for_route(first.receiver, "connected").await;
    let (_, key) = save_preset(&nmouse, "Show").await;
    let preset = nmouse.wait_for(&key, is_current).await.unwrap();
    assert_eq!(
        (&preset["receivers"], &preset["mappings"]),
        (&json!(2), &json!(1))
    );

    // another connection, a new one and another mapping
    let changes = [
        (first.receiver, Some(first.sender)),
        (second.receiver, Some(first.sender)),
    ];
    nmouse.switch(&changes, None).await;
    first.map("speakers", 0, "rx", 0);
    first.map("speakers", 1, "rx", 1);
    let preset = nmouse.wait_for(&key, has_differences(2, 1)).await.unwrap();
    assert_eq!(preset["skipped"], json!([]));
    let expected = json!([
        { "receiverId": first.receiver, "senderId": second.sender },
        { "receiverId": second.receiver, "senderId": null }
    ]);
    for difference in expected.as_array().unwrap() {
        let differences = preset["connectionDifferences"].as_array().unwrap();
        assert!(differences.contains(difference), "{preset}");
    }
    assert_eq!(
        preset["mappingDifferences"],
        json!([{ "deviceId": first.device, "changes": [
            { "output": "speakers", "channel": 0, "source": { "input": "rx", "channel": 1 } },
            { "output": "speakers", "channel": 1, "source": null }
        ] }])
    );

    // it survives a restart
    let nmouse = Nmouse::start_in(&registry, nmouse.stop().await).await;
    let preset = nmouse.wait_for(&key, has_differences(2, 1)).await.unwrap();
    let request = nmouse.http.post(nmouse.url("switches"));
    let (status, body) = nmouse.send(request.json(&recall(&preset))).await;
    assert_eq!(status, NO_CONTENT, "{body}");
    nmouse.wait_for(&key, is_current).await;

    // later on
    first.map("speakers", 1, "rx", 1);
    let preset = nmouse.wait_for(&key, has_differences(0, 1)).await.unwrap();
    let mut request = recall(&preset);
    request["at"] = json!(in_millis(Duration::from_secs(2)));
    let post = nmouse.http.post(nmouse.url("switches"));
    let (status, body) = nmouse.send(post.json(&request)).await;
    assert_eq!(status, NO_CONTENT, "{body}");
    let (_, switch) = wait_for_switch(&nmouse, "waiting").await;
    assert_eq!(switch["name"], "Show");
    assert_eq!(switch["mappings"], json!([first.device]));
    nmouse.wait_for(&key, is_current).await;
    wait_for_no_switch(&nmouse).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn presets_are_managed() {
    let (_registry, first, second, nmouse) = two_devices().await;
    nmouse.connect(first.sender, first.receiver, None).await;
    nmouse.wait_for_route(first.receiver, "connected").await;
    let (id, key) = save_preset(&nmouse, " Show ").await;
    let url = nmouse.url(&format!("presets/{id}"));
    let invalid = StatusCode::UNPROCESSABLE_ENTITY;
    for (name, devices) in [
        ("Show", None),
        (" ", None),
        ("None", Some(Vec::<Uuid>::new())),
    ] {
        let mut body = json!({ "name": name });
        if let Some(devices) = devices {
            body["deviceIds"] = json!(devices);
        }
        let request = nmouse.http.post(nmouse.url("presets")).json(&body);
        assert_eq!(nmouse.send(request).await.0, invalid, "{name}");
    }

    // only of some devices, which stays so when overwriting it
    let body = json!({ "name": "Part", "deviceIds": [second.device] });
    let request = nmouse.http.post(nmouse.url("presets")).json(&body);
    assert_eq!(nmouse.send(request).await.0, NO_CONTENT);
    let request = nmouse.http.patch(&url).json(&json!({ "name": "Part" }));
    assert_eq!(nmouse.send(request).await.0, invalid);
    let request = nmouse.http.patch(&url).json(&json!({ "name": "Concert" }));
    assert_eq!(nmouse.send(request).await.0, NO_CONTENT);
    nmouse
        .wait_for(&key, |p| p.is_some_and(|p| p["name"] == "Concert"))
        .await;
    let part = nmouse.preset("Part").unwrap();
    nmouse.connect(first.sender, second.receiver, None).await;
    nmouse.wait_for_route(second.receiver, "connected").await;
    let part_key = format!("state/presets/{part}");
    nmouse.wait_for(&part_key, has_differences(1, 0)).await;
    let overwrite = nmouse.url(&format!("presets/{part}/overwrite"));
    assert_eq!(nmouse.send(nmouse.http.post(overwrite)).await.0, NO_CONTENT);
    let preset = nmouse.wait_for(&part_key, is_current).await.unwrap();
    assert_eq!(preset["receivers"], 1);

    assert_eq!(nmouse.send(nmouse.http.delete(&url)).await.0, NO_CONTENT);
    nmouse.wait_for(&key, |p| p.is_none()).await;
    let (status, _) = nmouse.send(nmouse.http.delete(&url)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_can_not_be_recalled_is_left_alone() {
    let (registry, first, second, nmouse) = two_devices().await;
    nmouse.connect(second.sender, first.receiver, None).await;
    nmouse.wait_for_route(first.receiver, "connected").await;
    second.activate(second.receiver, json!({ "master_enable": true }));
    nmouse.wait_for_route(second.receiver, "external").await;
    let (_, key) = save_preset(&nmouse, "Show").await;
    let skips = |count: usize, reason: &'static str| {
        move |preset: Option<&Value>| {
            is_current(preset)
                && preset.is_some_and(|p| {
                    let skipped = p["skipped"].as_array().unwrap();
                    skipped.len() == count
                        && skipped
                            .iter()
                            .any(|s| s["reason"].as_str().unwrap().contains(reason))
                })
        }
    };
    let preset = nmouse.wait_for(&key, skips(1, "received something")).await;
    assert_eq!(preset.unwrap()["skipped"][0]["name"], "in @ second");

    // the other one now receives something that couldn't be restored
    let nothing = json!({ "sender_id": null });
    first.activate(first.receiver, nothing);
    nmouse.wait_for(&key, skips(2, "receives something")).await;
    first.activate(
        first.receiver,
        json!({ "master_enable": false, "sender_id": null }),
    );
    nmouse.wait_for(&key, has_differences(1, 0)).await;
    registry.remove("senders", second.sender);
    nmouse
        .wait_for(&key, skips(2, "out @ second is not available"))
        .await;
    registry.remove("receivers", first.receiver);
    nmouse.wait_for(&key, skips(2, "It is not available")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn partial_changes_are_reported() {
    let (_registry, first, second, nmouse) = two_devices().await;
    first.add_mapping(4);
    let key = format!("state/mappings/{}", first.device);
    nmouse
        .wait_for(&key, |m| output(m, "speakers").is_some())
        .await;
    let post = async |body: Value| {
        nmouse
            .send(nmouse.http.post(nmouse.url("switches")).json(&body))
            .await
    };
    let mapping = |input: &str| {
        json!([{ "deviceId": first.device, "changes": [
            { "output": "speakers", "channel": 0, "source": { "input": input, "channel": 0 } }
        ] }])
    };

    // no mapping without the connections
    second.state.behaviour.lock().unwrap().error = Some("Broken".into());
    let both = json!([
        { "receiverId": first.receiver, "senderId": first.sender },
        { "receiverId": second.receiver, "senderId": first.sender }
    ]);
    let before = first.patches().len();
    let (_, body) = post(json!({ "changes": both, "mappings": mapping("rx") })).await;
    assert_eq!(body["code"], "switch");
    assert_eq!(first.patches().len(), before);

    // one by one, what works is changed
    let request = json!({ "changes": both, "mappings": mapping("rx"), "oneByOne": true });
    let (_, body) = post(request).await;
    assert_eq!(body["code"], "incomplete");
    let message = body["message"].as_str().unwrap();
    assert!(message.contains("in @ second") && message.contains("Broken"));
    assert!(!message.contains("in @ first"), "{message}");
    nmouse.wait_for_route(first.receiver, "connected").await;
    assert!(requested_times(&first).is_empty());
    nmouse
        .wait_for(&key, |m| {
            output(m, "speakers").is_some_and(|o| o["map"][0]["input"] == "rx")
        })
        .await;

    // the connections are kept if a mapping fails
    let disconnect = json!([{ "receiverId": first.receiver, "senderId": null }]);
    let request = json!({
        "changes": disconnect, "mappings": mapping("nothing"),
        "at": in_millis(Duration::from_secs(3))
    });
    assert_eq!(post(request).await.0, NO_CONTENT);
    let (id, switch) = wait_for_switch(&nmouse, "incomplete").await;
    let error = switch["error"].as_str().unwrap();
    assert!(error.contains("Channel mapping of first"), "{error}");
    let route = format!("state/routes/{}", first.receiver);
    nmouse.wait_for(&route, |r| r.is_none()).await;
    let url = nmouse.url(&format!("switches/{id}"));
    assert_eq!(nmouse.send(nmouse.http.delete(url)).await.0, NO_CONTENT);
    wait_for_no_switch(&nmouse).await;
}
