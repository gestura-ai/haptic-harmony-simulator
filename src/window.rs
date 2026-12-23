//! The desktop window. It shows the same page a browser gets from
//! [`server`](crate::device::server), and sends the same requests.

use anyhow::Result;
use tauri::Emitter;
use tokio::sync::broadcast::error::RecvError;

use crate::device::control::{Request, Simulator};

#[tauri::command]
fn control(
    request: Request,
    simulator: tauri::State<'_, Simulator>,
) -> Result<serde_json::Value, String> {
    simulator.handle(request).map_err(|e| format!("{e:#}"))
}

/// Blocks until the window closes. Must run on the main thread.
pub fn run(simulator: Simulator) -> Result<()> {
    let mut events = simulator.host.events();
    let runtime = tokio::runtime::Handle::current();
    tauri::Builder::default()
        .manage(simulator)
        .setup(move |app| {
            let app = app.handle().clone();
            runtime.spawn(async move {
                loop {
                    match events.recv().await {
                        Ok(event) => {
                            if let Err(e) = app.emit("device", event) {
                                tracing::warn!("the window missed an event: {e}");
                            }
                        }
                        Err(RecvError::Lagged(_)) => {}
                        Err(RecvError::Closed) => return,
                    }
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![control])
        .run(tauri::generate_context!())?;
    Ok(())
}
