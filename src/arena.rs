//! Deterministic synthetic timeline regression for read-only capture metadata.
//! No game client, captured pixels, microphone, model, or input is used.
use crate::session_state::{EvidenceAge, FrameLedger};
use serde::Serialize;
use std::time::{Duration, Instant};

#[derive(Debug, Serialize)]
pub struct Probe {
    pub name: &'static str,
    pub expected: &'static str,
    pub observed: &'static str,
    pub passed: bool,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub schema: &'static str,
    pub scenario: &'static str,
    pub synthetic: bool,
    pub passed: usize,
    pub total: usize,
    pub probes: Vec<Probe>,
}

fn label(status: EvidenceAge) -> &'static str {
    match status {
        EvidenceAge::Fresh => "fresh",
        EvidenceAge::Unknown => "unknown",
        EvidenceAge::Expired => "expired",
    }
}

fn probe(name: &'static str, expected: &'static str, observed: &'static str) -> Probe {
    Probe {
        name,
        expected,
        observed,
        passed: expected == observed,
    }
}

fn admission(accepted: bool) -> &'static str {
    if accepted { "accepted" } else { "rejected" }
}

/// Advance a virtual clock through a continuous scene, resize A–B–A,
/// session revocation and replacement. Wall-clock performance is not a score.
pub fn provenance() -> Report {
    let base = Instant::now();
    let at = |ms| base + Duration::from_millis(ms);
    let max_age = Duration::from_millis(500);
    let mut ledger = FrameLedger::default();
    let a = ledger.stamp(1, at(10), (800, 600));
    let b = ledger.stamp(2, at(100), (800, 600));
    let c = ledger.stamp(3, at(200), (1024, 768));
    let d = ledger.stamp(4, at(300), (800, 600));
    let mut probes = Vec::new();
    probes.push(probe(
        "publish initial",
        "accepted",
        admission(ledger.record(a)),
    ));
    probes.push(probe(
        "newer same scene",
        "accepted",
        admission(ledger.record(b)),
    ));
    probes.push(probe(
        "reference previous fresh frame",
        "fresh",
        label(ledger.status(a, at(120), max_age)),
    ));
    probes.push(probe(
        "past expiry",
        "expired",
        label(ledger.status(a, at(510), max_age)),
    ));
    probes.push(probe(
        "out-of-order duplicate",
        "rejected",
        admission(ledger.record(a)),
    ));
    probes.push(probe("resize B", "accepted", admission(ledger.record(c))));
    probes.push(probe(
        "resize invalidates A",
        "unknown",
        label(ledger.status(b, at(220), max_age)),
    ));
    probes.push(probe(
        "resize back to A",
        "accepted",
        admission(ledger.record(d)),
    ));
    probes.push(probe(
        "same geometry does not revive old A",
        "unknown",
        label(ledger.status(a, at(310), max_age)),
    ));
    probes.push(probe(
        "future frame cannot be read",
        "unknown",
        label(ledger.status(d, at(299), max_age)),
    ));
    ledger.invalidate();
    probes.push(probe(
        "visibility revoke",
        "unknown",
        label(ledger.status(d, at(320), max_age)),
    ));
    probes.push(probe(
        "old sample cannot republish",
        "rejected",
        admission(ledger.record(d)),
    ));
    let mut next = FrameLedger::default();
    let replacement = next.stamp(4, at(300), (800, 600));
    probes.push(probe(
        "new capture may re-use sequence",
        "accepted",
        admission(next.record(replacement)),
    ));
    probes.push(probe(
        "same seq/time/size different capture",
        "unknown",
        label(next.status(d, at(320), max_age)),
    ));
    probes.push(probe(
        "replacement valid",
        "fresh",
        label(next.status(replacement, at(320), max_age)),
    ));
    let total = probes.len();
    let passed = probes.iter().filter(|p| p.passed).count();
    Report {
        schema: "xideng-arena/1",
        scenario: "capture-provenance",
        synthetic: true,
        passed,
        total,
        probes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_probes_cover_rejection_and_success() {
        let report = provenance();
        assert!(report.synthetic);
        assert_eq!(report.total, 15);
        assert_eq!(report.passed, report.total);
        assert!(report.probes.iter().any(|p| p.observed == "unknown"));
        assert!(report.probes.iter().any(|p| p.observed == "expired"));
        assert!(report.probes.iter().any(|p| p.observed == "rejected"));
        assert!(report.probes.iter().any(|p| p.observed == "fresh"));
        assert!(!probe("fault", "fresh", "unknown").passed);
    }
}
