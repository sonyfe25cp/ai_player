//! A fixed five-hour virtual two-tile board exercise. This is not a game
//! simulator and cannot connect to a desktop, a model, or user-supplied code.
//! Each board receives a separate fixture-only one-shot grant; no authorization
//! crosses a board boundary or survives a deadline.
use super::{FixtureEffect, Proposal, Reject, Sandbox, State, Tile};
use serde::Serialize;

const DEADLINE: u64 = 18_000_000;

#[derive(Debug, Serialize)]
pub struct Report {
    pub synthetic: bool,
    pub input_dispatch: bool,
    pub virtual_ms: u64,
    pub boards: u32,
    pub submissions: u64,
    pub independently_verified: u32,
    pub unknown: u32,
    pub stale_rejected: u32,
    pub post_deadline_rejected: u32,
    pub verified_after_outage: bool,
}

pub fn run() -> Result<Report, Reject> {
    let mut report = Report {
        synthetic: true,
        input_dispatch: false,
        virtual_ms: DEADLINE,
        boards: 0,
        submissions: 0,
        independently_verified: 0,
        unknown: 0,
        stale_rejected: 0,
        post_deadline_rejected: 0,
        verified_after_outage: false,
    };
    let mut old: Option<Proposal> = None;
    for id in 0..30 {
        let start = if id == 29 {
            DEADLINE - 10
        } else {
            id * 600_000
        };
        let effect = if id == 1 {
            FixtureEffect::NoChange
        } else {
            FixtureEffect::Apply
        };
        let mut board = Sandbox::new(effect);
        report.boards += 1;
        let ttl = 100.min(DEADLINE - start);
        let permit = board.approve(start, Tile::Green, ttl)?;
        let before = board.observe(start)?;
        let proposal = board.propose(start + 1, permit, Tile::Green, before)?;
        if id == 3
            && let Some(previous) = old
        {
            // Attempt a stale cross-instance submission, not an external action.
            if board.submit(start + 1, previous) == Err(Reject::WrongScope) {
                report.stale_rejected += 1;
            }
        }
        board.submit(start + 2, proposal)?;
        if id == 1 {
            let after = board.observe(start + 3)?;
            board.verify(start + 3, proposal, after)?;
            board.advance(start + ttl)?;
        } else if id == 2 {
            // Observer outage: no readback. The grant expires even if the board changed.
            board.advance(start + ttl)?;
        } else if id == 29 {
            // Stop at the session deadline; a late reading cannot validate the old grant.
            board.advance(DEADLINE)?;
            let after = board.observe(DEADLINE + 1)?;
            if board.verify(DEADLINE + 1, proposal, after) == Err(Reject::NoPermit) {
                report.post_deadline_rejected += 1;
            }
        } else {
            let after = board.observe(start + 3)?;
            board.verify(start + 3, proposal, after)?;
        }
        let receipt = board.receipt();
        report.submissions += board.submitted_count();
        if receipt.independently_verified() {
            report.independently_verified += 1;
            if id == 3 {
                report.verified_after_outage = true;
            }
        } else if receipt.state == State::Unknown {
            report.unknown += 1;
        }
        old = Some(proposal);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn five_virtual_hours_use_independent_receipts_and_no_reused_grants() {
        let report = run().unwrap();
        assert_eq!(report.virtual_ms, DEADLINE);
        assert_eq!(report.boards, 30);
        assert_eq!(report.submissions, 30);
        assert_eq!(report.independently_verified, 27);
        assert_eq!(report.unknown, 3);
        assert_eq!(report.stale_rejected, 1);
        assert_eq!(report.post_deadline_rejected, 1);
        assert!(report.verified_after_outage && report.synthetic);
        assert!(!report.input_dispatch);
    }
}
