//! The test cases shared with the ring firmware, run through a simulated ring
//! and, where it is compiled in, through the firmware's own code.

use gestura_device::conformance::{Case, RING_V0_3};
use gestura_device::registry::B1;
use gestura_device::{Characteristic, DeviceProfile};
use gestura_protocol::decode_event_envelope;
use haptic_harmony_simulation::device::SimDevice;

/// What a device answers to a scenario: acks and settings, without message ids.
fn answers(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let (kind, rest) = line.split_once(' ')?;
            match kind {
                "EVENT" | "ACK" => {
                    let envelope = decode_event_envelope(rest.as_bytes()).expect(rest);
                    Some(format!("{:?}", envelope.payload))
                }
                "CFGREAD" | "WROTE" => Some(line.to_string()),
                _ => None,
            }
        })
        .collect()
}

fn run(case: &Case) -> Vec<String> {
    let mut device = SimDevice::new(DeviceProfile::from_json(B1).unwrap());
    let host = device.connect(u16::MAX).unwrap();
    device
        .subscribe(host, Characteristic::StateSnapshot)
        .unwrap();
    let mut out = Vec::new();
    device.drain();
    for line in case.scenario.lines().filter(|l| !l.starts_with('#')) {
        let Some((kind, rest)) = line.split_once(' ') else {
            continue;
        };
        match kind {
            "T" => {
                let now: u64 = rest.parse().unwrap();
                device.advance(now.saturating_sub(device.now_ms()));
                device.drain();
            }
            "WRITE" => {
                let wrote = device.write(host, Characteristic::HapticCommand, rest.as_bytes());
                out.extend(device.drain().notifications.iter().map(|(_, _, bytes)| {
                    format!("{:?}", decode_event_envelope(bytes).unwrap().payload)
                }));
                let code = wrote.err().map_or(0, |e| e.code());
                out.push(format!("WROTE {code:02x}"));
            }
            "CFG" => {
                let bytes: Vec<u8> = rest
                    .split(' ')
                    .map(|b| u8::from_str_radix(b, 16).unwrap())
                    .collect();
                device.write(host, Characteristic::Config, &bytes).unwrap();
                let raw = device.read(host, Characteristic::Config).unwrap();
                let hex: Vec<_> = raw.iter().map(|b| format!("{b:02x}")).collect();
                out.push(format!("CFGREAD {} hid={}", hex.join(" "), raw[3]));
            }
            "HAPTIC" => {
                // Long enough for the last one to be over.
                device.advance(300);
                device.drain();
                // Whether the write itself succeeds is in the ack.
                for piece in rest.as_bytes().chunks(495) {
                    let _ = device.write(host, Characteristic::HapticCommand, piece);
                }
                out.extend(device.drain().notifications.iter().map(|(_, _, bytes)| {
                    format!("{:?}", decode_event_envelope(bytes).unwrap().payload)
                }));
            }
            other => panic!("{}: unknown line {other}", case.name),
        }
    }
    out
}

#[test]
fn the_simulator_answers_as_agreed() {
    for case in &RING_V0_3 {
        assert_eq!(run(case), answers(case.expected), "{}", case.name);
    }
}

#[cfg(feature = "device-core")]
#[test]
fn the_ring_firmware_answers_as_agreed() {
    use haptic_harmony_simulation::device_core::DeviceCore;

    let core = DeviceCore::global();
    // Its writes are joined in the Bluetooth code, which isn't in here.
    for case in RING_V0_3
        .iter()
        .filter(|c| !c.scenario.contains("\nWRITE "))
    {
        core.restart();
        let answered = core.replay_scenario(case.scenario).unwrap();
        assert_eq!(answers(&answered), answers(case.expected), "{}", case.name);
    }
}
