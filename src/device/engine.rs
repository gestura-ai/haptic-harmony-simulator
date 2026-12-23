//! Turning sensor readings into gestures.
//!
//! Two engines sit behind [`Engine`]: [`GenericEngine`] works for any device
//! file, and `FirmwareEngine` (feature `device-core`) runs the
//! ring firmware's own code. Both take the same readings, so the same tests
//! run on both.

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

/// Confidence is a byte on the device; the wire carries it to three places.
fn confidence(byte: u32) -> f32 {
    // The firmware truncates (178/255 is sent as 0.698).
    (byte * 1000 / 255) as f32 / 1000.0
}

#[derive(Debug, Clone, Copy)]
struct Press {
    control: usize,
    since_ms: u64,
    had_gesture: bool,
    grip: bool,
}

/// Works from the thresholds in the device file. With the default ones it
/// matches the ring firmware on the firmware's own test cases.
pub struct GenericEngine {
    thresholds: Recognizer,
    config: RingConfig,
    last_z_mg: Option<i64>,
    motion_tap_ms: Option<u64>,
    /// The tail of a double tap's second knock, which is no new tap.
    settling_until_ms: u64,
    rotation: Option<(i32, u64)>,
    touch_tap_ms: Option<u64>,
    presses: Vec<Press>,
    /// A tap waiting to become a double tap, by control.
    waiting: Option<(usize, u64)>,
}

impl GenericEngine {
    pub fn new(thresholds: Recognizer) -> Self {
        Self {
            thresholds,
            config: RingConfig::default(),
            last_z_mg: None,
            motion_tap_ms: None,
            settling_until_ms: 0,
            rotation: None,
            touch_tap_ms: None,
            presses: Vec::new(),
            waiting: None,
        }
    }

    /// Sensitivity 0 needs one and a half times the movement, 255 half.
    fn scaled(&self, base: u32) -> i64 {
        i64::from(base) * (150 - i64::from(sensitivity_percent(self.config))) / 100
    }

    fn found(&self, now_ms: u64, gesture: Gesture, byte: u32, held_ms: u64) -> Option<Recognized> {
        (self.config.gesture_mask & gesture.mask_bit() != 0).then(|| Recognized {
            event: SemanticGestureEvent {
                gesture: gesture.to_semantic(held_ms),
                confidence: confidence(byte),
                timestamp_ms: now_ms,
            },
            wire: None,
        })
    }

    fn touch_tap(&mut self, now_ms: u64, control: usize) -> Option<Recognized> {
        self.touch_tap_ms = Some(now_ms);
        self.motion_tap_ms = None;
        let window = u64::from(self.thresholds.double_tap_ms);
        if window == 0 {
            return self.found(now_ms, Gesture::Tap, 204, 0);
        }
        match self.waiting.take() {
            Some((waiting, since)) if waiting == control && now_ms - since <= window => {
                self.found(now_ms, Gesture::DoubleTap, 204, 0)
            }
            // A tap on another control: the first one was a tap after all.
            Some(_) => {
                self.waiting = Some((control, now_ms));
                self.found(now_ms, Gesture::Tap, 204, 0)
            }
            None => {
                self.waiting = Some((control, now_ms));
                None
            }
        }
    }

    fn motion_tap(&mut self, now_ms: u64, motion: Motion) -> Vec<Recognized> {
        let mut out = Vec::new();
        let z = i64::from(motion.accel_mg[2]);
        let jerk = self.last_z_mg.replace(z).map_or(
            // The first reading has nothing to be compared with.
            0,
            |last| (z - last).abs(),
        );
        let window = u64::from(self.thresholds.motion_double_tap_ms);
        if jerk > self.scaled(self.thresholds.jerk_mg) && now_ms >= self.settling_until_ms {
            match self.motion_tap_ms.map(|since| now_ms - since) {
                Some(gap) if gap < window && gap > u64::from(self.thresholds.motion_quiet_ms) => {
                    self.motion_tap_ms = None;
                    self.settling_until_ms = now_ms + u64::from(self.thresholds.motion_quiet_ms);
                    out.extend(self.found(now_ms, Gesture::DoubleTap, 178, 0));
                }
                Some(gap) if gap <= window => {}
                _ => self.motion_tap_ms = Some(now_ms),
            }
        }
        out.extend(self.flush_motion_tap(now_ms));
        out
    }

    fn flush_motion_tap(&mut self, now_ms: u64) -> Option<Recognized> {
        let window = u64::from(self.thresholds.motion_double_tap_ms);
        let since = self.motion_tap_ms?;
        if now_ms - since <= window {
            return None;
        }
        self.motion_tap_ms = None;
        // One physical tap must not count twice: touch wins.
        let quiet = window + u64::from(self.thresholds.tap_arbitration_ms);
        if self.touch_tap_ms.is_some_and(|t| now_ms - t <= quiet) {
            return None;
        }
        self.found(now_ms, Gesture::Tap, 166, 0)
    }

    fn rotate(&mut self, now_ms: u64, motion: Motion) -> Option<Recognized> {
        let rate = i64::from(motion.gyro_mdps[0]);
        let threshold = self.scaled(self.thresholds.rotate_mdps);
        let sign = match rate {
            r if r > threshold => 1,
            r if r < -threshold => -1,
            _ => {
                self.rotation = None;
                return None;
            }
        };
        match self.rotation {
            Some((s, since)) if s == sign => {
                if now_ms - since < u64::from(self.thresholds.rotate_min_ms) {
                    return None;
                }
                self.rotation = None;
                let gesture = if sign > 0 {
                    Gesture::RotateCw
                } else {
                    Gesture::RotateCcw
                };
                self.found(now_ms, gesture, 153, 0)
            }
            _ => {
                self.rotation = Some((sign, now_ms));
                None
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
        let mut out = self.motion_tap(now_ms, motion);
        out.extend(self.rotate(now_ms, motion));
        out
    }

    fn touch(&mut self, now_ms: u64, touch: Touch) -> Vec<Recognized> {
        let index = self.presses.iter().position(|p| p.control == touch.control);
        let press = match index {
            Some(index) => self.presses.swap_remove(index),
            None => {
                // Two controls at once is a hand around something, not a
                // gesture.
                let grip = touch.touched && !self.presses.is_empty();
                for press in &mut self.presses {
                    press.grip |= grip;
                }
                Press {
                    control: touch.control,
                    since_ms: now_ms,
                    had_gesture: false,
                    grip,
                }
            }
        };
        let held_ms = now_ms - press.since_ms;
        if touch.touched {
            self.presses.push(Press {
                had_gesture: press.had_gesture || touch.code != TouchCode::None,
                ..press
            });
        }
        if press.grip {
            return Vec::new();
        }
        let long = held_ms >= u64::from(self.thresholds.hold_ms);
        let hold = !touch.touched && touch.taps && !press.had_gesture && long;
        let mut out = Vec::new();
        if hold {
            out.extend(self.found(now_ms, Gesture::Hold, 204, held_ms.min(65_535)));
        }
        out.extend(match touch.code {
            TouchCode::None => None,
            TouchCode::Tap => self.touch_tap(now_ms, touch.control),
            TouchCode::SwipeLeft => self.found(now_ms, Gesture::SwipeLeft, 217, 0),
            TouchCode::SwipeRight => self.found(now_ms, Gesture::SwipeRight, 217, 0),
        });
        out
    }

    fn turn(&mut self, now_ms: u64, steps: i32) -> Vec<Recognized> {
        let gesture = if steps > 0 {
            Gesture::RotateCw
        } else {
            Gesture::RotateCcw
        };
        (0..steps.unsigned_abs())
            .filter_map(|_| self.found(now_ms, gesture, 255, 0))
            .collect()
    }

    fn tick(&mut self, now_ms: u64) -> Vec<Recognized> {
        let mut out: Vec<_> = self.flush_motion_tap(now_ms).into_iter().collect();
        if let Some((_, since)) = self.waiting
            && now_ms - since > u64::from(self.thresholds.double_tap_ms)
        {
            self.waiting = None;
            out.extend(self.found(now_ms, Gesture::Tap, 204, 0));
        }
        out
    }
}
