//! Reading a haptic command the way a small device does: by the keys it
//! needs, ignoring the rest, so newer hosts keep working.

use base64::Engine as _;
use gestura_device::profile::{Haptics, Pattern};
use serde_json::Value;

/// What the ring firmware answers with today.
pub const NOT_BONDED: &str = "not bonded";
pub const NOT_A_HAPTIC: &str = "payload did not decode as a haptic command";
pub const WAVEFORM_TOO_LARGE: &str = "waveform too large";
pub const BATTERY_TOO_LOW: &str = "battery too low for haptics";
pub const TOO_COLD: &str = "too cold for haptics";
pub const NOT_PLAYABLE: &str = "waveform not playable";
pub const ANOTHER_WAITING: &str = "another waveform is waiting";
/// For devices with fewer patterns than the ring.
pub const PATTERN_NOT_SUPPORTED: &str = "pattern not supported";

/// The longest command a device takes, all pieces together.
pub const MAX_COMMAND: usize = 3072;
/// A piece later than this after the one before starts a new command.
pub const JOIN_MS: u64 = 2000;

/// A command on its way in, in pieces.
#[derive(Debug, Default)]
pub struct Pieces {
    bytes: Vec<u8>,
    /// Where the current write began, for one that comes in parts itself.
    base: usize,
    at_ms: u64,
}

/// What a piece did.
#[derive(Debug, PartialEq, Eq)]
pub enum Joined {
    Incomplete,
    Whole(Vec<u8>),
    /// Over [`MAX_COMMAND`].
    TooLong,
    /// Doesn't follow on from the part before.
    OutOfOrder,
}

impl Pieces {
    /// Adds one write, or one part of it at `offset`.
    pub fn add(&mut self, now_ms: u64, offset: usize, part: &[u8]) -> Joined {
        if offset == 0 {
            if now_ms - self.at_ms > JOIN_MS || starts_command(part) {
                self.bytes.clear();
            }
            self.base = self.bytes.len();
        } else if self.base + offset != self.bytes.len() {
            self.bytes.clear();
            return Joined::OutOfOrder;
        }
        if self.bytes.len() + part.len() > MAX_COMMAND {
            self.bytes.clear();
            return Joined::TooLong;
        }
        self.bytes.extend_from_slice(part);
        self.at_ms = now_ms;
        if self.bytes.first() == Some(&b'{') {
            let Some(end) = json_end(&self.bytes) else {
                return Joined::Incomplete;
            };
            self.bytes.truncate(end);
        }
        Joined::Whole(std::mem::take(&mut self.bytes))
    }
}

/// Whether a write is the beginning of a command, not the rest of the last.
fn starts_command(bytes: &[u8]) -> bool {
    match bytes.first() {
        // The six-byte form from before JSON.
        None | Some(0..0x20) => true,
        Some(b'{') => {
            bytes.starts_with(b"{\"protocol_version\"") || json_end(bytes) == Some(bytes.len())
        }
        _ => false,
    }
}

/// Just past the first complete JSON object. Braces in strings don't count.
fn json_end(bytes: &[u8]) -> Option<usize> {
    let (mut depth, mut in_string, mut escaped) = (0, false, false);
    for (i, byte) in bytes.iter().enumerate() {
        match byte {
            _ if escaped => escaped = false,
            b'\\' if in_string => escaped = true,
            b'"' => in_string = !in_string,
            b'{' if !in_string => depth += 1,
            b'}' if !in_string => {
                depth -= 1;
                if depth <= 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub sequence: u64,
    pub pattern: Pattern,
    pub duration_ms: u32,
    /// Waveforms only.
    pub samples: Vec<i16>,
    /// Within the device's limits on length and rate.
    pub playable: bool,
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
        "alert" => Pattern::Alert,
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
            playable: true,
        });
    };
    let rate = pattern["sample_rate_hz"]
        .as_u64()
        .filter(|&rate| rate > 0)
        .unwrap_or(limits.default_rate_hz.into());
    let data = pattern["data"]
        .as_str()
        .and_then(|d| base64::engine::general_purpose::STANDARD.decode(d).ok());
    let Some(data) = data.filter(|d| !d.is_empty() && d.len() % 2 == 0) else {
        return refuse(sequence, NOT_A_HAPTIC);
    };
    let samples: Vec<i16> = data
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect();
    if samples.len() > limits.max_samples as usize {
        return refuse(sequence, WAVEFORM_TOO_LARGE);
    }
    let length = samples.len() as u64 * 1000;
    Ok(Command {
        sequence,
        pattern: name,
        duration_ms: length.div_ceil(rate) as u32,
        playable: u32::try_from(rate).is_ok_and(|rate| limits.plays_at(rate))
            && limits
                .max_ms
                .is_none_or(|most| length <= u64::from(most) * rate),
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
        // 4 is a waveform, which needs samples.
        5 => Pattern::Alert,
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
        playable: true,
    })
}
