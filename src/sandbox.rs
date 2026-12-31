//! Offline authorization/receipt experiment for a two-tile synthetic board.
//! This module is deliberately incapable of OS input, game-client access,
//! network calls or model invocation. Its clock and actuator are fixture-only.
pub mod long_sequence;
use serde::Serialize;
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_PERMIT_MS: u64 = 5_000;
const MAX_READING_MS: u64 = 500;
static NEXT_BOARD: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tile {
    Blue,
    Green,
}

/// The only simulated operation is choosing one of two tiles. No coordinates,
/// keybindings, paths, arbitrary callbacks, scripts or external destinations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixtureEffect {
    Apply,
    NoChange,
    Reject,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Idle,
    Authorized,
    Proposed,
    Submitted,
    Verified,
    Blocked,
    Failed,
    Cancelled,
    Expired,
    Unknown,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Authorized => "authorized",
            Self::Proposed => "proposed",
            Self::Submitted => "submitted",
            Self::Verified => "verified",
            Self::Blocked => "blocked",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
            Self::Unknown => "unknown",
        }
    }

    fn active(self) -> bool {
        matches!(self, Self::Authorized | Self::Proposed | Self::Submitted)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reject {
    TimeRegressed,
    InvalidDuration,
    Busy,
    WrongScope,
    NoPermit,
    StalePermit,
    WrongTarget,
    WrongPhase,
    StaleReading,
    AlreadySatisfied,
    AdapterRejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    NoApproval,
    ExplicitApproval,
    AcceptedProposal,
    AdapterAcknowledged,
    NoObservedChange,
    IndependentlyVerified,
    AlreadySatisfied,
    ProposalReadingStale,
    AdapterRejected,
    RevokedBeforeSubmission,
    RevokedAfterSubmission,
    ExpiredBeforeSubmission,
    ExpiredAfterSubmission,
}

/// Public evidence is deliberately distinct from the opaque reading token.
/// It cannot be passed back to the verifier as authorization.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ObservationEvidence {
    pub sequence: u64,
    pub observed_at_ms: u64,
    pub selected: Tile,
}

/// Immutable view of the current/last attempt, retained after terminal states.
/// Every timestamp is virtual fixture time, not wall-clock timing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Receipt {
    pub state: State,
    pub reason: Reason,
    pub target: Option<Tile>,
    pub approved_at_ms: Option<u64>,
    pub expires_at_ms: Option<u64>,
    pub proposed_at_ms: Option<u64>,
    pub baseline: Option<ObservationEvidence>,
    pub submitted_at_ms: Option<u64>,
    pub checked_after: Option<ObservationEvidence>,
    pub verified_at_ms: Option<u64>,
    pub finished_at_ms: Option<u64>,
}

impl Default for Receipt {
    fn default() -> Self {
        Self {
            state: State::Idle,
            reason: Reason::NoApproval,
            target: None,
            approved_at_ms: None,
            expires_at_ms: None,
            proposed_at_ms: None,
            baseline: None,
            submitted_at_ms: None,
            checked_after: None,
            verified_at_ms: None,
            finished_at_ms: None,
        }
    }
}

impl Receipt {
    pub fn submission_accepted(&self) -> bool {
        self.submitted_at_ms.is_some()
    }

    pub fn independently_verified(&self) -> bool {
        self.state == State::Verified && self.verified_at_ms.is_some()
    }
}

/// Opaque handles minted only by the fixture. Copying a handle does not grant
/// an additional operation, and handles cannot be forged from public fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permit {
    board: u64,
    generation: u64,
    target: Tile,
    issued: u64,
    deadline: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    board: u64,
    seq: u64,
    at: u64,
    selected: Tile,
}
impl Reading {
    pub fn evidence(self) -> ObservationEvidence {
        ObservationEvidence {
            sequence: self.seq,
            observed_at_ms: self.at,
            selected: self.selected,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Proposal {
    permit: Permit,
    before: Reading,
}
#[derive(Clone, Copy, Debug)]
struct Submission {
    proposal: Proposal,
    at: u64,
    last_read_seq: u64,
}

pub struct Sandbox {
    board: u64,
    generation: u64,
    now: u64,
    receipt: Receipt,
    selected: Tile,
    effect: FixtureEffect,
    permit: Option<Permit>,
    proposal: Option<Proposal>,
    submission: Option<Submission>,
    last_read: Option<Reading>,
    read_seq: u64,
    submitted: u64,
}

impl Sandbox {
    pub fn new(effect: FixtureEffect) -> Self {
        let mut candidate = NEXT_BOARD.load(Ordering::Relaxed);
        let board = loop {
            let next = candidate
                .checked_add(1)
                .expect("synthetic board id exhausted");
            match NEXT_BOARD.compare_exchange_weak(
                candidate,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break candidate,
                Err(current) => candidate = current,
            }
        };
        Self {
            board,
            generation: 0,
            now: 0,
            receipt: Receipt::default(),
            selected: Tile::Blue,
            effect,
            permit: None,
            proposal: None,
            submission: None,
            last_read: None,
            read_seq: 0,
            submitted: 0,
        }
    }

    pub fn state(&self) -> State {
        self.receipt.state
    }

    pub fn receipt(&self) -> Receipt {
        self.receipt
    }

    pub fn latest_evidence(&self) -> Option<ObservationEvidence> {
        self.last_read.map(Reading::evidence)
    }

    pub fn clock_ms(&self) -> u64 {
        self.now
    }

    /// Counts accepted simulated submissions only. Never treated as proof of
    /// the requested state change.
    pub fn submitted_count(&self) -> u64 {
        self.submitted
    }

    /// Deterministic fixture clock; no wall-clock latency is claimed.
    pub fn advance(&mut self, now: u64) -> Result<State, Reject> {
        if now < self.now {
            return Err(Reject::TimeRegressed);
        }
        self.now = now;
        if self.permit.is_some_and(|p| now >= p.deadline) {
            let (terminal, reason) = if self.state() == State::Submitted {
                (State::Unknown, Reason::ExpiredAfterSubmission)
            } else {
                (State::Expired, Reason::ExpiredBeforeSubmission)
            };
            self.finish(terminal, reason);
        }
        Ok(self.state())
    }

    /// Represents an explicit approval in the synthetic fixture. Exactly one
    /// target, one submission, a bounded deadline; another active grant
    /// cannot be silently replaced.
    pub fn approve(&mut self, now: u64, target: Tile, ttl_ms: u64) -> Result<Permit, Reject> {
        self.advance(now)?;
        if self.state().active() {
            return Err(Reject::Busy);
        }
        let deadline = now
            .checked_add(ttl_ms)
            .filter(|_| (1..=MAX_PERMIT_MS).contains(&ttl_ms))
            .ok_or(Reject::InvalidDuration)?;
        self.generation = self
            .generation
            .checked_add(1)
            .expect("generation exhausted");
        let permit = Permit {
            board: self.board,
            generation: self.generation,
            target,
            issued: now,
            deadline,
        };
        self.permit = Some(permit);
        self.receipt = Receipt {
            state: State::Authorized,
            reason: Reason::ExplicitApproval,
            target: Some(target),
            approved_at_ms: Some(now),
            expires_at_ms: Some(deadline),
            ..Receipt::default()
        };
        Ok(permit)
    }

    /// Independent observer samples actual simulated board state. Submission
    /// deliberately returns no observation or success verdict.
    pub fn observe(&mut self, now: u64) -> Result<Reading, Reject> {
        self.advance(now)?;
        self.read_seq = self.read_seq.checked_add(1).expect("reading id exhausted");
        let reading = Reading {
            board: self.board,
            seq: self.read_seq,
            at: now,
            selected: self.selected,
        };
        self.last_read = Some(reading);
        Ok(reading)
    }

    fn check_permit(&self, permit: Permit) -> Result<(), Reject> {
        if permit.board != self.board {
            return Err(Reject::WrongScope);
        }
        let active = self.permit.ok_or(Reject::NoPermit)?;
        if active != permit {
            return Err(Reject::StalePermit);
        }
        Ok(())
    }

    fn check_reading(&self, reading: Reading) -> Result<(), Reject> {
        if reading.board != self.board {
            return Err(Reject::WrongScope);
        }
        if self.last_read != Some(reading)
            || self
                .now
                .checked_sub(reading.at)
                .is_none_or(|age| age > MAX_READING_MS)
        {
            return Err(Reject::StaleReading);
        }
        Ok(())
    }

    /// Proposals cannot change the approved target or reuse a stale reading.
    /// A reading that is already at the target is not a successful action.
    pub fn propose(
        &mut self,
        now: u64,
        permit: Permit,
        target: Tile,
        before: Reading,
    ) -> Result<Proposal, Reject> {
        self.advance(now)?;
        self.check_permit(permit)?;
        if self.state() != State::Authorized {
            return Err(Reject::WrongPhase);
        }
        if target != permit.target {
            return Err(Reject::WrongTarget);
        }
        self.check_reading(before)?;
        if before.at < permit.issued {
            return Err(Reject::StaleReading);
        }
        self.receipt.baseline = Some(before.evidence());
        if before.selected == target {
            self.finish(State::Blocked, Reason::AlreadySatisfied);
            return Err(Reject::AlreadySatisfied);
        }
        let proposal = Proposal { permit, before };
        self.proposal = Some(proposal);
        self.receipt.state = State::Proposed;
        self.receipt.reason = Reason::AcceptedProposal;
        self.receipt.proposed_at_ms = Some(now);
        Ok(proposal)
    }

    /// Recheck the grant and the exact observation immediately before the
    /// synthetic adapter. Invalidating a proposal never moves a real cursor.
    pub fn submit(&mut self, now: u64, proposal: Proposal) -> Result<State, Reject> {
        self.advance(now)?;
        self.check_permit(proposal.permit)?;
        if self.state() != State::Proposed || self.proposal != Some(proposal) {
            return Err(Reject::WrongPhase);
        }
        if let Err(error) = self.check_reading(proposal.before) {
            self.finish(State::Blocked, Reason::ProposalReadingStale);
            return Err(error);
        }
        match self.effect {
            FixtureEffect::Apply => self.selected = proposal.permit.target,
            FixtureEffect::NoChange => {}
            FixtureEffect::Reject => {
                self.finish(State::Failed, Reason::AdapterRejected);
                return Err(Reject::AdapterRejected);
            }
        }
        self.submitted = self
            .submitted
            .checked_add(1)
            .expect("submission count exhausted");
        self.submission = Some(Submission {
            proposal,
            at: now,
            last_read_seq: self.read_seq,
        });
        self.receipt.state = State::Submitted;
        self.receipt.reason = Reason::AdapterAcknowledged;
        self.receipt.submitted_at_ms = Some(now);
        Ok(self.state())
    }

    /// Require a genuinely later, current observation after submission.
    /// Acknowledgement, baseline readings and unchanged state prove nothing.
    pub fn verify(
        &mut self,
        now: u64,
        proposal: Proposal,
        after: Reading,
    ) -> Result<State, Reject> {
        self.advance(now)?;
        self.check_permit(proposal.permit)?;
        let submission = self
            .submission
            .filter(|s| self.state() == State::Submitted && s.proposal == proposal)
            .ok_or(Reject::WrongPhase)?;
        self.check_reading(after)?;
        if after.seq <= submission.last_read_seq || after.at <= submission.at {
            return Err(Reject::StaleReading);
        }
        self.receipt.checked_after = Some(after.evidence());
        if after.selected == proposal.permit.target && after.selected != proposal.before.selected {
            self.receipt.verified_at_ms = Some(now);
            self.finish(State::Verified, Reason::IndependentlyVerified);
        } else {
            self.receipt.reason = Reason::NoObservedChange;
        }
        Ok(self.state())
    }

    /// Emergency stop/takeover revokes the grant synchronously in this fixture.
    /// If already submitted, we cannot promise rollback or verification.
    pub fn revoke(&mut self, now: u64) -> Result<State, Reject> {
        // Stop must still work if a caller supplies a regressed clock.
        // Keep the monotonic clock rather than refusing the emergency stop.
        self.advance(now.max(self.now))?;
        match self.state() {
            State::Authorized | State::Proposed => {
                self.finish(State::Cancelled, Reason::RevokedBeforeSubmission)
            }
            State::Submitted => self.finish(State::Unknown, Reason::RevokedAfterSubmission),
            _ => {}
        }
        Ok(self.state())
    }

    fn finish(&mut self, state: State, reason: Reason) {
        self.permit = None;
        self.proposal = None;
        self.submission = None;
        self.receipt.state = state;
        self.receipt.reason = reason;
        self.receipt.finished_at_ms = Some(self.now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn planned(effect: FixtureEffect) -> (Sandbox, Permit, Reading, Proposal) {
        let mut board = Sandbox::new(effect);
        let permit = board.approve(10, Tile::Green, 1_000).unwrap();
        let before = board.observe(20).unwrap();
        let plan = board.propose(30, permit, Tile::Green, before).unwrap();
        (board, permit, before, plan)
    }

    #[test]
    fn terminal_receipt_retains_only_valid_independent_evidence() {
        let (mut board, _, before, plan) = planned(FixtureEffect::Apply);
        let proposed = board.receipt();
        assert_eq!(proposed.baseline, Some(before.evidence()));
        assert!(!proposed.submission_accepted() && !proposed.independently_verified());
        assert_eq!(proposed.proposed_at_ms, Some(30));
        board.submit(40, plan).unwrap();
        assert!(board.receipt().submission_accepted());
        assert!(!board.receipt().independently_verified());
        assert_eq!(board.receipt().checked_after, None);
        let same_tick = board.observe(40).unwrap();
        assert_eq!(board.verify(40, plan, same_tick), Err(Reject::StaleReading));
        assert_eq!(board.receipt().checked_after, None);
        let later = board.observe(41).unwrap();
        board.verify(42, plan, later).unwrap();
        let verified = board.receipt();
        assert!(verified.independently_verified());
        assert_eq!(verified.reason, Reason::IndependentlyVerified);
        assert_eq!(verified.submitted_at_ms, Some(40));
        assert_eq!(verified.verified_at_ms, Some(42));
        assert_eq!(verified.finished_at_ms, Some(42));
        assert_eq!(verified.checked_after, Some(later.evidence()));
        assert_eq!(board.verify(43, plan, later), Err(Reject::NoPermit));
        assert_eq!(board.receipt(), verified);
        let json = serde_json::to_string(&verified).unwrap();
        assert!(
            !json.contains("generation") && !json.contains("board") && !json.contains("permit")
        );
        board.approve(44, Tile::Blue, 100).unwrap();
        let next = board.receipt();
        assert_eq!(next.baseline, None);
        assert_eq!(next.checked_after, None);
        assert!(!next.submission_accepted() && !next.independently_verified());
    }

    #[test]
    fn timeout_and_revocation_keep_acknowledgement_without_inventing_verification() {
        let (mut board, _, _, plan) = planned(FixtureEffect::NoChange);
        board.submit(40, plan).unwrap();
        let after = board.observe(41).unwrap();
        board.verify(42, plan, after).unwrap();
        assert_eq!(board.receipt().reason, Reason::NoObservedChange);
        board.advance(1010).unwrap();
        let receipt = board.receipt();
        assert_eq!(receipt.reason, Reason::ExpiredAfterSubmission);
        assert_eq!(receipt.checked_after, Some(after.evidence()));
        assert!(receipt.submission_accepted() && !receipt.independently_verified());
        let (mut board, _, _, plan) = planned(FixtureEffect::Apply);
        board.submit(40, plan).unwrap();
        board.revoke(41).unwrap();
        assert_eq!(board.receipt().reason, Reason::RevokedAfterSubmission);
        assert_eq!(board.receipt().checked_after, None);
        assert_eq!(board.receipt().verified_at_ms, None);
        let (mut board, _, _, _) = planned(FixtureEffect::Apply);
        board.revoke(31).unwrap();
        assert_eq!(board.receipt().reason, Reason::RevokedBeforeSubmission);
        assert!(!board.receipt().submission_accepted());
    }

    #[test]
    fn acceptance_and_independent_observation_are_distinct() {
        let (mut board, _, before, plan) = planned(FixtureEffect::Apply);
        assert_eq!(board.state(), State::Proposed);
        assert_eq!(board.submitted_count(), 0);
        assert_eq!(board.verify(30, plan, before), Err(Reject::WrongPhase));
        assert_eq!(board.submit(40, plan), Ok(State::Submitted));
        assert_eq!(board.submit(40, plan), Err(Reject::WrongPhase));
        assert_eq!(board.submitted_count(), 1);
        assert_eq!(board.verify(40, plan, before), Err(Reject::StaleReading));
        let same_tick = board.observe(40).unwrap();
        assert_eq!(board.verify(40, plan, same_tick), Err(Reject::StaleReading));
        let after = board.observe(41).unwrap();
        assert_eq!(board.verify(41, plan, after), Ok(State::Verified));
        assert_eq!(board.verify(42, plan, after), Err(Reject::NoPermit));
        assert_eq!(board.revoke(43), Ok(State::Verified));
        assert_eq!(board.submitted_count(), 1);
    }

    #[test]
    fn explicit_one_target_only_and_foreign_or_old_handles_do_not_authorize() {
        let mut board = Sandbox::new(FixtureEffect::Apply);
        let foreign = Sandbox::new(FixtureEffect::Apply)
            .approve(0, Tile::Green, 100)
            .unwrap();
        let before = board.observe(0).unwrap();
        assert_eq!(
            board.propose(0, foreign, Tile::Green, before),
            Err(Reject::WrongScope)
        );
        assert_eq!(
            board.approve(0, Tile::Green, 0),
            Err(Reject::InvalidDuration)
        );
        assert_eq!(
            board.approve(0, Tile::Green, MAX_PERMIT_MS + 1),
            Err(Reject::InvalidDuration)
        );
        let permit = board.approve(1, Tile::Green, 100).unwrap();
        assert_eq!(board.approve(2, Tile::Blue, 100), Err(Reject::Busy));
        assert_eq!(
            board.propose(2, permit, Tile::Green, before),
            Err(Reject::StaleReading)
        );
        let before = board.observe(2).unwrap();
        assert_eq!(
            board.propose(2, permit, Tile::Blue, before),
            Err(Reject::WrongTarget)
        );
        assert_eq!(board.revoke(3), Ok(State::Cancelled));
        let next = board.approve(4, Tile::Green, 100).unwrap();
        let before = board.observe(4).unwrap();
        assert_eq!(
            board.propose(4, permit, Tile::Green, before),
            Err(Reject::StalePermit)
        );
        let plan = board.propose(4, next, Tile::Green, before).unwrap();
        assert_eq!(board.revoke(0), Ok(State::Cancelled));
        assert_eq!(board.submit(6, plan), Err(Reject::NoPermit));
        assert_eq!(board.submitted_count(), 0);
    }

    #[test]
    fn expired_changed_and_forged_observations_never_dispatch() {
        let (mut board, _, _, plan) = planned(FixtureEffect::Apply);
        assert_eq!(board.submit(521, plan), Err(Reject::StaleReading));
        assert_eq!(board.state(), State::Blocked);
        assert_eq!(board.submitted_count(), 0);
        let (mut board, _, _, plan) = planned(FixtureEffect::Apply);
        board.observe(31).unwrap();
        assert_eq!(board.submit(32, plan), Err(Reject::StaleReading));
        assert_eq!(board.submitted_count(), 0);
        let (mut board, _, _, plan) = planned(FixtureEffect::Apply);
        assert_eq!(board.submit(1010, plan), Err(Reject::NoPermit));
        assert_eq!(board.state(), State::Expired);
        assert_eq!(board.advance(999), Err(Reject::TimeRegressed));
        let mut board = Sandbox::new(FixtureEffect::Apply);
        let permit = board.approve(1, Tile::Green, 100).unwrap();
        let reading = board.observe(2).unwrap();
        let forged = Reading {
            selected: Tile::Green,
            ..reading
        };
        assert_eq!(
            board.propose(3, permit, Tile::Green, forged),
            Err(Reject::StaleReading)
        );
        let foreign_read = Sandbox::new(FixtureEffect::Apply).observe(3).unwrap();
        assert_eq!(
            board.propose(3, permit, Tile::Green, foreign_read),
            Err(Reject::WrongScope)
        );
        assert_eq!(board.submitted_count(), 0);
    }

    #[test]
    fn adapter_failure_no_change_and_takeover_never_claim_success() {
        let (mut board, _, _, plan) = planned(FixtureEffect::Reject);
        assert_eq!(board.submit(40, plan), Err(Reject::AdapterRejected));
        assert_eq!(board.state(), State::Failed);
        assert_eq!(board.submitted_count(), 0);
        let (mut board, _, _, plan) = planned(FixtureEffect::NoChange);
        assert_eq!(board.submit(40, plan), Ok(State::Submitted));
        let after = board.observe(50).unwrap();
        assert_eq!(board.verify(50, plan, after), Ok(State::Submitted));
        assert_eq!(board.advance(1010), Ok(State::Unknown));
        assert_eq!(board.verify(1011, plan, after), Err(Reject::NoPermit));
        let (mut board, _, _, plan) = planned(FixtureEffect::Apply);
        assert_eq!(board.submit(40, plan), Ok(State::Submitted));
        assert_eq!(board.revoke(41), Ok(State::Unknown));
        let after = board.observe(42).unwrap();
        assert_eq!(board.verify(42, plan, after), Err(Reject::NoPermit));
        assert_eq!(board.submitted_count(), 1);
        let already = board.approve(43, Tile::Green, 100).unwrap();
        let after = board.observe(44).unwrap();
        assert_eq!(
            board.propose(45, already, Tile::Green, after),
            Err(Reject::AlreadySatisfied)
        );
        assert_eq!(board.state(), State::Blocked);
        assert_eq!(board.receipt().reason, Reason::AlreadySatisfied);
        assert_eq!(board.receipt().baseline, Some(after.evidence()));
        assert!(!board.receipt().submission_accepted());
        assert_eq!(board.submitted_count(), 1);
    }
}
