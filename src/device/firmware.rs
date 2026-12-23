//! The ring firmware's own gesture code, as an [`Engine`].
//!
//! The C code keeps its state in globals, so one device at a time can use it:
//! [`FirmwareEngine::claim`] says no while another one does.

use std::sync::atomic::{AtomicBool, Ordering};

use gestura_protocol::{DeviceEvent, RingConfig, decode_event_envelope};

use super::engine::{Engine, Motion, Recognized, Touch, TouchCode};
use crate::device_core::{DeviceCore, TOUCH_NONE, TOUCH_SWIPE_LEFT, TOUCH_SWIPE_RIGHT, TOUCH_TAP};

static IN_USE: AtomicBool = AtomicBool::new(false);

pub struct FirmwareEngine {
    core: &'static DeviceCore,
}

impl FirmwareEngine {
    pub fn claim() -> Option<Self> {
        if IN_USE.swap(true, Ordering::AcqRel) {
            return None;
        }
        let core = DeviceCore::global();
        core.restart();
        Some(Self { core })
    }

    fn collect(&self, wire: Vec<String>) -> Vec<Recognized> {
        wire.into_iter()
            .filter_map(|json| {
                let bytes = json.into_bytes();
                match decode_event_envelope(&bytes)?.payload {
                    DeviceEvent::Gesture(event) => Some(Recognized {
                        event,
                        wire: Some(bytes),
                    }),
                    _ => None,
                }
            })
            .collect()
    }
}

impl Drop for FirmwareEngine {
    fn drop(&mut self) {
        IN_USE.store(false, Ordering::Release);
    }
}

impl Engine for FirmwareEngine {
    fn name(&self) -> String {
        self.core.version()
    }

    fn configure(&mut self, config: RingConfig) {
        self.core.write_config(&config.to_bytes());
    }

    fn motion(&mut self, now_ms: u64, motion: Motion) -> Vec<Recognized> {
        self.collect(
            self.core
                .feed_motion(now_ms as i64, motion.accel_mg, motion.gyro_mdps),
        )
    }

    fn touch(&mut self, now_ms: u64, touch: Touch) -> Vec<Recognized> {
        let code = match touch.code {
            TouchCode::None => TOUCH_NONE,
            TouchCode::Tap => TOUCH_TAP,
            TouchCode::SwipeLeft => TOUCH_SWIPE_LEFT,
            TouchCode::SwipeRight => TOUCH_SWIPE_RIGHT,
        };
        self.collect(
            self.core
                .feed_touch(now_ms as i64, touch.touched, touch.position, code),
        )
    }

    /// The ring has no encoder.
    fn turn(&mut self, _now_ms: u64, _steps: i32) -> Vec<Recognized> {
        Vec::new()
    }

    fn tick(&mut self, _now_ms: u64) -> Vec<Recognized> {
        Vec::new()
    }
}
