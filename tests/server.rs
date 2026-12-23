//! The simulator over WebSocket, as an app or a test script uses it.

use std::net::SocketAddr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures_util::{SinkExt, StreamExt};
use haptic_harmony_simulation::device::control::{DeviceSource, Simulator};
use haptic_harmony_simulation::device::server;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

async fn start(device: &str) -> (Simulator, SocketAddr) {
    let mut source = DeviceSource::open(device, &[]).unwrap();
    source.generic_engine = true;
    let simulator = Simulator::start(source).unwrap();
    let (ready, address) = tokio::sync::oneshot::channel();
    tokio::spawn(server::serve(simulator.clone(), 0, |a| {
        ready.send(a).unwrap();
    }));
    (simulator, address.await.unwrap())
}

async fn open(address: SocketAddr, path: &str) -> Socket {
    connect_async(format!("ws://{address}{path}"))
        .await
        .unwrap()
        .0
}

async fn hear(socket: &mut Socket) -> Value {
    let message = socket.next().await.unwrap().unwrap();
    serde_json::from_str(message.to_text().unwrap()).unwrap()
}

/// The next message that `wanted` picks.
async fn hear_until(socket: &mut Socket, wanted: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..50 {
        let message = hear(socket).await;
        if wanted(&message) {
            return message;
        }
    }
    panic!("never came");
}

async fn say(socket: &mut Socket, message: Value) {
    socket
        .send(Message::text(message.to_string()))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_host_reads_writes_and_hears_gestures() {
    let (_, address) = start("b1").await;
    let mut host = open(address, "/link").await;
    let hello = hear(&mut host).await;
    assert_eq!(hello["op"], "connected");
    assert_eq!(hello["mtu"], 498);
    let has = |name: &str| {
        let offered = hello["characteristics"].as_array().unwrap();
        offered.iter().any(|c| c["name"] == name)
    };
    assert!(has("raw_stream") && !has("descriptor"));
    assert_eq!(
        hello["characteristics"][0]["uuid"],
        "e3b742d4-51c9-4f0e-9d26-7a48c1f0b9bd"
    );

    say(
        &mut host,
        json!({ "op": "read", "id": 1, "characteristic": "model" }),
    )
    .await;
    let model = json!({ "op": "done", "id": 1, "value": BASE64.encode("Haptica B1") });
    assert_eq!(hear(&mut host).await, model);

    let too_long = BASE64.encode([0; 9]);
    say(
        &mut host,
        json!({ "op": "write", "id": 2, "characteristic": "config", "value": too_long }),
    )
    .await;
    let failed =
        json!({ "op": "failed", "id": 2, "code": 13, "error": "invalid_attribute_length" });
    assert_eq!(hear(&mut host).await, failed);

    say(&mut host, json!({ "op": "read" })).await;
    assert_eq!(hear(&mut host).await["op"], "invalid");

    say(
        &mut host,
        json!({ "op": "subscribe", "id": 3, "characteristic": "gesture_event" }),
    )
    .await;
    assert_eq!(hear(&mut host).await["op"], "done");
    let mut wearer = open(address, "/control").await;
    say(
        &mut wearer,
        json!({ "id": 1, "do": "gesture", "gesture": "hold" }),
    )
    .await;
    let answer = hear_until(&mut wearer, |m| m["id"] == 1).await;
    assert_eq!(answer["ok"]["made"], json!(["hold"]));
    let heard = hear(&mut host).await;
    assert_eq!(heard["characteristic"], "gesture_event");
    let bytes = BASE64.decode(heard["value"].as_str().unwrap()).unwrap();
    let envelope: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(envelope["protocol_version"], "0.3.0");
    assert_eq!(
        envelope["payload"]["event"]["gesture"]["gesture_kind"],
        "hold"
    );
}

#[tokio::test]
async fn a_second_host_is_told_why_not_and_a_place_frees_up() {
    let (simulator, address) = start("b1").await;
    let mut first = open(address, "/link").await;
    hear(&mut first).await;
    let mut second = open(address, "/link").await;
    let refused = hear(&mut second).await;
    assert_eq!(refused["op"], "refused");
    assert!(
        refused["reason"]
            .as_str()
            .unwrap()
            .contains("already connected")
    );
    first.close(None).await.unwrap();
    while simulator.status().hosts > 0 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        hear(&mut open(address, "/link").await).await["op"],
        "connected"
    );
}

#[tokio::test]
async fn the_wearers_side_answers_and_reports() {
    let (_, address) = start("desk_dial").await;
    let mut wearer = open(address, "/control").await;
    say(
        &mut wearer,
        json!({ "id": 1, "do": "turn", "control": "knob", "steps": -2 }),
    )
    .await;
    for _ in 0..2 {
        let event = hear_until(&mut wearer, |m| m["event"] == "gesture").await;
        assert_eq!(event["gesture"], "rotate_ccw");
    }
    for (request, problem) in [
        (
            json!({ "id": 2, "do": "turn", "control": "press", "steps": 1 }),
            "doesn't work that way",
        ),
        (
            json!({ "id": 2, "do": "press", "control": "nose" }),
            "no control \"nose\"",
        ),
        (
            json!({ "id": 2, "do": "gesture", "gesture": "swipe_left" }),
            "can't make a swipe_left",
        ),
        (json!({ "id": 2, "do": "dance" }), "unknown variant"),
        (
            json!({ "id": 2, "do": "option", "option": "size", "choice": "s" }),
            "no option \"size\"",
        ),
    ] {
        say(&mut wearer, request).await;
        let answer = hear_until(&mut wearer, |m| m["id"] == 2).await;
        let error = answer["error"].as_str().unwrap();
        assert!(error.contains(problem), "{error}");
    }
}

#[tokio::test]
async fn other_web_sites_cant_connect() {
    let (_, address) = start("b1").await;
    let url = format!("ws://{address}/control");
    let attempt = async |header: &str, value: &str| {
        let mut request = url.as_str().into_client_request().unwrap();
        let name: tokio_tungstenite::tungstenite::http::HeaderName = header.parse().unwrap();
        request.headers_mut().insert(name, value.parse().unwrap());
        match connect_async(request).await {
            Ok(_) => 101,
            Err(Error::Http(response)) => response.status().as_u16(),
            Err(e) => panic!("{e}"),
        }
    };
    assert_eq!(attempt("origin", "https://example.com").await, 403);
    assert_eq!(attempt("origin", "null").await, 403);
    // A site that points its own name at this computer.
    assert_eq!(attempt("host", "example.com").await, 403);
    assert_eq!(attempt("origin", &format!("http://{address}")).await, 101);
}

#[tokio::test]
async fn choosing_an_option_restarts_the_device_with_it() {
    let json = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/two-sizes.device.json"
    ))
    .unwrap();
    let simulator = Simulator::start(DeviceSource::from_json(json)).unwrap();
    let ask = |request: Value| simulator.handle(serde_json::from_value(request).unwrap());
    let capacity = || ask(json!({ "do": "profile" })).unwrap()["power"]["capacity_mah"].clone();
    assert_eq!(capacity(), 10.0);
    let link = simulator.host.link().unwrap();
    ask(json!({ "do": "option", "option": "size", "choice": "large" })).unwrap();
    assert_eq!(capacity(), 30.0);
    assert_eq!(simulator.status().hosts, 0, "the old connection is gone");
    drop(link);
    assert!(ask(json!({ "do": "option", "option": "size", "choice": "huge" })).is_err());
    assert_eq!(capacity(), 30.0, "a bad choice changes nothing");
}
