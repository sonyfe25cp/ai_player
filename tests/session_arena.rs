//! Exercise the actual offline CLI rather than only library helpers.
use serde_json::Value;
use std::{
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn reports_full_deterministic_provenance_fixture_as_json() {
    let result = Command::new(env!("CARGO_BIN_EXE_xideng-arena"))
        .arg("capture-provenance")
        .output()
        .unwrap();
    assert!(result.status.success());
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["schema"], "xideng-arena/1");
    assert_eq!(report["scenario"], "capture-provenance");
    assert_eq!(report["synthetic"], true);
    assert_eq!(report["total"], 15);
    assert_eq!(report["passed"], 15);
    assert_eq!(report["probes"].as_array().unwrap().len(), 15);
}

#[test]
fn authorized_sandbox_exercises_the_actual_offline_entry() {
    let result = Command::new(env!("CARGO_BIN_EXE_xideng-arena"))
        .arg("authorized-sandbox")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["schema"], "xideng-arena/1");
    assert_eq!(report["scenario"], "authorized-sandbox");
    assert_eq!(report["synthetic"], true);
    assert_eq!(report["total"], 28);
    assert_eq!(report["passed"], report["total"]);
    let probes = report["probes"].as_array().unwrap();
    assert_eq!(probes.len(), 28);
    for state in [
        "submitted",
        "verified",
        "unknown",
        "cancelled",
        "rejected",
        "expired",
        "failed",
        "blocked",
    ] {
        assert!(
            probes.iter().any(|p| p["observed"] == state),
            "missing {state}"
        );
    }
}

#[test]
fn long_session_cli_reports_actual_buffer_occupancy_and_virtual_not_wall_time() {
    let result = Command::new(env!("CARGO_BIN_EXE_xideng-arena"))
        .arg("long-session")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["schema"], "xideng-arena/1");
    assert_eq!(report["scenario"], "long-session");
    assert_eq!(report["synthetic"], true);
    assert_eq!(report["clock"], "virtual_seconds_not_wall_time");
    assert_eq!(report["total"], 15);
    assert_eq!(report["passed"], 15);
    assert_eq!(report["metrics"]["virtual_seconds"], 7200);
    assert_eq!(report["metrics"]["accepted_frames"], 7194);
    assert_eq!(report["metrics"]["accepted_recognitions"], 7193);
    assert_eq!(report["metrics"]["accepted_timeline_samples"], 7192);
    assert_eq!(report["metrics"]["peak"]["frames"], 96);
    assert_eq!(report["metrics"]["peak"]["recognition_timings"], 96);
    assert_eq!(report["metrics"]["peak"]["timeline_events"], 32);
    assert_eq!(report["metrics"]["peak"]["narration_entries"], 32);
    assert_eq!(report["metrics"]["peak"]["voice_timings"], 96);
    assert!(!report.to_string().contains("fixture-role"));
}

fn run_sandbox_session(effect: &str, script: &str) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_xideng-arena"))
        .args(["sandbox-session", effect])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn session_cli_proves_readback_and_never_exposes_authorization_tokens() {
    let events = run_sandbox_session(
        "apply",
        "approve green 100
observe
propose green
submit
status
verify
tick 1
observe
verify
quit
",
    );
    assert_eq!(events[0]["schema"], "xideng-sandbox-session/1");
    assert_eq!(events[0]["synthetic"], true);
    assert_eq!(events[4]["receipt"]["state"], "submitted");
    assert_eq!(events[4]["latest_observation"]["selected"], "blue");
    assert!(events[4]["receipt"]["checked_after"].is_null());
    assert_eq!(events[4]["submission_accepted"], true);
    assert_eq!(events[4]["independently_verified"], false);
    assert_eq!(events[6]["error"]["reason"], "stale_reading");
    let final_receipt = &events[9];
    assert_eq!(final_receipt["receipt"]["state"], "verified");
    assert_eq!(final_receipt["receipt"]["reason"], "independently_verified");
    assert_eq!(final_receipt["receipt"]["baseline"]["selected"], "blue");
    assert_eq!(
        final_receipt["receipt"]["checked_after"]["selected"],
        "green"
    );
    assert_eq!(final_receipt["receipt"]["submitted_at_ms"], 0);
    assert_eq!(final_receipt["receipt"]["verified_at_ms"], 1);
    assert_eq!(final_receipt["independently_verified"], true);
    assert_eq!(events.last().unwrap()["total_submissions"], 1);
    let text = serde_json::to_string(&events).unwrap();
    assert!(!text.contains("generation") && !text.contains("board") && !text.contains("permit"));
}

#[test]
fn session_cli_timeout_rejection_and_takeover_report_distinct_terminal_states() {
    let cases = [
        (
            "apply",
            "approve green 100
observe
propose green
cancel
submit
quit
",
            "cancelled",
            "revoked_before_submission",
            0,
            false,
        ),
        (
            "apply",
            "approve green 100
observe
propose green
submit
cancel
tick 1
observe
verify
quit
",
            "unknown",
            "revoked_after_submission",
            1,
            true,
        ),
        (
            "no-change",
            "approve green 100
observe
propose green
submit
tick 1
observe
verify
tick 99
quit
",
            "unknown",
            "expired_after_submission",
            1,
            true,
        ),
        (
            "reject",
            "approve green 100
observe
propose green
submit
quit
",
            "failed",
            "adapter_rejected",
            0,
            false,
        ),
        (
            "apply",
            "approve green 100
observe
propose green
tick 100
submit
quit
",
            "expired",
            "expired_before_submission",
            0,
            false,
        ),
    ];
    for (effect, script, state, reason, count, accepted) in cases {
        let events = run_sandbox_session(effect, script);
        let last = events.last().unwrap();
        assert_eq!(last["receipt"]["state"], state);
        assert_eq!(last["receipt"]["reason"], reason);
        assert_eq!(last["total_submissions"], count);
        assert_eq!(last["submission_accepted"], accepted);
        assert_eq!(last["independently_verified"], false);
        assert!(last["receipt"]["verified_at_ms"].is_null());
    }
}

#[test]
fn rejects_unknown_scenario_and_supports_help() {
    let result = Command::new(env!("CARGO_BIN_EXE_xideng-arena"))
        .arg("unsupported")
        .output()
        .unwrap();
    assert!(!result.status.success());
    let result = Command::new(env!("CARGO_BIN_EXE_xideng-arena"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(result.status.success());
    assert!(
        String::from_utf8(result.stdout)
            .unwrap()
            .contains("synthetic")
    );
}
