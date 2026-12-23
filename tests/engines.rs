//! The test cases shared with the ring firmware, run through the generic
//! engine and, where it is compiled in, through the firmware's own code.

use gestura_device::conformance::{Case, RING_PROPOSED, RING_V0_3};
use gestura_device::registry::B1;
use gestura_device::{Characteristic, DeviceProfile};
use gestura_protocol::{DeviceEvent, RingConfig, decode_event_envelope};
use haptic_harmony_simulation::device::SimDevice;
use haptic_harmony_simulation::device::engine::{
    Engine, GenericEngine, Motion, Recognized, Touch, TouchCode,
};

/// What a device answers to a scenario: gestures, acks and settings, without
/// message ids. Times only count for gestures.
fn answers(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let (kind, rest) = line.split_once(' ')?;
            match kind {
                "EVENT" | "ACK" => {
                    let envelope = decode_event_envelope(rest.as_bytes()).expect(rest);
                    Some(format!("{:?}", envelope.payload))
                }
                "CFGREAD" => Some(line.to_string()),
                _ => None,
            }
        })
        .collect()
}

/// Runs a scenario: readings through the engine, settings and haptics through
/// a whole device.
fn run(case: &Case, mut engine: impl Engine) -> Vec<String> {
    let mut device = SimDevice::new(DeviceProfile::from_json(B1).unwrap());
    let host = device.connect(u16::MAX).unwrap();
    device
        .subscribe(host, Characteristic::StateSnapshot)
        .unwrap();
    let mut out = Vec::new();
    let mut now = 0;
    let note = |out: &mut Vec<String>, found: Vec<Recognized>| {
        out.extend(
            found
                .into_iter()
                .map(|r| format!("{:?}", DeviceEvent::Gesture(r.event))),
        );
    };
    for line in case.scenario.lines().filter(|l| !l.starts_with('#')) {
        let Some((kind, rest)) = line.split_once(' ') else {
            continue;
        };
        let v: Vec<i32> = rest.split(' ').map_while(|w| w.parse().ok()).collect();
        match kind {
            "T" => now = v[0] as u64,
            "IMU" => {
                let motion = Motion {
                    accel_mg: [v[0], v[1], v[2]],
                    gyro_mdps: [v[3], v[4], v[5]],
                };
                note(&mut out, engine.motion(now, motion));
            }
            "TOUCH" => {
                let touch = Touch {
                    control: 0,
                    touched: v[0] != 0,
                    position: v[1] as u16,
                    code: match v[2] {
                        0 => TouchCode::None,
                        1 => TouchCode::Tap,
                        2 => TouchCode::SwipeLeft,
                        3 => TouchCode::SwipeRight,
                        other => panic!("touch code {other}"),
                    },
                    taps: true,
                };
                note(&mut out, engine.touch(now, touch));
            }
            "CFG" => {
                let bytes: Vec<u8> = rest
                    .split(' ')
                    .map(|b| u8::from_str_radix(b, 16).unwrap())
                    .collect();
                device.write(host, Characteristic::Config, &bytes).unwrap();
                let raw = device.read(host, Characteristic::Config).unwrap();
                engine.configure(RingConfig::from_bytes(&raw));
                let hex: Vec<_> = raw.iter().map(|b| format!("{b:02x}")).collect();
                out.push(format!("CFGREAD {} hid={}", hex.join(" "), raw[3]));
            }
            "HAPTIC" => {
                device.drain();
                // Whether the write itself succeeds is in the ack.
                let _ = haptic_harmony_simulation::device::host::write_any_length(
                    &mut device,
                    host,
                    Characteristic::HapticCommand,
                    rest.as_bytes(),
                );
                out.extend(device.drain().notifications.iter().map(|(_, _, bytes)| {
                    format!("{:?}", decode_event_envelope(bytes).unwrap().payload)
                }));
            }
            other => panic!("{}: unknown line {other}", case.name),
        }
    }
    out
}

fn generic() -> GenericEngine {
    let profile = DeviceProfile::from_json(B1).unwrap();
    GenericEngine::new(profile.recognizer)
}

#[test]
fn the_simulator_answers_as_agreed() {
    for case in RING_V0_3.iter().chain(&RING_PROPOSED) {
        assert_eq!(
            run(case, generic()),
            answers(case.expected),
            "{}",
            case.name
        );
    }
}

/// One test, because the firmware's code can only run once at a time.
#[cfg(feature = "device-core")]
#[test]
fn the_ring_firmware_answers_as_agreed() {
    use gestura_device::Gesture;
    use haptic_harmony_simulation::device::firmware::FirmwareEngine;
    use haptic_harmony_simulation::device_core::DeviceCore;

    let firmware = |case: &Case| {
        let core = DeviceCore::global();
        core.restart();
        answers(&core.replay_scenario(case.scenario).unwrap())
    };
    for case in &RING_V0_3 {
        assert_eq!(firmware(case), answers(case.expected), "{}", case.name);
    }
    // When this fails, the firmware has caught up: move the case to ring-v0.3.
    for case in &RING_PROPOSED {
        assert_ne!(firmware(case), answers(case.expected), "{}", case.name);
    }

    // The same code behind the simulated ring.
    let profile = DeviceProfile::from_json(B1).unwrap();
    let engine = FirmwareEngine::claim().expect("nothing else uses it in this test");
    assert!(FirmwareEngine::claim().is_none());
    let mut ring = SimDevice::with_engine(profile.clone(), Box::new(engine));
    for gesture in profile.gestures {
        let made = ring.perform(gesture).unwrap();
        // The extra tap is the first proposed case.
        let expected: &[&str] = match gesture {
            Gesture::DoubleTap => &["double_tap", "tap"],
            _ => &[gesture.label()],
        };
        assert_eq!(made, expected);
    }
    drop(ring);
    assert!(FirmwareEngine::claim().is_some());
}
