//! Conformance: replays the firmware repo's checked-in golden vectors through
//! the EMBEDDED device core and diffs byte-for-byte against the `.expected`
//! files. Parity with the ring is enforced, not assumed — if firmware changes
//! its engine/codec and regenerates vectors, this test tells the simulator.
//!
//! Requires the firmware checkout (GESTURA_FIRMWARE_DIR or the sibling
//! ../haptic-basic-firmware) — same requirement as building with the
//! `device-core` feature at all.
//!
//! Each scenario replays in a process of its own, exactly like
//! `run_conformance.sh`: the core is a single global instance whose touches,
//! motion and message numbers would otherwise carry over into the next one.

#![cfg(feature = "device-core")]

use haptic_harmony_simulation::device_core::DeviceCore;
use std::path::{Path, PathBuf};
use std::process::Command;

fn firmware_dir() -> PathBuf {
    std::env::var("GESTURA_FIRMWARE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("../haptic-basic-firmware"))
}

/// Runs `replay_one_scenario` in a fresh process and returns what it wrote.
fn replay_in_own_process(scenario: &Path) -> String {
    let output = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(scenario.file_stem().expect("scenario name"))
        .with_extension("actual");
    let run = Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", "replay_one_scenario", "--ignored"])
        .env("REPLAY_SCENARIO", scenario)
        .env("REPLAY_OUTPUT", &output)
        .output()
        .expect("start replay");
    assert!(
        run.status.success(),
        "replay failed for {}:\n{}",
        scenario.display(),
        String::from_utf8_lossy(&run.stdout)
    );
    std::fs::read_to_string(&output).expect("read replay output")
}

#[test]
#[ignore = "the child half of golden_vectors_match_firmware"]
fn replay_one_scenario() {
    let Some(path) = std::env::var_os("REPLAY_SCENARIO") else {
        return;
    };
    let scenario = std::fs::read_to_string(path).expect("read scenario");
    let actual = DeviceCore::global()
        .replay_scenario(&scenario)
        .expect("replay");
    let output = std::env::var_os("REPLAY_OUTPUT").expect("REPLAY_OUTPUT");
    std::fs::write(output, actual).expect("write replay output");
}

#[test]
fn golden_vectors_match_firmware() {
    let vectors = firmware_dir().join("conformance/vectors");
    assert!(
        vectors.is_dir(),
        "firmware conformance vectors not found at {} — set GESTURA_FIRMWARE_DIR",
        vectors.display()
    );

    let mut scenario_paths: Vec<PathBuf> = std::fs::read_dir(&vectors)
        .expect("read vectors dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|ext| ext == "scenario"))
        .collect();
    scenario_paths.sort();
    assert!(
        !scenario_paths.is_empty(),
        "no .scenario files in {}",
        vectors.display()
    );

    for scenario_path in scenario_paths {
        let expected_path = scenario_path.with_extension("expected");
        // Windows checkouts may materialize the vectors with CRLF (git
        // autocrlf); the core always emits LF. Normalize before comparing —
        // line endings are checkout artifacts, not contract bytes.
        let expected = std::fs::read_to_string(&expected_path)
            .expect("read expected")
            .replace("\r\n", "\n");

        assert_eq!(
            replay_in_own_process(&scenario_path),
            expected,
            "golden-vector mismatch for {} — the embedded core diverges from \
             the checked-in firmware vectors",
            scenario_path.display()
        );
    }

    // Dynamic case from run_conformance.sh: a waveform beyond the 1024-sample
    // device FIFO cap must be rejected with the exact firmware ack.
    {
        use base64::Engine as _;
        let data = base64::engine::general_purpose::STANDARD.encode(vec![0u8; 2 * 1500]);
        let cmd = format!(
            "{{\"sequence\":77,\"payload\":{{\"pattern\":{{\"pattern_kind\":\"waveform\",\
             \"data\":\"{data}\",\"sample_rate_hz\":8000,\"intensity\":1.0}}}}}}"
        );

        let decode = DeviceCore::global().decode_haptic(cmd.as_bytes());
        assert!(decode.err != 0, "oversized waveform must be rejected");
        assert!(
            decode
                .ack_json
                .contains("\"status\":\"error\",\"reason\":\"waveform too large\""),
            "ack must carry the firmware's exact rejection: {}",
            decode.ack_json
        );
    }
}
