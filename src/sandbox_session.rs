//! Bounded stdin-only walkthrough of the synthetic M5 board. Commands never
//! accept a destination, shell expression, game action, screen or device.
use crate::sandbox::{
    FixtureEffect, ObservationEvidence, Permit, Proposal, Reading, Receipt, Reject, Sandbox, Tile,
};
use serde::Serialize;
use std::io::{self, BufRead, Read, Write};

const MAX_INPUT_BYTES: usize = 160;
const MAX_COMMANDS: u64 = 128;
const MAX_TICK_MS: u64 = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Approve(Tile, u64),
    Observe,
    Propose(Tile),
    Submit,
    Verify,
    Tick(u64),
    Cancel,
    Status,
    Quit,
}

impl Command {
    fn parse(line: &str) -> Option<Self> {
        let mut words = line.split_ascii_whitespace();
        let tile = |word| match word {
            "blue" => Some(Tile::Blue),
            "green" => Some(Tile::Green),
            _ => None,
        };
        let command = match words.next()? {
            "approve" => Self::Approve(tile(words.next()?)?, words.next()?.parse().ok()?),
            "observe" => Self::Observe,
            "propose" => Self::Propose(tile(words.next()?)?),
            "submit" => Self::Submit,
            "verify" => Self::Verify,
            "tick" => Self::Tick(words.next()?.parse().ok()?),
            "cancel" => Self::Cancel,
            "status" => Self::Status,
            "quit" => Self::Quit,
            _ => return None,
        };
        words.next().is_none().then_some(command)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Approve(..) => "approve",
            Self::Observe => "observe",
            Self::Propose(..) => "propose",
            Self::Submit => "submit",
            Self::Verify => "verify",
            Self::Tick(..) => "tick",
            Self::Cancel => "cancel",
            Self::Status => "status",
            Self::Quit => "quit",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "reason", rename_all = "snake_case")]
enum Fault {
    InvalidCommand,
    MissingPermit,
    MissingReading,
    MissingProposal,
    InvalidTick,
    InputLimit,
    CommandLimit,
    Rejected(Reject),
}

impl From<Reject> for Fault {
    fn from(error: Reject) -> Self {
        Self::Rejected(error)
    }
}

struct Session {
    board: Sandbox,
    permit: Option<Permit>,
    reading: Option<Reading>,
    proposal: Option<Proposal>,
}

impl Session {
    fn new(effect: FixtureEffect) -> Self {
        Self {
            board: Sandbox::new(effect),
            permit: None,
            reading: None,
            proposal: None,
        }
    }

    fn command(&mut self, command: Command) -> Result<(), Fault> {
        let now = self.board.clock_ms();
        match command {
            Command::Approve(target, ttl) => {
                let permit = self.board.approve(now, target, ttl)?;
                self.permit = Some(permit);
                self.reading = None;
                self.proposal = None;
            }
            Command::Observe => self.reading = Some(self.board.observe(now)?),
            Command::Propose(target) => {
                self.proposal = Some(self.board.propose(
                    now,
                    self.permit.ok_or(Fault::MissingPermit)?,
                    target,
                    self.reading.ok_or(Fault::MissingReading)?,
                )?);
            }
            Command::Submit => {
                self.board
                    .submit(now, self.proposal.ok_or(Fault::MissingProposal)?)?;
            }
            Command::Verify => {
                self.board.verify(
                    now,
                    self.proposal.ok_or(Fault::MissingProposal)?,
                    self.reading.ok_or(Fault::MissingReading)?,
                )?;
            }
            Command::Tick(ms) => {
                let next = now
                    .checked_add(ms)
                    .filter(|_| (1..=MAX_TICK_MS).contains(&ms))
                    .ok_or(Fault::InvalidTick)?;
                self.board.advance(next)?;
            }
            Command::Cancel | Command::Quit => {
                self.board.revoke(now)?;
            }
            Command::Status => {}
        }
        Ok(())
    }

    fn stop(&mut self) {
        // Always uses the actual monotonic fixture clock.
        self.board
            .revoke(self.board.clock_ms())
            .expect("fixture stop");
    }
}

#[derive(Serialize)]
struct Event {
    schema: &'static str,
    synthetic: bool,
    index: u64,
    event: &'static str,
    virtual_ms: u64,
    ok: bool,
    error: Option<Fault>,
    receipt: Receipt,
    latest_observation: Option<ObservationEvidence>,
    submission_accepted: bool,
    independently_verified: bool,
    total_submissions: u64,
}

fn emit(
    output: &mut impl Write,
    session: &Session,
    index: u64,
    name: &'static str,
    error: Option<Fault>,
) -> io::Result<()> {
    let readback = crate::adapter::ReadOnlyAdapter::sandbox()
        .observe_sandbox(&session.board)
        .map_err(|error| io::Error::other(format!("synthetic readback rejected: {error:?}")))?;
    let receipt = readback.receipt;
    let event = Event {
        schema: "xideng-sandbox-session/1",
        synthetic: true,
        index,
        event: name,
        virtual_ms: readback.virtual_ms,
        ok: error.is_none(),
        error,
        receipt,
        latest_observation: readback.latest_observation,
        submission_accepted: receipt.submission_accepted(),
        independently_verified: receipt.independently_verified(),
        total_submissions: readback.total_submissions,
    };
    serde_json::to_writer(&mut *output, &event).map_err(io::Error::other)?;
    output.write_all(b"\n")?;
    output.flush()
}

/// JSON Lines output is independently readable after every command. EOF,
/// quit and resource-limit termination always revoke before the final event.
/// A malformed command never executes or is reflected into output.
pub fn run_session(
    mut input: impl BufRead,
    mut output: impl Write,
    effect: FixtureEffect,
) -> io::Result<()> {
    let mut session = Session::new(effect);
    emit(&mut output, &session, 0, "start", None)?;
    for index in 1..=MAX_COMMANDS {
        let mut bytes = Vec::with_capacity(MAX_INPUT_BYTES + 1);
        let read = (&mut input)
            .take((MAX_INPUT_BYTES + 1) as u64)
            .read_until(b'\n', &mut bytes)?;
        if read == 0 {
            session.stop();
            return emit(&mut output, &session, index, "eof", None);
        }
        if read > MAX_INPUT_BYTES {
            session.stop();
            return emit(
                &mut output,
                &session,
                index,
                "limit",
                Some(Fault::InputLimit),
            );
        }
        let Some(command) = std::str::from_utf8(&bytes).ok().and_then(Command::parse) else {
            emit(
                &mut output,
                &session,
                index,
                "invalid",
                Some(Fault::InvalidCommand),
            )?;
            continue;
        };
        let error = session.command(command).err();
        emit(&mut output, &session, index, command.label(), error)?;
        if command == Command::Quit {
            return Ok(());
        }
    }
    session.stop();
    emit(
        &mut output,
        &session,
        MAX_COMMANDS + 1,
        "limit",
        Some(Fault::CommandLimit),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn script(bytes: &[u8], effect: FixtureEffect) -> Vec<Value> {
        let mut output = Vec::new();
        run_session(bytes, &mut output, effect).unwrap();
        String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn malformed_input_is_not_echoed_and_cannot_authorize() {
        let events = script(
            b"approve green 100 extra\nsubmit\ninvalid-payload-123\n\xff\nstatus\nquit\n",
            FixtureEffect::Apply,
        );
        assert_eq!(events[0]["receipt"]["state"], "idle");
        assert_eq!(events[1]["error"]["kind"], "invalid_command");
        assert_eq!(events[2]["error"]["kind"], "missing_proposal");
        assert!(events.iter().all(|event| event["total_submissions"] == 0));
        assert!(
            !serde_json::to_string(&events)
                .unwrap()
                .contains("invalid-payload-123")
        );
    }

    #[test]
    fn invalid_grant_target_or_clock_never_increases_authority() {
        let events = script(b"approve green 0\napprove green 100\npropose green\ntick 0\ntick 5001\nobserve\npropose blue\nstatus\ncancel\nquit\n", FixtureEffect::Apply);
        assert_eq!(events[1]["error"]["reason"], "invalid_duration");
        assert_eq!(events[3]["error"]["kind"], "missing_reading");
        assert_eq!(events[4]["error"]["kind"], "invalid_tick");
        assert_eq!(events[5]["error"]["kind"], "invalid_tick");
        assert_eq!(events[7]["error"]["reason"], "wrong_target");
        assert_eq!(events[8]["receipt"]["target"], "green");
        assert_eq!(events[8]["virtual_ms"], 0);
        assert_eq!(events.last().unwrap()["receipt"]["state"], "cancelled");
        assert!(events.iter().all(|event| event["total_submissions"] == 0));
    }

    #[test]
    fn resource_limit_and_eof_revoke_without_automatic_recovery() {
        let mut oversized = b"approve green 100\n".to_vec();
        oversized.extend(vec![b'x'; MAX_INPUT_BYTES + 1]);
        let results = script(&oversized, FixtureEffect::Apply);
        let last = results.last().unwrap();
        assert_eq!(last["error"]["kind"], "input_limit");
        assert_eq!(last["receipt"]["state"], "cancelled");
        let mut excessive = "approve green 100\n".to_string();
        excessive.push_str(&"status\n".repeat(MAX_COMMANDS as usize));
        let results = script(excessive.as_bytes(), FixtureEffect::Apply);
        assert_eq!(results.len(), MAX_COMMANDS as usize + 2);
        let last = results.last().unwrap();
        assert_eq!(last["error"]["kind"], "command_limit");
        assert_eq!(last["receipt"]["state"], "cancelled");
        let results = script(
            b"approve green 100\nobserve\npropose green\nsubmit\n",
            FixtureEffect::Apply,
        );
        let last = results.last().unwrap();
        assert_eq!(last["event"], "eof");
        assert_eq!(last["receipt"]["state"], "unknown");
        assert_eq!(last["submission_accepted"], true);
        assert_eq!(last["independently_verified"], false);
    }

    #[test]
    fn explicit_virtual_tick_and_receipt_do_not_confuse_old_and_new_observations() {
        let events = script(b"approve green 100\nobserve\npropose green\nsubmit\nverify\ntick 1\nobserve\nverify\nquit\n", FixtureEffect::Apply);
        let submitted = &events[4];
        assert_eq!(submitted["receipt"]["state"], "submitted");
        assert_eq!(submitted["latest_observation"]["selected"], "blue");
        assert!(submitted["receipt"]["checked_after"].is_null());
        assert_eq!(events[5]["error"]["reason"], "stale_reading");
        let verified = &events[8];
        assert_eq!(verified["receipt"]["state"], "verified");
        assert_eq!(verified["receipt"]["checked_after"]["selected"], "green");
        assert_eq!(verified["receipt"]["submitted_at_ms"], 0);
        assert_eq!(verified["receipt"]["verified_at_ms"], 1);
        assert_eq!(verified["independently_verified"], true);
        assert_eq!(events.last().unwrap()["total_submissions"], 1);
    }
}
