//! Read-only adapter boundary. A loaded game pack describes data and never
//! proves the installed client build, device support or permission to act.
use crate::{
    knowledge::{self, GameInfo, KnowledgeScope, SearchReport},
    model::{self, Observation, Recognition},
    sandbox::{ObservationEvidence, Receipt, Sandbox},
};
use serde::Serialize;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AdapterKind {
    WowForever,
    GenericPack,
    SyntheticBoard,
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    OcrEntityMatching,
    VersionedKnowledgeLookup,
    PackMapAliases,
    WowHudLayout,
    ConfirmedMapLevelTimeline,
    SyntheticReceiptReadback,
}

#[derive(Clone, Debug, Serialize)]
pub struct Descriptor {
    pub id: String,
    pub kind: AdapterKind,
    pub available: bool,
    pub pack: Option<GameInfo>,
    pub capabilities: Vec<Capability>,
    /// This adapter has no dispatch method, not an entitlement flag.
    pub input_dispatch: bool,
    pub installed_client_verified: bool,
    pub synthetic: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdapterError {
    UnknownGame,
    WrongSource,
    WrongGame,
    InvalidObservation,
    InvalidQuery,
    VersionMismatch,
    RevisionMismatch,
}

/// Whether the explicitly enabled loopback service was consulted for this
/// sample. Input or authorization cannot be conveyed by any reply.
pub enum LoopbackReply {
    Skipped,
    Unavailable,
    Returned(Recognition),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecognitionRoute {
    Local,
    LoopbackConfirmed,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopbackCheck {
    Skipped,
    Unavailable,
    Disagreed,
    Confirmed,
    InvalidObservation,
}

#[derive(Debug)]
pub struct RecognitionResolution {
    pub result: Recognition,
    pub route: RecognitionRoute,
    pub check: LoopbackCheck,
}

const RETRY_INTERVAL: Duration = Duration::from_secs(5);

/// Capture-session-local retry pacing. A failed optional service must not
/// consume the recognition budget on every frame. Never enables a service.
#[derive(Default)]
pub struct LoopbackCooldown {
    retry_after: Option<Instant>,
}

impl LoopbackCooldown {
    pub fn ready(&self, now: Instant) -> bool {
        self.retry_after.is_none_or(|deadline| now >= deadline)
    }

    pub fn note(&mut self, now: Instant, check: LoopbackCheck) {
        match check {
            LoopbackCheck::Unavailable | LoopbackCheck::Disagreed => {
                self.retry_after = now.checked_add(RETRY_INTERVAL);
            }
            LoopbackCheck::Confirmed => self.retry_after = None,
            LoopbackCheck::Skipped | LoopbackCheck::InvalidObservation => {}
        }
    }
}

enum Source {
    Pack(KnowledgeScope),
    SyntheticBoard,
}

pub struct ReadOnlyAdapter {
    game: Option<String>,
    source: Source,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct SandboxReadback {
    pub synthetic: bool,
    pub virtual_ms: u64,
    pub receipt: Receipt,
    pub latest_observation: Option<ObservationEvidence>,
    pub total_submissions: u64,
}

impl ReadOnlyAdapter {
    pub fn for_game(game: &str) -> Self {
        Self::from_scope(knowledge::scope(game))
    }

    pub(crate) fn from_scope(scope: KnowledgeScope) -> Self {
        Self {
            game: Some(scope.game().to_owned()),
            source: Source::Pack(scope),
        }
    }

    /// Separate namespace; never shadows a user-supplied knowledge pack id.
    pub fn sandbox() -> Self {
        Self {
            game: None,
            source: Source::SyntheticBoard,
        }
    }

    pub fn kind(&self) -> AdapterKind {
        match &self.source {
            Source::SyntheticBoard => AdapterKind::SyntheticBoard,
            Source::Pack(scope) => match scope.info() {
                None => AdapterKind::Unsupported,
                Some(info) if info.game == model::GAME => AdapterKind::WowForever,
                Some(_) => AdapterKind::GenericPack,
            },
        }
    }

    pub fn pack_info(&self) -> Option<&GameInfo> {
        match &self.source {
            Source::Pack(scope) => scope.info(),
            Source::SyntheticBoard => None,
        }
    }

    /// Preserve the existing capture recognizer's empty-result fallback when
    /// the current observation is invalid or unsupported.
    pub fn recognize_or_empty(&self, observation: &Observation) -> Recognition {
        self.recognize_ocr(observation, None, None)
            .unwrap_or_else(|_| Recognition {
                revision: String::new(),
                matches: vec![],
            })
    }

    pub fn descriptor(&self) -> Descriptor {
        let kind = self.kind();
        let (id, pack) = match &self.source {
            Source::Pack(scope) => (
                format!("game:{}", self.game.as_deref().unwrap_or_default()),
                scope.info().cloned(),
            ),
            Source::SyntheticBoard => ("sandbox:two-tile".into(), None),
        };
        let capabilities = match kind {
            AdapterKind::WowForever => vec![
                Capability::OcrEntityMatching,
                Capability::VersionedKnowledgeLookup,
                Capability::PackMapAliases,
                Capability::WowHudLayout,
                Capability::ConfirmedMapLevelTimeline,
            ],
            AdapterKind::GenericPack => vec![
                Capability::OcrEntityMatching,
                Capability::VersionedKnowledgeLookup,
                Capability::PackMapAliases,
            ],
            AdapterKind::SyntheticBoard => vec![Capability::SyntheticReceiptReadback],
            AdapterKind::Unsupported => vec![],
        };
        Descriptor {
            id,
            kind,
            available: kind != AdapterKind::Unsupported,
            pack,
            capabilities,
            input_dispatch: false,
            installed_client_verified: false,
            synthetic: kind == AdapterKind::SyntheticBoard,
        }
    }

    /// Recognition and lookup share the exact immutable pack reference. An
    /// observation from another game, unknown game or mismatched declared
    /// edition/revision is rejected rather than falling back to WoW.
    pub fn recognize_ocr(
        &self,
        observation: &Observation,
        expected_version: Option<&str>,
        expected_revision: Option<&str>,
    ) -> Result<Recognition, AdapterError> {
        let Source::Pack(scope) = &self.source else {
            return Err(AdapterError::WrongSource);
        };
        if self.game.as_deref() != Some(observation.game.as_str()) {
            return Err(AdapterError::WrongGame);
        }
        if !observation.bounded() {
            return Err(AdapterError::InvalidObservation);
        }
        let info = scope.info().ok_or(AdapterError::UnknownGame)?;
        if expected_version.is_some_and(|version| version != info.version) {
            return Err(AdapterError::VersionMismatch);
        }
        if expected_revision.is_some_and(|revision| revision != info.revision) {
            return Err(AdapterError::RevisionMismatch);
        }
        scope
            .recognize_observation(observation)
            .ok_or(AdapterError::UnknownGame)
    }

    /// Local pinned recognition is authoritative. A configured optional
    /// loopback service can confirm the exact same sample, but may not inject,
    /// omit, relabel or replace evidence with the same revision string.
    /// The returned values are always from the local pack.
    pub fn resolve_ocr(
        &self,
        observation: &Observation,
        reply: LoopbackReply,
    ) -> RecognitionResolution {
        let Ok(result) = self.recognize_ocr(observation, None, None) else {
            return RecognitionResolution {
                result: Recognition {
                    revision: String::new(),
                    matches: Vec::new(),
                },
                route: RecognitionRoute::Unknown,
                check: LoopbackCheck::InvalidObservation,
            };
        };
        let check = match reply {
            LoopbackReply::Skipped => LoopbackCheck::Skipped,
            LoopbackReply::Unavailable => LoopbackCheck::Unavailable,
            LoopbackReply::Returned(other) if other == result => LoopbackCheck::Confirmed,
            LoopbackReply::Returned(_) => LoopbackCheck::Disagreed,
        };
        RecognitionResolution {
            result,
            route: if check == LoopbackCheck::Confirmed {
                RecognitionRoute::LoopbackConfirmed
            } else {
                RecognitionRoute::Local
            },
            check,
        }
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<SearchReport, AdapterError> {
        let Source::Pack(scope) = &self.source else {
            return Err(AdapterError::WrongSource);
        };
        if scope.info().is_none() {
            return Err(AdapterError::UnknownGame);
        }
        if query.trim().is_empty() || query.len() > 8192 || !(1..=16).contains(&limit) {
            return Err(AdapterError::InvalidQuery);
        }
        // Always the normal spoiler-safe scope; explicit local disclosure is
        // handled by its separate existing endpoint, not this adapter.
        Ok(scope.search(query, limit))
    }

    /// Observe a synthetic board without sampling it, issuing a permit, or
    /// dispatching anything. Readback is an immutable projection of evidence.
    pub fn observe_sandbox(&self, board: &Sandbox) -> Result<SandboxReadback, AdapterError> {
        if !matches!(self.source, Source::SyntheticBoard) {
            return Err(AdapterError::WrongSource);
        }
        Ok(SandboxReadback {
            synthetic: true,
            virtual_ms: board.clock_ms(),
            receipt: board.receipt(),
            latest_observation: board.latest_evidence(),
            total_submissions: board.submitted_count(),
        })
    }
}

pub fn descriptors() -> Vec<Descriptor> {
    let mut list = knowledge::scopes()
        .into_iter()
        .map(|scope| ReadOnlyAdapter::from_scope(scope).descriptor())
        .collect::<Vec<_>>();
    list.push(ReadOnlyAdapter::sandbox().descriptor());
    list
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::{FixtureEffect, State, Tile};

    fn wow() -> Observation {
        Observation {
            game: model::GAME.into(),
            minimap: "艾尔文森林".into(),
            tracker: String::new(),
            target: String::new(),
        }
    }

    #[test]
    fn adapter_refuses_unknown_scope_mismatch_and_oversize_instead_of_guessing() {
        let adapter = ReadOnlyAdapter::for_game(model::GAME);
        let descriptor = adapter.descriptor();
        assert_eq!(descriptor.kind, AdapterKind::WowForever);
        assert!(
            descriptor.available
                && !descriptor.input_dispatch
                && !descriptor.installed_client_verified
        );
        let observation = wow();
        let info = descriptor.pack.unwrap();
        let result = adapter
            .recognize_ocr(&observation, Some(&info.version), Some(&info.revision))
            .unwrap();
        assert!(result.matches.iter().any(|e| e.name == "艾尔文森林"));
        assert_eq!(result.revision, info.revision);
        assert_eq!(
            adapter
                .search("艾尔文森林", 1)
                .unwrap()
                .pack
                .unwrap()
                .revision,
            result.revision
        );
        assert!(matches!(
            adapter.recognize_ocr(&observation, Some("wrong"), None),
            Err(AdapterError::VersionMismatch)
        ));
        assert!(matches!(
            adapter.recognize_ocr(&observation, None, Some("wrong")),
            Err(AdapterError::RevisionMismatch)
        ));
        let other = Observation {
            game: "unknown".into(),
            ..wow()
        };
        assert!(matches!(
            adapter.recognize_ocr(&other, None, None),
            Err(AdapterError::WrongGame)
        ));
        let unknown = ReadOnlyAdapter::for_game("unknown");
        assert!(!unknown.descriptor().available && unknown.descriptor().capabilities.is_empty());
        assert!(matches!(
            unknown.recognize_ocr(&other, None, None),
            Err(AdapterError::UnknownGame)
        ));
        assert!(matches!(
            unknown.search("艾尔文森林", 1),
            Err(AdapterError::UnknownGame)
        ));
        let oversized = Observation {
            minimap: "x".repeat(8193),
            ..wow()
        };
        assert!(matches!(
            adapter.recognize_ocr(&oversized, None, None),
            Err(AdapterError::InvalidObservation)
        ));
        assert!(model::recognize(&oversized).matches.is_empty());
        assert!(matches!(
            adapter.search("", 1),
            Err(AdapterError::InvalidQuery)
        ));
        assert!(matches!(
            adapter.search("艾尔文森林", 17),
            Err(AdapterError::InvalidQuery)
        ));
    }

    #[test]
    fn optional_loopback_can_confirm_but_never_replace_local_sample() {
        let adapter = ReadOnlyAdapter::for_game(model::GAME);
        let observation = wow();
        let canonical = adapter.recognize_or_empty(&observation);
        assert!(!canonical.matches.is_empty());
        let confirmed =
            adapter.resolve_ocr(&observation, LoopbackReply::Returned(canonical.clone()));
        assert_eq!(confirmed.route, RecognitionRoute::LoopbackConfirmed);
        assert_eq!(confirmed.result, canonical);
        for (reply, expected) in [
            (LoopbackReply::Skipped, LoopbackCheck::Skipped),
            (LoopbackReply::Unavailable, LoopbackCheck::Unavailable),
            (
                LoopbackReply::Returned(Recognition {
                    revision: "different".into(),
                    matches: canonical.matches.clone(),
                }),
                LoopbackCheck::Disagreed,
            ),
            (
                LoopbackReply::Returned(Recognition {
                    revision: canonical.revision.clone(),
                    matches: Vec::new(),
                }),
                LoopbackCheck::Disagreed,
            ),
        ] {
            let resolution = adapter.resolve_ocr(&observation, reply);
            assert_eq!(resolution.route, RecognitionRoute::Local);
            assert_eq!(resolution.check, expected);
            assert_eq!(resolution.result, canonical);
        }
        let mut fabricated = canonical.clone();
        fabricated.matches[0].source = "https://example.invalid/fabricated".into();
        fabricated.matches[0].hint = "fabricated".into();
        let forged = adapter.resolve_ocr(&observation, LoopbackReply::Returned(fabricated));
        assert_eq!(forged.check, LoopbackCheck::Disagreed);
        assert_eq!(forged.result, canonical);
        let mut duplicate = canonical.clone();
        duplicate.matches.push(canonical.matches[0].clone());
        assert_eq!(
            adapter
                .resolve_ocr(&observation, LoopbackReply::Returned(duplicate))
                .check,
            LoopbackCheck::Disagreed
        );
        let mut foreign = canonical.clone();
        foreign.matches[0].id = "unknown:foreign".into();
        assert_eq!(
            adapter
                .resolve_ocr(&observation, LoopbackReply::Returned(foreign))
                .check,
            LoopbackCheck::Disagreed
        );
        let unknown = Observation {
            game: "unknown".into(),
            ..wow()
        };
        let resolution = ReadOnlyAdapter::for_game("unknown")
            .resolve_ocr(&unknown, LoopbackReply::Returned(canonical));
        assert_eq!(resolution.route, RecognitionRoute::Unknown);
        assert_eq!(resolution.check, LoopbackCheck::InvalidObservation);
        assert!(resolution.result.matches.is_empty() && resolution.result.revision.is_empty());
    }

    #[test]
    fn service_outage_paces_retries_and_cannot_unconditionally_reenable_service() {
        let now = Instant::now();
        let mut cooldown = LoopbackCooldown::default();
        assert!(cooldown.ready(now));
        cooldown.note(now, LoopbackCheck::Unavailable);
        assert!(!cooldown.ready(now + Duration::from_secs(4)));
        cooldown.note(now + Duration::from_secs(1), LoopbackCheck::Skipped);
        assert!(cooldown.ready(now + Duration::from_secs(5)));
        cooldown.note(now + Duration::from_secs(5), LoopbackCheck::Disagreed);
        assert!(!cooldown.ready(now + Duration::from_secs(9)));
        assert!(cooldown.ready(now + Duration::from_secs(10)));
        cooldown.note(now + Duration::from_secs(10), LoopbackCheck::Confirmed);
        assert!(cooldown.ready(now + Duration::from_secs(10)));
    }

    #[test]
    fn sandbox_adapter_reads_evidence_but_never_grants_or_dispatches() {
        let adapter = ReadOnlyAdapter::sandbox();
        let descriptor = adapter.descriptor();
        assert_eq!(descriptor.kind, AdapterKind::SyntheticBoard);
        assert!(descriptor.synthetic && !descriptor.input_dispatch && descriptor.pack.is_none());
        assert!(adapter.pack_info().is_none());
        assert_eq!(
            ReadOnlyAdapter::for_game("sandbox:two-tile").kind(),
            AdapterKind::Unsupported
        );
        let mut board = Sandbox::new(FixtureEffect::Apply);
        let idle = adapter.observe_sandbox(&board).unwrap();
        assert_eq!(idle.receipt.state, State::Idle);
        assert!(idle.latest_observation.is_none());
        let permit = board.approve(0, Tile::Green, 100).unwrap();
        let before = board.observe(0).unwrap();
        let proposal = board.propose(0, permit, Tile::Green, before).unwrap();
        board.submit(0, proposal).unwrap();
        let readback = adapter.observe_sandbox(&board).unwrap();
        assert_eq!(readback.receipt.state, State::Submitted);
        assert_eq!(readback.latest_observation.unwrap().selected, Tile::Blue);
        assert_eq!(readback.total_submissions, 1);
        assert!(!readback.receipt.independently_verified());
        assert!(matches!(
            adapter.recognize_ocr(&wow(), None, None),
            Err(AdapterError::WrongSource)
        ));
        assert!(matches!(
            adapter.search("anything", 1),
            Err(AdapterError::WrongSource)
        ));
        assert!(matches!(
            ReadOnlyAdapter::for_game(model::GAME).observe_sandbox(&board),
            Err(AdapterError::WrongSource)
        ));
        let read = board.observe(1).unwrap();
        board.verify(1, proposal, read).unwrap();
        let final_state = adapter.observe_sandbox(&board).unwrap();
        assert!(final_state.receipt.independently_verified());
        assert_eq!(
            final_state.latest_observation.unwrap().selected,
            Tile::Green
        );
        assert_eq!(final_state.total_submissions, 1);
        assert!(descriptors().iter().any(|d| d.id == "sandbox:two-tile"));
    }
}
