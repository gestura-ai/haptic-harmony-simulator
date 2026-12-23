//! Reading a haptic command the way a small device does: by the keys it
//! needs, ignoring the rest, so newer hosts keep working.

use base64::Engine as _;
use gestura_device::profile::{Haptics, Pattern};
use serde_json::Value;

/// What the ring firmware answers with today.
pub const NOT_BONDED: &str = "not bonded";
pub const NOT_A_HAPTIC: &str = "payload did not decode as a haptic command";
pub const WAVEFORM_TOO_LARGE: &str = "waveform too large";
/// PROPOSED reasons, not ratified. Hosts show or log them; none match on
/// them.
pub const PATTERN_NOT_SUPPORTED: &str = "pattern not supported";
pub const BATTERY_TOO_LOW: &str = "battery too low for haptics";
pub const TOO_COLD: &str = "too cold for haptics";

/// The longest command a device takes, in pieces or whole.
pub const MAX_COMMAND: usize = 3072;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub sequence: u64,
    pub pattern: Pattern,
    pub duration_ms: u32,
    /// Waveforms only.
    pub samples: Vec<i16>,
}

/// Refused, with the sequence number when it could be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub sequence: u64,
    pub reason: &'static str,
}

pub fn decode(bytes: &[u8], haptics: &Haptics) -> Result<Command, Refused> {
    if bytes.first() != Some(&b'{') {
        return decode_binary(bytes, haptics);
    }
    let refuse = |sequence, reason| Err(Refused { sequence, reason });
    let Ok(json) = serde_json::from_slice::<Value>(bytes) else {
        return refuse(0, NOT_A_HAPTIC);
    };
    let sequence = json["sequence"].as_u64().unwrap_or(0);
    let kind = &json["payload"]["command_kind"];
    let Some(pattern) = find_pattern(&json).filter(|_| kind.is_null() || kind == "haptic") else {
        return refuse(sequence, NOT_A_HAPTIC);
    };
    let name = match pattern["pattern_kind"].as_str().unwrap_or_default() {
        "confirm" | "success" => Pattern::Confirm,
        "error" => Pattern::Error,
        "tick" | "notify" => Pattern::Tick,
        "double_tick" => Pattern::DoubleTick,
        "custom" => Pattern::Custom,
        "waveform" => Pattern::Waveform,
        _ => return refuse(sequence, NOT_A_HAPTIC),
    };
    if !haptics.patterns.contains(&name) {
        return refuse(sequence, PATTERN_NOT_SUPPORTED);
    }
    let Some(limits) = haptics
        .waveform
        .as_ref()
        .filter(|_| name == Pattern::Waveform)
    else {
        return Ok(Command {
            sequence,
            pattern: name,
            duration_ms: haptics.pattern_ms.get(&name).copied().unwrap_or(0),
            samples: Vec::new(),
        });
    };
    let rate = pattern["sample_rate_hz"]
        .as_u64()
        .unwrap_or(limits.default_rate_hz.into());
    let data = pattern["data"]
        .as_str()
        .and_then(|d| base64::engine::general_purpose::STANDARD.decode(d).ok());
    let Some(data) = data.filter(|d| !d.is_empty() && d.len() % 2 == 0 && rate > 0) else {
        return refuse(sequence, NOT_A_HAPTIC);
    };
    let samples: Vec<i16> = data
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect();
    if samples.len() > limits.max_samples as usize {
        return refuse(sequence, WAVEFORM_TOO_LARGE);
    }
    Ok(Command {
        sequence,
        pattern: name,
        duration_ms: (samples.len() as u64 * 1000).div_ceil(rate) as u32,
        samples,
    })
}

/// The first object with a `pattern_kind`, wherever a host version put it.
fn find_pattern(json: &Value) -> Option<&Value> {
    match json {
        Value::Object(map) if map.contains_key("pattern_kind") => Some(json),
        Value::Object(map) => map.values().find_map(find_pattern),
        _ => None,
    }
}

/// The six bytes that came before JSON: version, command, sequence.
fn decode_binary(bytes: &[u8], haptics: &Haptics) -> Result<Command, Refused> {
    let refused = |reason| Refused {
        sequence: 0,
        reason,
    };
    let &[_version, command, a, b, c, d] = bytes else {
        return Err(refused(NOT_A_HAPTIC));
    };
    let pattern = match command {
        0 => Pattern::Confirm,
        1 => Pattern::Error,
        2 => Pattern::Tick,
        3 => Pattern::DoubleTick,
        _ => return Err(refused(NOT_A_HAPTIC)),
    };
    if !haptics.patterns.contains(&pattern) {
        return Err(refused(PATTERN_NOT_SUPPORTED));
    }
    Ok(Command {
        sequence: u32::from_le_bytes([a, b, c, d]).into(),
        pattern,
        duration_ms: haptics.pattern_ms.get(&pattern).copied().unwrap_or(0),
        samples: Vec::new(),
    })
}
