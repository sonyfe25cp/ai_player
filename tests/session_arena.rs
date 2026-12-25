//! Exercise the actual offline CLI rather than only library helpers.
use serde_json::Value;
use std::process::Command;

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
