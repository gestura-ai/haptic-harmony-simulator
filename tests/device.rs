//! The simulated device, driven from both sides: the wearer's and the host's.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gestura_device::registry::{B1, DESK_DIAL};
use gestura_device::{
    AttError, Characteristic, DeviceLink, DeviceProfile, DeviceSession, Gesture, LinkError,
    ProfileRegistry, SessionEvent,
};
use gestura_protocol::{
    AckStatus, DeviceEvent, DeviceStateSnapshot, SemanticGesture, SemanticHapticPattern,
    SensorFrame, TrustState, decode_event_envelope, gesture_label,
};
use haptic_harmony_simulation::device::host::SimHost;
use haptic_harmony_simulation::device::power::Charger;
use haptic_harmony_simulation::device::{
    ConnectError, InputError, Pairing, Policy, SimDevice, SimEvent,
};
use serde_json::{Value, json};

fn ring() -> SimDevice {
    SimDevice::new(DeviceProfile::from_json(B1).unwrap())
}

fn dial() -> SimDevice {
    SimDevice::new(DeviceProfile::from_json(DESK_DIAL).unwrap())
}

/// A ring with something about its file changed.
fn ring_with(patch: Value) -> SimDevice {
    let mut json: Value = serde_json::from_str(B1).unwrap();
    gestura_device::profile::merge_patch(&mut json, &patch);
    SimDevice::new(DeviceProfile::from_json(&json.to_string()).unwrap())
}

fn haptic(sequence: u64, pattern: Value) -> Vec<u8> {
    json!({
        "protocol_version": "0.4.0", "message_kind": "command", "message_id": "t",
        "sequence": sequence, "timestamp_ms": 0,
        "payload": { "command_kind": "haptic", "command": { "pattern": pattern } }
    })
    .to_string()
    .into_bytes()
}

fn tick(sequence: u64) -> Vec<u8> {
    haptic(sequence, json!({ "pattern_kind": "tick" }))
}

/// Acks among the notifications so far.
fn acks(device: &mut SimDevice) -> Vec<(u64, AckStatus, Option<String>)> {
    device
        .drain()
        .notifications
        .iter()
        .filter_map(
            |(_, _, bytes)| match decode_event_envelope(bytes)?.payload {
                DeviceEvent::Ack(ack) => Some((ack.sequence, ack.status, ack.reason)),
                _ => None,
            },
        )
        .collect()
}

fn state(device: &mut SimDevice, central: u32) -> DeviceStateSnapshot {
    let bytes = device.read(central, Characteristic::StateSnapshot).unwrap();
    match decode_event_envelope(&bytes).unwrap().payload {
        DeviceEvent::StateSnapshot(state) => state,
        other => panic!("expected a snapshot, got {other:?}"),
    }
}

/// Connected and listening for acks.
fn listening(device: &mut SimDevice) -> u32 {
    let central = device.connect(u16::MAX).unwrap();
    device
        .subscribe(central, Characteristic::StateSnapshot)
        .unwrap();
    central
}

/// Gestures among the events so far.
fn gestures(device: &mut SimDevice) -> Vec<String> {
    device
        .drain()
        .events
        .into_iter()
        .filter_map(|e| match e {
            SimEvent::Gesture { gesture, .. } => Some(gesture),
            _ => None,
        })
        .collect()
}

fn waveform(sequence: u64, samples: usize, rate_hz: u32) -> Vec<u8> {
    use base64::Engine as _;
    let data = base64::engine::general_purpose::STANDARD.encode(vec![0u8; samples * 2]);
    haptic(
        sequence,
        json!({ "pattern_kind": "waveform", "data": data,
                "sample_rate_hz": rate_hz, "intensity": 1.0 }),
    )
}

/// Sends a command as a host does, in as many writes as it takes.
fn send(device: &mut SimDevice, central: u32, command: &[u8]) -> Result<(), AttError> {
    command
        .chunks(495)
        .try_for_each(|piece| device.write(central, Characteristic::HapticCommand, piece))
}

// ---- Gestures ----

#[test]
fn every_gesture_in_a_file_comes_out_as_itself() {
    for mut device in [ring(), dial()] {
        let central = device.connect(u16::MAX).unwrap();
        device
            .subscribe(central, Characteristic::GestureEvent)
            .unwrap();
        for gesture in device.profile().gestures.clone() {
            let name = &device.profile().name;
            let context = format!("{} on {name}", gesture.label());
            assert_eq!(
                device.perform(gesture).unwrap(),
                [gesture.label()],
                "{context}"
            );
            let sent = device.drain().notifications;
            assert_eq!(sent.len(), 1, "{context}");
            match decode_event_envelope(&sent[0].2).unwrap().payload {
                DeviceEvent::Gesture(event) => {
                    assert_eq!(gesture_label(&event.gesture), gesture.label());
                }
                other => panic!("{context}: {other:?}"),
            }
        }
    }
}

#[test]
fn a_device_cant_make_gestures_it_has_no_part_for() {
    let error = dial().perform(Gesture::SwipeLeft).unwrap_err();
    assert_eq!(error, InputError::CantMake(Gesture::SwipeLeft));
}

#[test]
fn a_gesture_the_host_switched_off_stays_off() {
    let mut device = ring();
    let central = device.connect(u16::MAX).unwrap();
    let mask = !Gesture::Tap.mask_bit();
    device
        .write(central, Characteristic::Config, &[50, 0, mask, 1])
        .unwrap();
    assert!(device.perform(Gesture::Tap).unwrap().is_empty());
    assert_eq!(device.perform(Gesture::Hold).unwrap(), ["hold"]);
}

#[test]
fn a_slow_or_short_slide_is_not_a_swipe() {
    let made = |to: f32, wait_ms: u64| {
        let mut device = ring();
        device.press("slider", 0.1).unwrap();
        device.advance(wait_ms);
        device.slide("slider", to).unwrap();
        device.advance(100);
        device.release("slider").unwrap();
        device.advance(1000);
        gestures(&mut device)
    };
    assert_eq!(made(0.9, 100), ["swipe_right"]);
    assert!(made(0.9, 1500).iter().all(|g| g == "hold"));
    assert_eq!(made(0.2, 100), ["tap"]);
}

#[test]
fn a_single_tap_waits_to_see_if_it_is_double() {
    let mut device = ring();
    let central = device.connect(u16::MAX).unwrap();
    let window = u64::from(device.profile().recognizer.double_tap_ms);
    let tap = |device: &mut SimDevice| {
        device.press("slider", 0.5).unwrap();
        device.advance(60);
        device.release("slider").unwrap();
    };
    tap(&mut device);
    device.advance(window - 10);
    assert!(gestures(&mut device).is_empty());
    device.advance(20);
    assert_eq!(gestures(&mut device), ["tap"]);

    tap(&mut device);
    device.advance(window / 2);
    tap(&mut device);
    device.advance(1000);
    assert_eq!(gestures(&mut device), ["double_tap"]);

    // With double tap off there is nothing to wait for.
    device
        .write(central, Characteristic::Config, &[0x80, 0, 0xFD])
        .unwrap();
    tap(&mut device);
    assert_eq!(gestures(&mut device), ["tap"]);
}

#[test]
fn a_reversed_slider_swaps_left_and_right() {
    let mut device = ring_with(json!({ "controls": [{ "id": "slider", "reversed": true }] }));
    device.press("slider", 0.1).unwrap();
    device.advance(50);
    device.slide("slider", 0.9).unwrap();
    let events = device.drain().events;
    assert!(matches!(&events[0], SimEvent::Gesture { gesture, .. } if gesture == "swipe_left"));
    device.release("slider").unwrap();
    // Asking for a gesture still gets that gesture.
    assert_eq!(
        device.perform(Gesture::SwipeRight).unwrap(),
        ["swipe_right"]
    );
}

#[test]
fn holding_reports_how_long() {
    let mut device = ring();
    let central = device.connect(u16::MAX).unwrap();
    device
        .subscribe(central, Characteristic::GestureEvent)
        .unwrap();
    device.press("slider", 0.5).unwrap();
    device.advance(1500);
    device.release("slider").unwrap();
    let sent = device.drain().notifications;
    match decode_event_envelope(&sent[0].2).unwrap().payload {
        DeviceEvent::Gesture(e) => {
            assert_eq!(e.gesture, SemanticGesture::Hold { duration_ms: 1500 });
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn with_no_app_the_ring_is_a_remote_and_the_dial_is_not() {
    let keys = |mut device: SimDevice, paired| {
        let host = device.connect(u16::MAX).unwrap();
        if paired {
            device.pair(host);
        }
        device.drain();
        device.perform(Gesture::RotateCw).unwrap();
        device
            .drain()
            .events
            .into_iter()
            .filter(|e| matches!(e, SimEvent::RemoteKey { .. }))
            .count()
    };
    assert_eq!(keys(ring(), true), 1);
    assert_eq!(keys(ring(), false), 0);
    assert_eq!(keys(dial(), true), 0);
}

#[test]
fn a_ring_lying_still_makes_nothing_up() {
    let mut device = ring();
    device.advance(60_000);
    assert_eq!(device.drain().events, []);
}

// ---- Connecting and trust ----

#[test]
fn the_ring_takes_one_host_and_the_dial_two() {
    for (mut device, places) in [(ring(), 1), (dial(), 2)] {
        for _ in 0..places {
            device.connect(u16::MAX).unwrap();
        }
        assert_eq!(device.connect(u16::MAX), Err(ConnectError::Full));
    }
}

#[test]
fn an_unpaired_host_gets_no_haptics_settings_or_raw_stream() {
    let mut device = ring();
    device.pairing = Pairing::Manual;
    let central = listening(&mut device);
    let refused = Err(AttError::InsufficientAuthentication);
    assert_eq!(
        device.write(central, Characteristic::HapticCommand, &tick(1)),
        refused
    );
    assert_eq!(
        acks(&mut device),
        [(0, AckStatus::Denied, Some("not bonded".into()))]
    );
    assert_eq!(device.write(central, Characteristic::Config, &[1]), refused);
    assert_eq!(
        device.subscribe(central, Characteristic::RawStream),
        refused
    );
    assert_eq!(
        device.read(central, Characteristic::Config),
        Err(AttError::InsufficientAuthentication)
    );

    device.pair(central);
    // The refused write changed nothing.
    assert_eq!(
        device.read(central, Characteristic::Config).unwrap(),
        [0x80, 0x00, 0xFF, 0x01]
    );
    device
        .write(central, Characteristic::HapticCommand, &tick(2))
        .unwrap();
    assert_eq!(acks(&mut device), [(2, AckStatus::Ok, None)]);
    device
        .subscribe(central, Characteristic::RawStream)
        .unwrap();
}

#[test]
fn trust_ends_with_the_connection() {
    let mut device = ring();
    device.pairing = Pairing::Manual;
    let central = device.connect(u16::MAX).unwrap();
    device.pair(central);
    assert_eq!(state(&mut device, central).trust_state, TrustState::Bonded);
    device.disconnect(central);
    let central = device.connect(u16::MAX).unwrap();
    assert_eq!(
        state(&mut device, central).trust_state,
        TrustState::Discovered
    );
}

#[test]
fn strict_mode_wants_enrollment_and_charge() {
    let mut device = ring();
    device.policy = Policy::Enrolled;
    let central = listening(&mut device);
    let play = |device: &mut SimDevice| {
        let _ = device.write(central, Characteristic::HapticCommand, &tick(1));
        acks(device).remove(0)
    };
    let (_, status, reason) = play(&mut device);
    assert_eq!(status, AckStatus::Denied);
    assert!(reason.unwrap().contains("not enrolled"));
    device.enroll(central);
    assert_eq!(play(&mut device).1, AckStatus::Ok);
    device.set_battery_percent(5.0);
    assert!(play(&mut device).2.unwrap().contains("low-battery"));
    assert!(!state(&mut device, central).privileged_actions_enabled);
}

#[test]
fn a_revoked_ring_stays_revoked() {
    let mut device = ring();
    let central = listening(&mut device);
    device.pair(central);
    device.revoke("lost");
    assert!(
        device
            .write(central, Characteristic::HapticCommand, &tick(1))
            .is_err()
    );
    let state = state(&mut device, central);
    assert_eq!(state.trust_state, TrustState::Revoked);
    assert_eq!(state.revocation_reason.as_deref(), Some("lost"));
}

// ---- Bytes ----

#[test]
fn settings_can_be_written_a_few_bytes_at_a_time() {
    let mut device = ring();
    let central = device.connect(u16::MAX).unwrap();
    let mut write = |bytes: &[u8]| device.write(central, Characteristic::Config, bytes);
    write(&[0x2A, 0x01, 0x0F, 0x00]).unwrap();
    write(&[0x55, 0x00, 0xF0]).unwrap();
    // 0xFF leaves the two switches alone.
    write(&[0x55, 0xFF, 0xF0, 0xFF]).unwrap();
    assert_eq!(write(&[]), Err(AttError::InvalidAttributeLength));
    assert_eq!(write(&[0; 5]), Err(AttError::InvalidAttributeLength));
    assert_eq!(
        device.read(central, Characteristic::Config).unwrap(),
        [0x55, 0x00, 0xF0, 0x00]
    );
}

#[test]
fn a_radio_can_hand_over_a_write_part_by_part() {
    let mut device = ring();
    let central = listening(&mut device);
    let command = waveform(3, 300, 8000);
    // Two writes, each in parts that count from its own beginning.
    for write in command.chunks(500) {
        for (i, part) in write.chunks(200).enumerate() {
            device
                .write_part(central, Characteristic::HapticCommand, i * 200, part)
                .unwrap();
        }
    }
    assert_eq!(acks(&mut device), [(3, AckStatus::Ok, None)]);
    let mut part =
        |offset, bytes| device.write_part(central, Characteristic::HapticCommand, offset, bytes);
    part(0, &command[..100]).unwrap();
    assert_eq!(
        part(150, &command[150..]),
        Err(AttError::InvalidOffset),
        "a part went missing"
    );
}

#[test]
fn a_long_write_ends_at_512_bytes() {
    let mut device = ring();
    let central = device.connect(u16::MAX).unwrap();
    let c = Characteristic::HapticCommand;
    device.prepare_write(central, c, 0, &[b'{'; 300]).unwrap();
    assert_eq!(
        device.prepare_write(central, c, 300, &[b'{'; 213]),
        Err(AttError::InvalidAttributeLength)
    );
}

#[test]
fn a_command_too_big_for_the_connection_has_to_go_in_pieces() {
    let mut device = ring();
    let central = device.connect(23).unwrap();
    let command = tick(5);
    let c = Characteristic::HapticCommand;
    assert_eq!(
        device.write(central, c, &command),
        Err(AttError::InvalidAttributeLength)
    );
    for (i, piece) in command.chunks(18).enumerate() {
        device.prepare_write(central, c, i * 18, piece).unwrap();
    }
    device.execute_write(central).unwrap();
    // A gap throws the rest away.
    device.prepare_write(central, c, 0, b"{").unwrap();
    assert_eq!(
        device.prepare_write(central, c, 7, b"}"),
        Err(AttError::InvalidOffset)
    );
    device.execute_write(central).unwrap();
    assert_eq!(
        device.set_mtu(central, 517),
        Some(498),
        "capped by the ring"
    );
    device.write(central, c, &command).unwrap();
}

#[test]
fn a_notification_that_doesnt_fit_is_lost_and_says_so() {
    let mut device = ring();
    let central = device.connect(23).unwrap();
    device
        .subscribe(central, Characteristic::GestureEvent)
        .unwrap();
    device.perform(Gesture::Tap).unwrap();
    let out = device.drain();
    assert!(out.notifications.is_empty());
    assert!(
        out.events
            .iter()
            .any(|e| matches!(e, SimEvent::TooBig { limit: 20, .. }))
    );
}

#[test]
fn everything_a_device_says_fits_its_largest_connection() {
    for mut device in [ring(), dial()] {
        let central = listening(&mut device);
        let limit = usize::from(device.profile().wire.max_mtu) - 3;
        for c in [Characteristic::GestureEvent, Characteristic::RawStream] {
            if device.has(c) {
                device.subscribe(central, c).unwrap();
            }
        }
        device
            .write(central, Characteristic::Config, &[50, 1])
            .unwrap();
        device.set_sensor_fault(true);
        device.set_battery_percent(4.0);
        device.set_charger(Charger::On);
        device.advance(31_000);
        device.set_sensor_fault(false);
        for gesture in device.profile().gestures.clone() {
            device.perform(gesture).unwrap();
        }
        for event in device.drain().events {
            assert!(
                !matches!(event, SimEvent::TooBig { .. }),
                "{event:?} over {limit} on {}",
                device.profile().name
            );
        }
    }
}

#[test]
fn updates_over_the_air_are_not_there_yet() {
    let mut device = ring();
    let central = device.connect(u16::MAX).unwrap();
    assert_eq!(
        device.write(central, Characteristic::OtaUpdate, &[0]),
        Err(AttError::RequestNotSupported)
    );
}

// ---- Haptics ----

#[test]
fn haptic_commands_are_read_the_way_the_ring_reads_them() {
    let waveform = |samples| waveform(9, samples, 8000);
    let undecodable = Some("payload did not decode as a haptic command");
    let kind = |k: &str| haptic(9, json!({ "pattern_kind": k }));
    for (bytes, sequence, reason) in [
        (kind("confirm"), 9, None),
        (kind("alert"), 9, None),
        // Names from protocol 0.1.
        (kind("success"), 9, None),
        (kind("notify"), 9, None),
        // Without the envelope's outer layers, as older hosts sent it.
        (
            br#"{"sequence":3,"payload":{"pattern":{"pattern_kind":"error"}}}"#.to_vec(),
            3,
            None,
        ),
        // Six bytes from before JSON.
        (vec![0, 2, 7, 0, 0, 0], 7, None),
        (vec![0, 5, 7, 0, 0, 0], 7, None),
        (waveform(1024), 9, None),
        (waveform(1025), 9, Some("waveform too large")),
        (kind("nope"), 9, undecodable),
        (vec![0, 2], 0, undecodable),
    ] {
        let mut device = ring();
        let central = listening(&mut device);
        let wrote = send(&mut device, central, &bytes);
        let text = String::from_utf8_lossy(&bytes[..bytes.len().min(120)]).into_owned();
        assert_eq!(wrote.is_ok(), reason.is_none(), "{text}");
        let status = if reason.is_none() {
            AckStatus::Ok
        } else {
            AckStatus::Error
        };
        assert_eq!(
            acks(&mut device),
            [(sequence, status, reason.map(String::from))],
            "{text}"
        );
    }
}

#[test]
fn an_alert_is_half_a_second() {
    let mut device = ring();
    let central = listening(&mut device);
    send(
        &mut device,
        central,
        &haptic(1, json!({ "pattern_kind": "alert" })),
    )
    .unwrap();
    let events = device.drain().events;
    assert!(events.iter().any(|e| matches!(
        e,
        SimEvent::Haptic {
            duration_ms: 500,
            ..
        }
    )));
}

#[test]
fn a_waveform_lasts_as_long_as_its_samples() {
    let mut device = ring();
    let central = listening(&mut device);
    send(&mut device, central, &waveform(1, 80, 8000)).unwrap();
    let events = device.drain().events;
    assert!(events.iter().any(|e| matches!(
        e,
        SimEvent::Haptic {
            duration_ms: 10,
            ..
        }
    )));
}

#[test]
fn one_waveform_can_wait_for_another() {
    let mut device = ring();
    let central = listening(&mut device);
    for sequence in 1..=3 {
        send(&mut device, central, &waveform(sequence, 800, 8000)).unwrap();
    }
    assert_eq!(
        acks(&mut device),
        [
            (1, AckStatus::Ok, None),
            (2, AckStatus::Ok, None),
            (
                3,
                AckStatus::Denied,
                Some("another waveform is waiting".into())
            ),
        ]
    );
    let played = |device: &mut SimDevice| {
        let events = device.drain().events;
        events
            .iter()
            .filter(|e| matches!(e, SimEvent::Haptic { .. }))
            .count()
    };
    device.advance(90);
    assert_eq!(played(&mut device), 0);
    device.advance(20);
    assert_eq!(played(&mut device), 1);
}

#[test]
fn a_device_refuses_patterns_it_doesnt_have() {
    let mut device = dial();
    let central = listening(&mut device);
    let command = haptic(4, json!({ "pattern_kind": "error" }));
    assert!(
        device
            .write(central, Characteristic::HapticCommand, &command)
            .is_err()
    );
    assert_eq!(
        acks(&mut device),
        [(4, AckStatus::Error, Some("pattern not supported".into()))]
    );
}

#[test]
fn a_weak_or_cold_battery_limits_haptics() {
    let mut device = ring_with(json!({ "power": {
        "haptic_gate": { "derate_mv": 3800, "cutoff_mv": 3500, "min_temp_c": 5 } } }));
    let central = listening(&mut device);
    let play = |device: &mut SimDevice| {
        device
            .write(central, Characteristic::HapticCommand, &tick(1))
            .unwrap();
        let out = device.drain();
        device.advance(100);
        device.drain();
        let reduced = out
            .events
            .iter()
            .any(|e| matches!(e, SimEvent::Haptic { reduced: true, .. }));
        let refused = out.events.into_iter().find_map(|e| match e {
            SimEvent::HapticRefused { reason } => Some(reason),
            _ => None,
        });
        (reduced, refused)
    };
    assert_eq!(play(&mut device), (false, None));
    device.set_battery_percent(12.0);
    assert_eq!(play(&mut device), (true, None));
    device.set_battery_percent(2.0);
    assert_eq!(
        play(&mut device),
        (false, Some("battery too low for haptics".into()))
    );
    device.set_battery_percent(80.0);
    device.set_temperature(0.0);
    assert_eq!(
        play(&mut device),
        (false, Some("too cold for haptics".into()))
    );
}

// ---- Battery ----

#[test]
fn the_battery_drains_at_the_rate_in_the_file() {
    let mut device = ring();
    device.set_battery_percent(100.0);
    // 30 s awake at 2 mA, the rest asleep at 50 uA, from 20 mAh.
    device.advance(10 * 3_600_000);
    let spent_uah = 2000.0 * 30.0 / 3600.0 + 50.0 * (10.0 - 30.0 / 3600.0);
    let expected = 100.0 - spent_uah / 20_000.0 * 100.0;
    let got = f64::from(device.power().exact_percent());
    assert!((got - expected).abs() < 0.05, "{got} instead of {expected}");
}

#[test]
fn charging_needs_the_right_spot_and_temperature() {
    let mut device = ring_with(json!({ "power": {
        "charge": { "current_ma": 10, "min_temp_c": 5, "max_temp_c": 40, "needs_alignment": true } } }));
    device.set_battery_percent(50.0);
    device.set_charger(Charger::Misaligned);
    assert!(!device.power().is_charging());
    assert_eq!(
        device.power().not_charging_because(),
        Some("not lined up on the charger")
    );
    device.set_charger(Charger::On);
    device.set_temperature(0.0);
    assert_eq!(
        device.power().not_charging_because(),
        Some("too cold to charge")
    );
    device.set_temperature(25.0);
    assert!(device.power().is_charging());
    device.advance(3_600_000);
    let percent = device.power().percent();
    assert!(
        (98..=100).contains(&percent),
        "10 mAh into half of 20: {percent}"
    );
    device.advance(3_600_000);
    assert_eq!(device.power().not_charging_because(), Some("full"));
}

#[test]
fn an_empty_device_goes_off_and_comes_back_on_the_charger() {
    let mut device = ring();
    device.connect(u16::MAX).unwrap();
    device.set_battery_percent(0.0);
    assert!(device.is_off());
    assert_eq!(device.centrals().count(), 0);
    assert_eq!(device.connect(u16::MAX), Err(ConnectError::Off));
    assert_eq!(device.perform(Gesture::Tap), Err(InputError::Off));
    device.set_charger(Charger::On);
    assert!(!device.is_off());
    device.connect(u16::MAX).unwrap();
}

#[test]
fn hosts_hear_about_each_percent_and_the_whole_state_every_half_minute() {
    let mut device = ring();
    let central = listening(&mut device);
    device
        .subscribe(central, Characteristic::BatteryLevel)
        .unwrap();
    device.set_battery_percent(42.0);
    let sent = device.drain().notifications;
    assert_eq!(sent, [(central, Characteristic::BatteryLevel, vec![42])]);
    device.advance(60_000);
    let states = device
        .drain()
        .notifications
        .into_iter()
        .filter(|(_, c, _)| *c == Characteristic::StateSnapshot)
        .count();
    assert_eq!(states, 2);
    // Onto the charger they hear at once.
    device.set_charger(Charger::On);
    let sent = device.drain().notifications;
    assert!(
        sent.iter()
            .any(|(_, c, _)| *c == Characteristic::StateSnapshot)
    );
}

#[test]
fn a_plugged_in_device_has_no_battery_to_report() {
    let mut device = dial();
    let central = device.connect(u16::MAX).unwrap();
    assert!(!device.has(Characteristic::BatteryLevel));
    assert_eq!(state(&mut device, central).battery.level_percent, 0xFF);
    device.advance(3_600_000);
    assert!(!device.is_off() && device.is_active());
}

// ---- Raw stream ----

#[test]
fn the_raw_stream_needs_the_setting_and_the_subscription() {
    let mut device = ring();
    let central = device.connect(u16::MAX).unwrap();
    let frames = |device: &mut SimDevice| {
        device.advance(1000);
        device
            .drain()
            .notifications
            .iter()
            .filter(|(_, c, _)| *c == Characteristic::RawStream)
            .map(|(_, _, bytes)| SensorFrame::decode(bytes).unwrap())
            .collect::<Vec<_>>()
    };
    device
        .subscribe(central, Characteristic::RawStream)
        .unwrap();
    assert!(frames(&mut device).is_empty());
    device
        .write(central, Characteristic::Config, &[50, 1])
        .unwrap();
    device.press("slider", 0.25).unwrap();
    let got = frames(&mut device);
    assert_eq!(got.len(), 5, "100 samples a second, 20 a frame");
    assert!(got[0].touch_valid && got[0].samples[0].touched);
    assert_eq!(got[0].samples[0].slider_pos, 250);
    assert_eq!(got[0].samples[0].az_mg, 1000);
    device
        .write(central, Characteristic::Config, &[50, 0])
        .unwrap();
    assert!(frames(&mut device).is_empty());

    // The setting ends with the connection.
    device
        .write(central, Characteristic::Config, &[50, 1])
        .unwrap();
    device.disconnect(central);
    assert!(!device.config().raw_stream_opt_in);
}

// ---- The whole way, through the interface an app uses ----

type Heard = Arc<Mutex<Vec<SessionEvent>>>;

async fn session(host: &SimHost) -> (DeviceSession, Heard) {
    let heard = Heard::default();
    let sink = heard.clone();
    let session = DeviceSession::open(
        Arc::new(host.link().unwrap()),
        &ProfileRegistry::builtin(),
        Arc::new(move |event| sink.lock().unwrap().push(event)),
    )
    .await
    .unwrap();
    (session, heard)
}

async fn wait_for(heard: &Heard, wanted: impl Fn(&SessionEvent) -> bool) -> SessionEvent {
    for _ in 0..200 {
        if let Some(event) = heard.lock().unwrap().iter().find(|e| wanted(e)) {
            return event.clone();
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("never heard it; got {:?}", heard.lock().unwrap());
}

#[tokio::test]
async fn one_session_runs_two_very_different_devices() {
    for device in [ring(), dial()] {
        let host = SimHost::start(device);
        let (session, heard) = session(&host).await;
        let id = session.descriptor().unwrap().id.clone();

        host.with(|d| d.perform(Gesture::RotateCw)).unwrap();
        wait_for(
            &heard,
            |e| matches!(e, SessionEvent::Gesture(g) if gesture_label(&g.gesture) == "rotate_cw"),
        )
        .await;

        let sequence = session.haptic(SemanticHapticPattern::Tick).await.unwrap();
        wait_for(&heard, |e| matches!(e, SessionEvent::Ack(a) if a.sequence == sequence && a.status == AckStatus::Ok)).await;

        let config = session.update_config(|c| c.sensitivity = 70).await.unwrap();
        assert_eq!(session.config().await.unwrap(), config, "{id}");

        session.close().await;
        assert_eq!(host.with(|d| d.centrals().count()), 0, "{id}");
    }
}

#[tokio::test]
async fn an_app_that_never_heard_of_a_device_can_ask_it() {
    let host = SimHost::start(dial());
    let session = DeviceSession::open(
        Arc::new(host.link().unwrap()),
        &ProfileRegistry::new(),
        Arc::new(|_| {}),
    )
    .await
    .unwrap();
    let found = session.descriptor().unwrap();
    assert_eq!(found.id, "example.desk_dial");
    assert!(!found.power.battery);
    assert!(found.gestures.contains(&Gesture::RotateCw));
}

#[tokio::test]
async fn taking_over_stops_the_remote_until_the_app_leaves() {
    let host = SimHost::start(ring());
    let (session, _) = session(&host).await;
    session.take_over().await.unwrap();
    assert!(!host.with(|d| d.config().hid_enabled));
    session.close().await;
    assert!(host.with(|d| d.config().hid_enabled));
}

#[tokio::test]
async fn the_raw_stream_reaches_the_app_and_stops() {
    let host = SimHost::start(ring());
    let (session, _) = session(&host).await;
    let frames = Heard::default();
    let sink = frames.clone();
    session
        .stream(Some(Arc::new(move |e| sink.lock().unwrap().push(e))))
        .await
        .unwrap();
    wait_for(
        &frames,
        |e| matches!(e, SessionEvent::Frame(f) if f.samples.len() == 20),
    )
    .await;
    session.stream(None).await.unwrap();
    assert!(!host.with(|d| d.config().raw_stream_opt_in));
}

#[tokio::test]
async fn a_link_knows_when_the_device_is_gone() {
    let host = SimHost::start(ring());
    let link = host.link().unwrap();
    host.with(|d| d.set_battery_percent(0.0));
    assert_eq!(
        link.read(Characteristic::Model).await,
        Err(LinkError::Disconnected)
    );
}
