//! The wire types, from the `gestura-protocol` crate every Gestura program
//! shares, and conversions from this crate's own mock types.
//!
//! The types used to be copied here, and the copy fell behind.

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::emulator::{GestureEvent, GestureType, HapticPattern, RotateDirection, SlideDirection};

pub use gestura_protocol::{
    AckPayload, AckStatus, BatterySnapshot, DeviceCommand, DeviceEvent, DeviceStateSnapshot,
    HapticCommandPayload, ProtocolEnvelope, ProtocolMessageKind, SHARED_PROTOCOL_VERSION,
    SemanticGesture, SemanticGestureEvent, SemanticHapticPattern, SemanticRotateDirection,
    SemanticSlideDirection, SemanticSwipeDirection, command_envelope, current_timestamp_ms,
    ring_uuids,
};

/// An event envelope with a fresh id.
pub fn event_envelope<T>(sequence: u64, timestamp_ms: u64, payload: T) -> ProtocolEnvelope<T> {
    ProtocolEnvelope {
        protocol_version: SHARED_PROTOCOL_VERSION.to_string(),
        message_kind: ProtocolMessageKind::Event,
        message_id: uuid::Uuid::new_v4().to_string(),
        sequence,
        timestamp_ms,
        payload,
    }
}

impl From<&SlideDirection> for SemanticSlideDirection {
    fn from(value: &SlideDirection) -> Self {
        match value {
            SlideDirection::Up => Self::Up,
            SlideDirection::Down => Self::Down,
            SlideDirection::Left => Self::Left,
            SlideDirection::Right => Self::Right,
        }
    }
}

impl From<&GestureType> for SemanticGesture {
    fn from(value: &GestureType) -> Self {
        match value {
            GestureType::Tap => Self::Tap,
            GestureType::DoubleTap => Self::DoubleTap,
            GestureType::Hold { duration } => Self::Hold {
                duration_ms: duration.as_millis() as u64,
            },
            GestureType::Slide { direction } => Self::Slide {
                direction: direction.into(),
            },
            GestureType::Tilt { angle } => Self::Tilt {
                angle_degrees: *angle,
            },
            GestureType::Rotate { direction } => Self::Rotate {
                direction: match direction {
                    RotateDirection::Cw => SemanticRotateDirection::Cw,
                    RotateDirection::Ccw => SemanticRotateDirection::Ccw,
                },
            },
        }
    }
}

/// Converts a mock gesture into the wire form.
pub fn gesture_from_runtime(event: &GestureEvent) -> SemanticGestureEvent {
    SemanticGestureEvent {
        gesture: (&event.gesture_type).into(),
        confidence: event.confidence,
        timestamp_ms: event.timestamp.elapsed().as_millis() as u64,
    }
}

/// Converts a gesture name and its data into the wire form.
pub fn gesture_from_legacy_parts(
    gesture_type: &str,
    data: &Value,
    timestamp_ms: u64,
) -> Result<SemanticGestureEvent> {
    let normalized = gesture_type.to_ascii_lowercase();
    let gesture = match normalized.as_str() {
        "tap" => SemanticGesture::Tap,
        "double_tap" | "doubletap" => SemanticGesture::DoubleTap,
        "hold" => SemanticGesture::Hold {
            duration_ms: data
                .get("duration_ms")
                .and_then(Value::as_u64)
                .unwrap_or(500),
        },
        "slide" => {
            let direction = match data
                .get("direction")
                .and_then(Value::as_str)
                .unwrap_or("up")
                .to_ascii_lowercase()
                .as_str()
            {
                "up" => SemanticSlideDirection::Up,
                "down" => SemanticSlideDirection::Down,
                "left" => SemanticSlideDirection::Left,
                "right" => SemanticSlideDirection::Right,
                other => {
                    return Err(anyhow!("unsupported legacy slide direction: {other}"));
                }
            };

            SemanticGesture::Slide { direction }
        }
        "tilt" => SemanticGesture::Tilt {
            angle_degrees: data.get("angle").and_then(Value::as_f64).unwrap_or(0.0) as f32,
        },
        // Device-truth kinds: a missing direction is an error, never a
        // guess (a malformed payload must not become a user gesture).
        "swipe" => {
            let direction = match data
                .get("direction")
                .and_then(Value::as_str)
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("left") => SemanticSwipeDirection::Left,
                Some("right") => SemanticSwipeDirection::Right,
                Some(other) => return Err(anyhow!("unsupported swipe direction: {other}")),
                None => return Err(anyhow!("swipe gesture is missing its direction")),
            };
            SemanticGesture::Swipe { direction }
        }
        "rotate" => {
            let direction = match data
                .get("direction")
                .and_then(Value::as_str)
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("cw") => SemanticRotateDirection::Cw,
                Some("ccw") => SemanticRotateDirection::Ccw,
                Some(other) => return Err(anyhow!("unsupported rotate direction: {other}")),
                None => return Err(anyhow!("rotate gesture is missing its direction")),
            };
            SemanticGesture::Rotate { direction }
        }
        other => return Err(anyhow!("unsupported legacy gesture type: {other}")),
    };

    Ok(SemanticGestureEvent {
        gesture,
        confidence: data
            .get("confidence")
            .and_then(Value::as_f64)
            .unwrap_or(0.95) as f32,
        timestamp_ms,
    })
}

impl From<&HapticPattern> for SemanticHapticPattern {
    fn from(value: &HapticPattern) -> Self {
        match value {
            // The emulator's internal preset names predate the ratified
            // vocabulary; map them onto it at the protocol boundary.
            HapticPattern::Notify => Self::Tick,
            HapticPattern::Success => Self::Confirm,
            HapticPattern::Error => Self::Error,
            HapticPattern::DoubleTick => Self::DoubleTick,
            HapticPattern::Alert => Self::Alert,
            HapticPattern::Custom {
                intensity,
                duration,
            } => Self::Custom {
                intensity: *intensity,
                duration_ms: duration.as_millis() as u64,
            },
        }
    }
}

impl From<SemanticHapticPattern> for HapticPattern {
    fn from(value: SemanticHapticPattern) -> Self {
        match value {
            SemanticHapticPattern::Confirm => Self::Success,
            SemanticHapticPattern::Error => Self::Error,
            SemanticHapticPattern::Tick => Self::Notify,
            SemanticHapticPattern::DoubleTick => Self::DoubleTick,
            SemanticHapticPattern::Alert => Self::Alert,
            // The emulator cannot play raw samples; approximate the waveform
            // with a pulse of its true playback duration.
            SemanticHapticPattern::Waveform {
                data,
                sample_rate_hz,
                intensity,
            } => Self::Custom {
                intensity,
                duration: waveform_playback_duration(&data, sample_rate_hz),
            },
            SemanticHapticPattern::Custom {
                intensity,
                duration_ms,
            } => Self::Custom {
                intensity,
                duration: std::time::Duration::from_millis(duration_ms),
            },
        }
    }
}

/// How long a base64 buffer of 16-bit samples plays for. 100 ms when it
/// doesn't decode or the rate is zero.
pub fn waveform_playback_duration(data: &str, sample_rate_hz: u32) -> std::time::Duration {
    use base64::Engine as _;
    let samples = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_or(0, |bytes| bytes.len() as u64 / 2);
    if samples == 0 || sample_rate_hz == 0 {
        return std::time::Duration::from_millis(100);
    }
    std::time::Duration::from_millis(samples * 1000 / u64::from(sample_rate_hz))
}

/// Converts a pattern name, current or v0.1, into the wire form.
pub fn haptic_from_legacy_parts(
    pattern: &str,
    intensity: f32,
    duration_ms: u32,
) -> HapticCommandPayload {
    let pattern = match pattern.to_ascii_lowercase().as_str() {
        "confirm" | "success" => SemanticHapticPattern::Confirm,
        "error" => SemanticHapticPattern::Error,
        "tick" | "notify" => SemanticHapticPattern::Tick,
        "double_tick" | "doubletick" => SemanticHapticPattern::DoubleTick,
        "alert" => SemanticHapticPattern::Alert,
        _ => SemanticHapticPattern::Custom {
            intensity,
            duration_ms: duration_ms.into(),
        },
    };
    HapticCommandPayload { pattern }
}

/// One deterministic scenario step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeterministicScenarioStep {
    /// Delay after the prior step in milliseconds.
    pub delay_ms: u64,
    /// Event payload emitted at this step.
    pub payload: DeviceEvent,
}

/// A deterministic, transport-agnostic simulator scenario.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeterministicScenario {
    /// Human-readable scenario name.
    pub name: String,
    /// Ordered steps emitted by the scenario.
    pub steps: Vec<DeterministicScenarioStep>,
}

impl DeterministicScenario {
    /// Compiles the scenario into ordered protocol event envelopes.
    pub fn compile(&self) -> Vec<ProtocolEnvelope<DeviceEvent>> {
        let mut elapsed_ms = 0_u64;

        self.steps
            .iter()
            .enumerate()
            .map(|(index, step)| {
                elapsed_ms += step.delay_ms;
                event_envelope(index as u64 + 1, elapsed_ms, step.payload.clone())
            })
            .collect()
    }
}

/// Returns a representative deterministic ring interaction scenario.
pub fn demo_ring_interaction_scenario() -> DeterministicScenario {
    DeterministicScenario {
        name: "demo_ring_interaction".to_string(),
        steps: vec![
            DeterministicScenarioStep {
                delay_ms: 0,
                payload: DeviceEvent::Battery(BatterySnapshot {
                    level_percent: 85,
                    is_charging: false,
                    voltage: 4.11,
                    temperature_celsius: 25.0,
                    health: "Good".to_string(),
                    time_remaining_minutes: Some(170),
                }),
            },
            DeterministicScenarioStep {
                delay_ms: 75,
                payload: DeviceEvent::Gesture(SemanticGestureEvent {
                    gesture: SemanticGesture::Tap,
                    confidence: 0.98,
                    timestamp_ms: 75,
                }),
            },
            DeterministicScenarioStep {
                delay_ms: 125,
                payload: DeviceEvent::Gesture(SemanticGestureEvent {
                    gesture: SemanticGesture::Slide {
                        direction: SemanticSlideDirection::Up,
                    },
                    confidence: 0.93,
                    timestamp_ms: 200,
                }),
            },
        ],
    }
}
