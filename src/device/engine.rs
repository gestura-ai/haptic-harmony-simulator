//! Turning sensor readings into gestures.
//!
//! [`GenericEngine`] works for any device file. A device with code of its own
//! can sit behind [`Engine`] instead.

use std::collections::BTreeMap;

use gestura_device::Gesture;
use gestura_device::profile::Recognizer;
use gestura_protocol::{RingConfig, SemanticGestureEvent};

/// One reading of the motion sensor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Motion {
    pub accel_mg: [i32; 3],
    pub gyro_mdps: [i32; 3],
}

impl Motion {
    /// Lying still.
    pub const REST: Self = Self {
        accel_mg: [0, 0, 1000],
        gyro_mdps: [0, 0, 0],
    };
}

/// What a touch controller works out by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchCode {
    None,
    Tap,
    SwipeLeft,
    SwipeRight,
}

/// One report from a touch control or a button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Touch {
    /// Index into the profile's controls.
    pub control: usize,
    pub touched: bool,
    pub position: u16,
    pub code: TouchCode,
    /// The control senses taps and holds, not only slides.
    pub taps: bool,
}

/// A gesture an engine found.
#[derive(Debug, Clone, PartialEq)]
pub struct Recognized {
    pub event: SemanticGestureEvent,
    /// The exact envelope, when the engine makes its own.
    pub wire: Option<Vec<u8>>,
}

pub trait Engine: Send {
    /// Shown to people, so they know whose code is running.
    fn name(&self) -> String;
    fn configure(&mut self, config: RingConfig);
    fn motion(&mut self, now_ms: u64, motion: Motion) -> Vec<Recognized>;
    fn touch(&mut self, now_ms: u64, touch: Touch) -> Vec<Recognized>;
    fn turn(&mut self, now_ms: u64, steps: i32) -> Vec<Recognized>;
    /// Time passed with no new reading.
    fn tick(&mut self, now_ms: u64) -> Vec<Recognized>;
}

/// The settings byte runs to 255, with 0x80 in the middle.
pub fn sensitivity_percent(config: RingConfig) -> u8 {
    (u16::from(config.sensitivity) * 100 / 255) as u8
}

/// The simulator can always tell, so it is always this sure.
const CONFIDENCE: f32 = 0.9;

#[derive(Debug, Clone, Copy)]
struct Press {
    since_ms: u64,
    had_gesture: bool,
}

/// Works from the thresholds in the device file. They are the simulator's own;
/// a real device decides for itself what is a gesture.
pub struct GenericEngine {
    thresholds: Recognizer,
    config: RingConfig,
    rotation: Option<(i32, u64)>,
    /// What is touched, by control.
    presses: BTreeMap<usize, Press>,
    /// A tap waiting to become a double tap, by control.
    waiting: Option<(usize, u64)>,
}

impl GenericEngine {
    pub fn new(thresholds: Recognizer) -> Self {
        Self {
            thresholds,
            config: RingConfig::default(),
            rotation: None,
            presses: BTreeMap::new(),
            waiting: None,
        }
    }

    fn enabled(&self, gesture: Gesture) -> bool {
        self.config.gesture_mask & gesture.mask_bit() != 0
    }

    fn found(&self, now_ms: u64, gesture: Gesture, held_ms: u64) -> Option<Recognized> {
        self.enabled(gesture).then(|| Recognized {
            event: SemanticGestureEvent {
                gesture: gesture.to_semantic(held_ms),
                confidence: CONFIDENCE,
                timestamp_ms: now_ms,
            },
            wire: None,
        })
    }

    fn tap(&mut self, now_ms: u64, control: usize) -> Option<Recognized> {
        let window = u64::from(self.thresholds.double_tap_ms);
        if window == 0 || !self.enabled(Gesture::DoubleTap) {
            return self.found(now_ms, Gesture::Tap, 0);
        }
        match self.waiting.take() {
            Some((waiting, since)) if waiting == control && now_ms - since <= window => {
                self.found(now_ms, Gesture::DoubleTap, 0)
            }
            // A tap on another control: the first one was a tap after all.
            earlier => {
                self.waiting = Some((control, now_ms));
                earlier.and_then(|_| self.found(now_ms, Gesture::Tap, 0))
            }
        }
    }
}

impl Engine for GenericEngine {
    fn name(&self) -> String {
        "generic".into()
    }

    fn configure(&mut self, config: RingConfig) {
        self.config = config;
    }

    fn motion(&mut self, now_ms: u64, motion: Motion) -> Vec<Recognized> {
        // The middle setting changes nothing, the lowest doubles the threshold.
        let threshold = i64::from(self.thresholds.rotate_mdps) * 256
            / (128 + i64::from(self.config.sensitivity));
        let rate = i64::from(motion.gyro_mdps[0]);
        let sign = if rate.abs() > threshold {
            rate.signum() as i32
        } else {
            0
        };
        let since = match self.rotation {
            Some((s, since)) if s == sign => since,
            _ => now_ms,
        };
        self.rotation = (sign != 0).then_some((sign, since));
        if sign == 0 || now_ms - since < u64::from(self.thresholds.rotate_min_ms) {
            return Vec::new();
        }
        self.rotation = None;
        let gesture = if sign > 0 {
            Gesture::RotateCw
        } else {
            Gesture::RotateCcw
        };
        self.found(now_ms, gesture, 0).into_iter().collect()
    }

    fn touch(&mut self, now_ms: u64, touch: Touch) -> Vec<Recognized> {
        let mut press = self.presses.remove(&touch.control).unwrap_or(Press {
            since_ms: now_ms,
            had_gesture: false,
        });
        let held_ms = now_ms - press.since_ms;
        let hold = !touch.touched
            && touch.taps
            && !press.had_gesture
            && held_ms >= u64::from(self.thresholds.hold_ms);
        if touch.touched {
            press.had_gesture |= touch.code != TouchCode::None;
            self.presses.insert(touch.control, press);
        }
        let found = match touch.code {
            TouchCode::None if hold => self.found(now_ms, Gesture::Hold, held_ms),
            TouchCode::None => None,
            TouchCode::Tap => self.tap(now_ms, touch.control),
            TouchCode::SwipeLeft => self.found(now_ms, Gesture::SwipeLeft, 0),
            TouchCode::SwipeRight => self.found(now_ms, Gesture::SwipeRight, 0),
        };
        found.into_iter().collect()
    }

    fn turn(&mut self, now_ms: u64, steps: i32) -> Vec<Recognized> {
        let gesture = if steps > 0 {
            Gesture::RotateCw
        } else {
            Gesture::RotateCcw
        };
        (0..steps.unsigned_abs())
            .filter_map(|_| self.found(now_ms, gesture, 0))
            .collect()
    }

    fn tick(&mut self, now_ms: u64) -> Vec<Recognized> {
        let window = u64::from(self.thresholds.double_tap_ms);
        let over = self.waiting.take_if(|(_, since)| now_ms - *since > window);
        over.and_then(|_| self.found(now_ms, Gesture::Tap, 0))
            .into_iter()
            .collect()
    }
}
