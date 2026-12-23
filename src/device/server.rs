//! The simulated device over WebSocket, on this computer only.
//!
//! - `/link`: one connected host per socket, speaking the same reads, writes
//!   and notifications as Bluetooth. This is how an app or the TypeScript SDK
//!   talks to the simulator with no radio.
//! - `/control`: the wearer's side ([`Request`]), and every event as it
//!   happens.
//! - `/`: the simulator's window, for a browser.
//!
//! Web pages from elsewhere are turned away: a browser lets any site open a
//! WebSocket to this computer, so the page's address is checked.

use std::net::{Ipv4Addr, SocketAddr};

use anyhow::{Context, Result};
use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Request as HttpRequest, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use gestura_device::{AttError, Characteristic};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::broadcast::error::RecvError;

use super::control::{Request, Simulator};
use super::host::write_any_length;

/// A host's request on `/link`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum LinkRequest {
    Read {
        id: u64,
        characteristic: Characteristic,
    },
    /// `value` is base64.
    Write {
        id: u64,
        characteristic: Characteristic,
        value: String,
    },
    Subscribe {
        id: u64,
        characteristic: Characteristic,
    },
    Unsubscribe {
        id: u64,
        characteristic: Characteristic,
    },
}

/// A characteristic, by the name used here and the UUID used on the air.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Offered {
    pub name: Characteristic,
    pub uuid: uuid::Uuid,
}

/// What the device sends on `/link`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum LinkMessage {
    /// First, once: what the device has.
    Connected {
        name: String,
        mtu: u16,
        characteristics: Vec<Offered>,
    },
    /// Instead of `connected`, when it won't take another host.
    Refused {
        reason: String,
    },
    Done {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
    },
    Failed {
        id: u64,
        code: u8,
        error: AttError,
    },
    Notify {
        characteristic: Characteristic,
        value: String,
    },
    /// The request made no sense; nothing was done.
    Invalid {
        reason: String,
    },
}

/// Serves until the listener fails. Port 0 picks a free one; `ready` gets the
/// address.
pub async fn serve(simulator: Simulator, port: u16, ready: impl FnOnce(SocketAddr)) -> Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .with_context(|| format!("can't listen on port {port}"))?;
    let address = listener.local_addr()?;
    let app = Router::new()
        .route(
            "/",
            get(|| page("text/html", include_str!("../../ui/src/index.html"))),
        )
        .route(
            "/app.js",
            get(|| page("text/javascript", include_str!("../../ui/src/app.js"))),
        )
        .route(
            "/styles.css",
            get(|| page("text/css", include_str!("../../ui/src/styles.css"))),
        )
        .route("/link", get(link))
        .route("/control", get(control))
        .layer(middleware::from_fn(
            move |request: HttpRequest, next: Next| async move {
                if is_local(request.headers(), address.port()) {
                    next.run(request).await
                } else {
                    (
                        StatusCode::FORBIDDEN,
                        "only this computer's own pages may connect",
                    )
                        .into_response()
                }
            },
        ))
        .with_state(simulator);
    ready(address);
    axum::serve(listener, app).await?;
    Ok(())
}

async fn page(kind: &'static str, body: &'static str) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, kind)], body)
}

/// The Host check stops a site that points its own name at this computer; the
/// Origin check stops every other site. Programs send no Origin.
fn is_local(headers: &HeaderMap, port: u16) -> bool {
    let ours = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    let host_ok = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .is_some_and(|h| ours.iter().any(|o| o == h));
    let origin_ok = headers.get(header::ORIGIN).is_none_or(|origin| {
        origin
            .to_str()
            .ok()
            .and_then(|o| o.strip_prefix("http://"))
            .is_some_and(|o| ours.iter().any(|our| our == o))
    });
    host_ok && origin_ok
}

async fn link(upgrade: WebSocketUpgrade, State(simulator): State<Simulator>) -> Response {
    upgrade.on_upgrade(|socket| run_link(socket, simulator))
}

async fn send<T: Serialize>(socket: &mut WebSocket, message: &T) -> bool {
    let text = serde_json::to_string(message).expect("messages are plain data");
    socket.send(Message::text(text)).await.is_ok()
}

async fn run_link(mut socket: WebSocket, simulator: Simulator) {
    let host = simulator.host;
    let (central, mut feed) = match host.attach(u16::MAX) {
        Ok(attached) => attached,
        Err(error) => {
            let reason = error.to_string();
            send(&mut socket, &LinkMessage::Refused { reason }).await;
            return;
        }
    };
    let hello = host.with(|device| LinkMessage::Connected {
        name: device.profile().name.clone(),
        mtu: device.mtu(central).unwrap_or(23),
        characteristics: Characteristic::ALL
            .into_iter()
            .filter(|c| device.has(*c))
            .map(|name| Offered {
                name,
                uuid: name.uuid(),
            })
            .collect(),
    });
    let mut open = send(&mut socket, &hello).await;
    while open {
        open = tokio::select! {
            heard = feed.recv() => match heard.flatten() {
                Some((characteristic, bytes)) => {
                    let value = BASE64.encode(bytes);
                    send(&mut socket, &LinkMessage::Notify { characteristic, value }).await
                }
                None => false,
            },
            asked = socket.recv() => match asked {
                Some(Ok(Message::Text(text))) => {
                    let answer = match serde_json::from_str(&text) {
                        Ok(request) => host.with(|device| answer(device, central, request)),
                        Err(e) => LinkMessage::Invalid { reason: e.to_string() },
                    };
                    send(&mut socket, &answer).await
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => false,
                Some(Ok(_)) => true,
            },
        };
    }
    host.with(|device| device.disconnect(central));
}

fn answer(device: &mut super::SimDevice, central: u32, request: LinkRequest) -> LinkMessage {
    let (id, result) = match request {
        LinkRequest::Read { id, characteristic } => {
            (id, device.read(central, characteristic).map(Some))
        }
        LinkRequest::Write {
            id,
            characteristic,
            value,
        } => match BASE64.decode(value) {
            Ok(bytes) => (
                id,
                write_any_length(device, central, characteristic, &bytes).map(|()| None),
            ),
            Err(_) => {
                return LinkMessage::Invalid {
                    reason: "value isn't base64".into(),
                };
            }
        },
        LinkRequest::Subscribe { id, characteristic } => {
            (id, device.subscribe(central, characteristic).map(|()| None))
        }
        LinkRequest::Unsubscribe { id, characteristic } => {
            device.unsubscribe(central, characteristic);
            (id, Ok(None))
        }
    };
    match result {
        Ok(value) => LinkMessage::Done {
            id,
            value: value.map(|v| BASE64.encode(v)),
        },
        Err(error) => LinkMessage::Failed {
            id,
            code: error.code(),
            error,
        },
    }
}

async fn control(upgrade: WebSocketUpgrade, State(simulator): State<Simulator>) -> Response {
    upgrade.on_upgrade(|socket| run_control(socket, simulator))
}

/// Requests are `{"id": 1, "do": "press", "control": "slider"}`; answers carry
/// the same `id` and `ok` or `error`. Events have an `event` and no `id`.
async fn run_control(mut socket: WebSocket, simulator: Simulator) {
    let mut events = simulator.host.events();
    let mut open = true;
    while open {
        open = tokio::select! {
            event = events.recv() => match event {
                Ok(event) => send(&mut socket, &event).await,
                // Too slow to keep up: carry on from here.
                Err(RecvError::Lagged(_)) => true,
                Err(RecvError::Closed) => false,
            },
            asked = socket.recv() => match asked {
                Some(Ok(Message::Text(text))) => {
                    send(&mut socket, &answer_control(&simulator, &text)).await
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => false,
                Some(Ok(_)) => true,
            },
        };
    }
}

fn answer_control(simulator: &Simulator, text: &str) -> serde_json::Value {
    let mut request: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
    let id = request
        .as_object_mut()
        .and_then(|o| o.remove("id"))
        .unwrap_or_default();
    let result = serde_json::from_value::<Request>(request)
        .map_err(anyhow::Error::from)
        .and_then(|r| simulator.handle(r));
    match result {
        Ok(ok) => serde_json::json!({ "id": id, "ok": ok }),
        Err(e) => serde_json::json!({ "id": id, "error": format!("{e:#}") }),
    }
}
