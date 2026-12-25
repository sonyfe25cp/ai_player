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

/// Run the actual fixture state machine using only two synthetic tiles.
/// Each accepted submission is measured separately from its read-back.
pub fn authorized_sandbox() -> Result<Report, crate::sandbox::Reject> {
    use crate::sandbox::{FixtureEffect, Reject, Sandbox, Tile};
    let mut probes = Vec::new();
    let mut board = Sandbox::new(FixtureEffect::Apply);
    let mut other = Sandbox::new(FixtureEffect::Apply);
    let foreign = other.approve(0, Tile::Green, 1000)?;
    let read = board.observe(0)?;
    probes.push(probe(
        "initial read-only board",
        "idle",
        board.state().label(),
    ));
    probes.push(probe(
        "foreign approval cannot authorize",
        "rejected",
        admission(board.propose(0, foreign, Tile::Green, read).is_ok()),
    ));
    let permit = board.approve(10, Tile::Green, 1000)?;
    probes.push(probe(
        "explicit single target approved",
        "authorized",
        board.state().label(),
    ));
    let before = board.observe(20)?;
    probes.push(probe(
        "target expansion denied",
        "rejected",
        admission(board.propose(25, permit, Tile::Blue, before).is_ok()),
    ));
    let plan = board.propose(30, permit, Tile::Green, before)?;
    probes.push(probe(
        "proposal does not submit",
        "proposed",
        board.state().label(),
    ));
    probes.push(probe(
        "no pre-submit verification",
        "rejected",
        admission(board.verify(30, plan, before).is_ok()),
    ));
    probes.push(probe(
        "adapter acknowledgement only",
        "submitted",
        board.submit(40, plan)?.label(),
    ));
    probes.push(probe(
        "duplicate submission denied",
        "rejected",
        admission(board.submit(40, plan).is_ok()),
    ));
    probes.push(probe(
        "once-only accepted submission",
        "one",
        if board.submitted_count() == 1 {
            "one"
        } else {
            "not-one"
        },
    ));
    let same_tick = board.observe(40)?;
    probes.push(probe(
        "same-time observation is not independent",
        "rejected",
        admission(board.verify(40, plan, same_tick).is_ok()),
    ));
    let after = board.observe(41)?;
    probes.push(probe(
        "later matched independent observation",
        "verified",
        board.verify(41, plan, after)?.label(),
    ));
    probes.push(probe(
        "completed permit cannot be reused",
        "rejected",
        admission(board.submit(42, plan).is_ok()),
    ));
    let permit = board.approve(43, Tile::Green, 100)?;
    let read = board.observe(44)?;
    probes.push(probe(
        "already satisfied is not execution",
        "blocked",
        if board.propose(45, permit, Tile::Green, read) == Err(Reject::AlreadySatisfied) {
            board.state().label()
        } else {
            "unexpected"
        },
    ));

    let planned = |effect| -> Result<_, Reject> {
        let mut sandbox = Sandbox::new(effect);
        let grant = sandbox.approve(10, Tile::Green, 1000)?;
        let read = sandbox.observe(20)?;
        let plan = sandbox.propose(30, grant, Tile::Green, read)?;
        Ok((sandbox, grant, plan))
    };
    let (mut stale, _, plan) = planned(FixtureEffect::Apply)?;
    let denied = stale.submit(521, plan).is_err();
    probes.push(probe(
        "stale proposal rejected",
        "blocked",
        if denied {
            stale.state().label()
        } else {
            "unexpected"
        },
    ));
    probes.push(probe(
        "stale proposal has zero submissions",
        "zero",
        if stale.submitted_count() == 0 {
            "zero"
        } else {
            "nonzero"
        },
    ));
    let (mut cancelled, old, plan) = planned(FixtureEffect::Apply)?;
    probes.push(probe(
        "takeover before action even with old clock",
        "cancelled",
        cancelled.revoke(0)?.label(),
    ));
    probes.push(probe(
        "cancelled proposal cannot dispatch",
        "rejected",
        admission(cancelled.submit(31, plan).is_ok()),
    ));
    let fresh = cancelled.approve(32, Tile::Green, 100)?;
    let read = cancelled.observe(33)?;
    probes.push(probe(
        "old approval denied after new grant",
        "rejected",
        admission(cancelled.propose(34, old, Tile::Green, read).is_ok()),
    ));
    probes.push(probe(
        "new grant remains valid",
        "accepted",
        admission(cancelled.propose(34, fresh, Tile::Green, read).is_ok()),
    ));
    let (mut expired, _, plan) = planned(FixtureEffect::Apply)?;
    probes.push(probe(
        "exact expiry boundary",
        "expired",
        expired.advance(1010)?.label(),
    ));
    probes.push(probe(
        "expired proposal cannot dispatch",
        "rejected",
        admission(expired.submit(1010, plan).is_ok()),
    ));
    let (mut unchanged, _, plan) = planned(FixtureEffect::NoChange)?;
    probes.push(probe(
        "no-effect acknowledgement is not verified",
        "submitted",
        unchanged.submit(40, plan)?.label(),
    ));
    let after = unchanged.observe(41)?;
    probes.push(probe(
        "unchanged read-back stays unconfirmed",
        "submitted",
        unchanged.verify(41, plan, after)?.label(),
    ));
    probes.push(probe(
        "unverified submission timeout",
        "unknown",
        unchanged.advance(1010)?.label(),
    ));
    let (mut failed, _, plan) = planned(FixtureEffect::Reject)?;
    let denied = failed.submit(40, plan).is_err();
    probes.push(probe(
        "adapter rejection is failure",
        "failed",
        if denied {
            failed.state().label()
        } else {
            "unexpected"
        },
    ));
    probes.push(probe(
        "adapter rejected before acceptance",
        "zero",
        if failed.submitted_count() == 0 {
            "zero"
        } else {
            "nonzero"
        },
    ));
    let (mut stopped, _, plan) = planned(FixtureEffect::Apply)?;
    stopped.submit(40, plan)?;
    probes.push(probe(
        "takeover after accepted action is unknown",
        "unknown",
        stopped.revoke(41)?.label(),
    ));
    let after = stopped.observe(42)?;
    probes.push(probe(
        "late read cannot revive revoked grant",
        "rejected",
        admission(stopped.verify(42, plan, after).is_ok()),
    ));
    let total = probes.len();
    let passed = probes.iter().filter(|p| p.passed).count();
    Ok(Report {
        schema: "xideng-arena/1",
        scenario: "authorized-sandbox",
        synthetic: true,
        passed,
        total,
        probes,
    })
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
