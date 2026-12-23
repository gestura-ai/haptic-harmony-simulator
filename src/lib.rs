//! Simulated Gestura hardware.
//!
//! [`device`] holds the simulator itself: any device described by a
//! `*.device.json` file, with its sensors, battery and haptics, reachable the
//! same way as the real thing.
//!
//! ```
//! use gestura_device::{DeviceSession, Gesture, ProfileRegistry};
//! use haptic_harmony_simulation::device::control::{DeviceSource, Simulator};
//! use std::sync::Arc;
//!
//! # #[tokio::main]
//! # async fn main() -> anyhow::Result<()> {
//! let simulator = Simulator::start(DeviceSource::open("b1", &[])?)?;
//! let link = Arc::new(simulator.host.link()?);
//! let session = DeviceSession::open(
//!     link,
//!     &ProfileRegistry::builtin(),
//!     Arc::new(|event| println!("{event:?}")),
//! )
//! .await?;
//! simulator.host.with(|ring| ring.perform(Gesture::Tap))?;
//! session.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! The other modules are stand-ins for the programs around a device: an MCP
//! server, the app's socket interface, a feedback loop.

pub mod connectivity;
pub mod device;
/// The ring firmware's actual gesture-engine/codec sources, embedded via FFI
/// (feature `device-core`, default on — see build.rs).
#[cfg(feature = "device-core")]
pub mod device_core;
pub mod emulator;
pub mod feedback;
pub mod mcp_mock;
pub mod protocol;
pub mod transport_adapters;
pub mod trust;

#[cfg(feature = "tauri-gui")]
pub mod window;

// Re-export commonly used types
pub use connectivity::*;
pub use emulator::HapticPattern as EmulatorHapticPattern;
pub use emulator::{
    EmulatorState, GestureConfig, GestureEmulator, GestureEvent, GestureType, HapticConfig,
    HapticEmulator, HapticEvent, InputEvent, RotateDirection, SlideDirection,
};
pub use feedback::*;
pub use mcp_mock::*;
pub use protocol::*;
pub use transport_adapters::*;
pub use trust::*;
