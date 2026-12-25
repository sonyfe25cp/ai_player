//! Offline authorization/receipt experiment for a two-tile synthetic board.
//! This module is deliberately incapable of OS input, game-client access,
//! network calls or model invocation. Its clock and actuator are fixture-only.
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_PERMIT_MS: u64 = 5_000;
const MAX_READING_MS: u64 = 500;
static NEXT_BOARD: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    state: State,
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
            state: State::Idle,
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
        self.state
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
            let terminal = if self.state == State::Submitted {
                State::Unknown
            } else {
                State::Expired
            };
            self.finish(terminal);
        }
        Ok(self.state)
    }

    /// Represents an explicit approval in the synthetic fixture. Exactly one
    /// target, one submission, a bounded deadline; another active grant
    /// cannot be silently replaced.
    pub fn approve(&mut self, now: u64, target: Tile, ttl_ms: u64) -> Result<Permit, Reject> {
        self.advance(now)?;
        if self.state.active() {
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
        self.state = State::Authorized;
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
        if self.state != State::Authorized {
            return Err(Reject::WrongPhase);
        }
        if target != permit.target {
            return Err(Reject::WrongTarget);
        }
        self.check_reading(before)?;
        if before.at < permit.issued {
            return Err(Reject::StaleReading);
        }
        if before.selected == target {
            self.finish(State::Blocked);
            return Err(Reject::AlreadySatisfied);
        }
        let proposal = Proposal { permit, before };
        self.proposal = Some(proposal);
        self.state = State::Proposed;
        Ok(proposal)
    }

    /// Recheck the grant and the exact observation immediately before the
    /// synthetic adapter. Invalidating a proposal never moves a real cursor.
    pub fn submit(&mut self, now: u64, proposal: Proposal) -> Result<State, Reject> {
        self.advance(now)?;
        self.check_permit(proposal.permit)?;
        if self.state != State::Proposed || self.proposal != Some(proposal) {
            return Err(Reject::WrongPhase);
        }
        if let Err(error) = self.check_reading(proposal.before) {
            self.finish(State::Blocked);
            return Err(error);
        }
        match self.effect {
            FixtureEffect::Apply => self.selected = proposal.permit.target,
            FixtureEffect::NoChange => {}
            FixtureEffect::Reject => {
                self.finish(State::Failed);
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
        self.state = State::Submitted;
        Ok(self.state)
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
            .filter(|s| self.state == State::Submitted && s.proposal == proposal)
            .ok_or(Reject::WrongPhase)?;
        self.check_reading(after)?;
        if after.seq <= submission.last_read_seq || after.at <= submission.at {
            return Err(Reject::StaleReading);
        }
        if after.selected == proposal.permit.target && after.selected != proposal.before.selected {
            self.finish(State::Verified);
        }
        Ok(self.state)
    }

    /// Emergency stop/takeover revokes the grant synchronously in this fixture.
    /// If already submitted, we cannot promise rollback or verification.
    pub fn revoke(&mut self, now: u64) -> Result<State, Reject> {
        // Stop must still work if a caller supplies a regressed clock.
        // Keep the monotonic clock rather than refusing the emergency stop.
        self.advance(now.max(self.now))?;
        match self.state {
            State::Authorized | State::Proposed => self.finish(State::Cancelled),
            State::Submitted => self.finish(State::Unknown),
            _ => {}
        }
        Ok(self.state)
    }

    fn finish(&mut self, state: State) {
        self.permit = None;
        self.proposal = None;
        self.submission = None;
        self.state = state;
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
        assert_eq!(board.submitted_count(), 1);
    }
}
