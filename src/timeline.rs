//! Bounded, read-only scene history. Only independently confirmed map and
//! level readings from accepted capture snapshots enter this timeline.
//! No player names, raw OCR, pixels, prompts, or action capabilities.
use crate::{
    companion_state::{CompanionState, PlayerReading, map_name},
    knowledge,
    model::{Observation, Recognition},
    session_state::FrameStamp,
};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const MAX_EVENTS: usize = 32;
const MAX_SAMPLE_AGE: Duration = Duration::from_secs(6);
const SAMPLE_GAP: Duration = Duration::from_secs(4);
const FIELD_FRESH: Duration = Duration::from_secs(10);
const HISTORY_AGE: Duration = Duration::from_secs(120);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Map { from: String, to: String },
    Level { from: u8, to: u8 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineEvent {
    pub before: FrameStamp,
    pub after: FrameStamp,
    pub change: Change,
}

#[derive(Clone, Debug)]
pub struct Reading<T> {
    pub value: T,
    pub stamp: FrameStamp,
}

#[derive(Clone, Debug, Default)]
pub struct TimelineView {
    pub game: Option<String>,
    pub revision: Option<String>,
    pub identified: bool,
    pub last_zone: Option<Reading<String>>,
    pub last_level: Option<Reading<u8>>,
    pub events: Vec<TimelineEvent>,
}

/// The prefix is an explicit request to share a bounded derived history with
/// the already configured ordinary Q&A model. It is not an input command.
pub fn model_review_request(text: &str) -> Option<&str> {
    let text = text.trim();
    let suffix = text.strip_prefix("结合近期观测")?;
    // Speech recognition may emit a comma, colon, space, or no punctuation.
    Some(suffix.trim_start_matches(['：', ':', '，', ',']).trim())
}

impl TimelineView {
    /// One-turn projection: no raw OCR, pixels, identity, capture IDs, prompts
    /// or absolute clock values. Chronological readings are anchored to the
    /// request, never a statement that these are still the current values.
    pub fn model_evidence(&self, now: Instant) -> serde_json::Value {
        use serde_json::json;
        let note = "仅为提问时最近120秒已确认的观测；读数可能已变化，缺失为未知。地图/等级读数不能证明战果、任务完成或因果。只能给出讨论和建议，不代表执行授权。";
        let Some(game) = &self.game else {
            return json!({"状态":"无可核对的连续观测", "边界":note});
        };
        let age = |stamp: FrameStamp| now.saturating_duration_since(stamp.observed_at).as_millis();
        let changes: Vec<_> = self.events.iter().take(8).rev().map(|event| {
            let change = match &event.change {
                Change::Map { from, to } => json!({"类型":"地图读数","之前":from,"之后":to}),
                Change::Level { from, to } => json!({"类型":"等级读数","之前":from,"之后":to}),
            };
            json!({"变化":change,"之前确认距提问毫秒":age(event.before),"之后确认距提问毫秒":age(event.after)})
        }).collect();
        json!({
            "状态":"确认读数（可能不完整）",
            "游戏":game,"知识修订":self.revision,
            "上次确认地点":self.last_zone.as_ref().map(|r|json!({"读数":r.value,"距提问毫秒":age(r.stamp)})),
            "上次确认等级":self.last_level.as_ref().map(|r|json!({"读数":r.value,"距提问毫秒":age(r.stamp)})),
            "确认变化（按时间升序）":changes,
            "边界":note,
        })
    }
}

/// Deliberately narrow, whole-utterance local requests. Never route a general
/// tactical question or an imperative through the observation-only path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewQuery {
    Map,
    Level,
    Overview,
}

impl ReviewQuery {
    pub fn parse(text: &str) -> Option<Self> {
        let compact: String = text
            .chars()
            .filter(|c| !c.is_whitespace() && !matches!(c, '？' | '?' | '。' | '！' | '!'))
            .collect();
        match compact.as_str() {
            "刚才地图变化"
            | "刚才地图有什么变化"
            | "上一个地图"
            | "上一个地图是哪"
            | "上一个地图是哪里"
            | "上一个地图是哪儿" => Some(Self::Map),
            "最近等级变化" | "刚才等级变化" | "刚才等级有什么变化" => {
                Some(Self::Level)
            }
            "最近观测复盘" | "复盘：近期观测" | "复盘:近期观测" => {
                Some(Self::Overview)
            }
            _ => None,
        }
    }

    pub fn answer(self, view: &TimelineView, now: Instant) -> String {
        if view.game.is_none() {
            return "当前没有可核对的连续观测记录，无法确认刚才发生了什么。".into();
        }
        let age = |stamp: FrameStamp| now.saturating_duration_since(stamp.observed_at).as_secs();
        let map = || {
            view.last_zone.as_ref().map_or_else(
                || "地点未确认".to_owned(),
                |r| format!("上次确认地点：{}（{}秒前）", r.value, age(r.stamp)),
            )
        };
        let level = || {
            view.last_level.as_ref().map_or_else(
                || "等级未确认".to_owned(),
                |r| format!("上次确认等级：{}（{}秒前）", r.value, age(r.stamp)),
            )
        };
        let lines = match self {
            Self::Map => vec![map()],
            Self::Level => vec![level()],
            Self::Overview => vec![map(), level()],
        };
        let mut answer = lines.join("。");
        let mut count = 0;
        for event in &view.events {
            let change = match (&event.change, self) {
                (Change::Map { from, to }, Self::Map | Self::Overview) => {
                    format!("地图：{from} → {to}")
                }
                (Change::Level { from, to }, Self::Level | Self::Overview) => {
                    format!("等级读数：{from} → {to}")
                }
                _ => continue,
            };
            answer.push_str(&format!("。{}秒前确认{change}", age(event.after)));
            count += 1;
            // Keep voice output short; the panel remains the full local view.
            if count == if self == Self::Overview { 4 } else { 1 } {
                break;
            }
        }
        if count == 0 {
            answer.push_str("。近期保留记录中没有确认到相关变化");
        }
        answer.push_str("。仅为近120秒已确认观测，不代表当前状态或战斗、任务结果。");
        answer
    }
}

#[derive(Clone, Debug)]
struct Scope {
    game: String,
    revision: String,
    identity_epoch: u64,
    identified: bool,
    unsettled: bool,
}

/// The caller validates each snapshot using its capture FrameLedger first.
/// This second boundary rejects replays and clears old history on a different
/// window, geometry, pack revision, role scope, or observation discontinuity.
#[derive(Default)]
pub struct Timeline {
    scope: Option<Scope>,
    last: Option<FrameStamp>,
    zone: Option<Reading<String>>,
    level: Option<Reading<u8>>,
    events: VecDeque<TimelineEvent>,
}

impl Timeline {
    /// Actual stored events, not the truncated or freshness-filtered view.
    pub fn retained_events(&self) -> usize {
        self.events.len()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// A field must have been independently stabilized by CompanionState and
    /// be present in this exact raw sample. Missing readings do not refresh
    /// its age. Character identity is compared transiently; only the local
    /// epoch and a presence flag are retained.
    pub fn observe(
        &mut self,
        now: Instant,
        stamp: FrameStamp,
        identity_epoch: u64,
        state: &CompanionState,
        observation: &Observation,
        recognition: &Recognition,
        player: Option<&PlayerReading>,
    ) -> bool {
        if !self.accepts(now, stamp) {
            return false;
        }
        if !observation.valid()
            || knowledge::revision(&observation.game).as_deref()
                != Some(recognition.revision.as_str())
        {
            self.reset();
            return false;
        }
        let character = state.character(stamp.observed_at);
        let identified = character.is_some();
        // A raw character different from the settled one cannot vote in the
        // map timeline or seed a new baseline. The identity flag itself
        // still creates a scope boundary even if no fields are available.
        let unsettled_character = player.is_some_and(|raw| character != Some(raw.name.as_str()));
        let raw_zone = map_name(&observation.game, recognition);
        let zone = (!unsettled_character)
            .then(|| state.zone(stamp.observed_at))
            .flatten()
            .filter(|known| raw_zone.as_deref() == Some(*known));
        let level = state
            .player(stamp.observed_at)
            .and_then(|known| player.filter(|raw| *raw == known))
            .filter(|raw| raw.level > 0)
            .map(|raw| raw.level);
        self.record_confirmed(
            now,
            stamp,
            Scope {
                game: observation.game.clone(),
                revision: recognition.revision.clone(),
                identity_epoch,
                identified,
                unsettled: unsettled_character,
            },
            zone,
            level,
        )
    }

    fn accepts(&self, now: Instant, stamp: FrameStamp) -> bool {
        stamp.seq != 0
            && stamp.size.0 != 0
            && stamp.size.1 != 0
            && now
                .checked_duration_since(stamp.observed_at)
                .is_some_and(|age| age < MAX_SAMPLE_AGE)
            && self.last.is_none_or(|old| {
                stamp.observed_at > old.observed_at
                    && (stamp.capture_id != old.capture_id || stamp.seq > old.seq)
            })
    }

    fn record_confirmed(
        &mut self,
        now: Instant,
        stamp: FrameStamp,
        scope: Scope,
        zone: Option<&str>,
        level: Option<u8>,
    ) -> bool {
        if !self.accepts(now, stamp) {
            return false;
        }
        let boundary = self.last.is_some_and(|old| {
            old.capture_id != stamp.capture_id
                || old.size != stamp.size
                || stamp.observed_at.duration_since(old.observed_at) > SAMPLE_GAP
        }) || self.scope.as_ref().is_none_or(|old| {
            old.game != scope.game
                || old.revision != scope.revision
                || old.identity_epoch != scope.identity_epoch
                || old.identified != scope.identified
                || old.unsettled != scope.unsettled
        });
        if boundary {
            self.reset();
            self.scope = Some(scope);
        }
        self.last = Some(stamp);
        self.prune(stamp.observed_at);

        if let Some(zone) = zone {
            let next = Reading {
                value: zone.to_owned(),
                stamp,
            };
            let change = self
                .zone
                .as_ref()
                .filter(|old| {
                    stamp.observed_at.duration_since(old.stamp.observed_at) <= FIELD_FRESH
                        && old.value != next.value
                })
                .map(|old| TimelineEvent {
                    before: old.stamp,
                    after: stamp,
                    change: Change::Map {
                        from: old.value.clone(),
                        to: next.value.clone(),
                    },
                });
            self.zone = Some(next);
            if let Some(change) = change {
                self.push(change);
            }
        }
        if let Some(level) = level.filter(|n| *n > 0) {
            let next = Reading {
                value: level,
                stamp,
            };
            let change = self
                .level
                .as_ref()
                .filter(|old| {
                    stamp.observed_at.duration_since(old.stamp.observed_at) <= FIELD_FRESH
                        && old.value != level
                })
                .map(|old| TimelineEvent {
                    before: old.stamp,
                    after: stamp,
                    change: Change::Level {
                        from: old.value,
                        to: level,
                    },
                });
            self.level = Some(next);
            if let Some(change) = change {
                self.push(change);
            }
        }
        true
    }

    fn prune(&mut self, now: Instant) {
        while self
            .events
            .front()
            .is_some_and(|e| now.saturating_duration_since(e.after.observed_at) > HISTORY_AGE)
        {
            self.events.pop_front();
        }
        if self
            .zone
            .as_ref()
            .is_some_and(|r| now.saturating_duration_since(r.stamp.observed_at) > FIELD_FRESH)
        {
            self.zone = None;
        }
        if self
            .level
            .as_ref()
            .is_some_and(|r| now.saturating_duration_since(r.stamp.observed_at) > FIELD_FRESH)
        {
            self.level = None;
        }
    }

    fn push(&mut self, event: TimelineEvent) {
        if self.events.len() == MAX_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    /// Query-time boundary: the caller must validate the exact current
    /// recognition snapshot with its FrameLedger before using this view.
    pub fn view_for(
        &self,
        now: Instant,
        current: FrameStamp,
        game: &str,
        limit: usize,
    ) -> TimelineView {
        if self.last != Some(current)
            || self.scope.as_ref().is_none_or(|scope| {
                scope.game != game
                    || knowledge::revision(game).as_deref() != Some(scope.revision.as_str())
            })
        {
            return TimelineView::default();
        }
        self.view(now, limit)
    }

    /// Return last verified readings and recent transitions only while the
    /// capture is continuously live. Values describe observations, not an
    /// assertion that the current game state has not changed.
    pub fn view(&self, now: Instant, limit: usize) -> TimelineView {
        let Some(scope) = self.scope.as_ref().filter(|scope| {
            if scope.unsettled {
                return false;
            }
            self.last.is_some_and(|stamp| {
                now.checked_duration_since(stamp.observed_at)
                    .is_some_and(|age| age <= SAMPLE_GAP)
            })
        }) else {
            return TimelineView::default();
        };
        let fresh = |stamp: FrameStamp| {
            now.checked_duration_since(stamp.observed_at)
                .is_some_and(|age| age <= FIELD_FRESH)
        };
        TimelineView {
            game: Some(scope.game.clone()),
            revision: Some(scope.revision.clone()),
            identified: scope.identified,
            last_zone: self.zone.as_ref().filter(|r| fresh(r.stamp)).cloned(),
            last_level: self.level.as_ref().filter(|r| fresh(r.stamp)).cloned(),
            events: self
                .events
                .iter()
                .rev()
                .filter(|e| {
                    now.checked_duration_since(e.after.observed_at)
                        .is_some_and(|age| age <= HISTORY_AGE)
                })
                .take(limit.min(MAX_EVENTS))
                .cloned()
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model, session_state::FrameLedger};

    fn scope(epoch: u64) -> Scope {
        Scope {
            game: model::GAME.into(),
            revision: model::REVISION.into(),
            identity_epoch: epoch,
            identified: true,
            unsettled: false,
        }
    }

    #[test]
    fn one_turn_model_projection_is_explicit_chronological_and_bounded() {
        assert_eq!(
            model_review_request("结合近期观测：下一步可以做什么？"),
            Some("下一步可以做什么？")
        );
        assert_eq!(model_review_request(" 结合近期观测: "), Some(""));
        assert_eq!(
            model_review_request("结合近期观测，接下来呢"),
            Some("接下来呢")
        );
        assert_eq!(
            model_review_request("结合近期观测有什么建议"),
            Some("有什么建议")
        );
        for text in ["最近观测复盘", "我想结合近期观测：分析", "一般战术建议"]
        {
            assert_eq!(model_review_request(text), None);
        }
        let mut timeline = Timeline::default();
        let ledger = FrameLedger::default();
        let start = Instant::now();
        for i in 0..12 {
            let stamp = ledger.stamp(i + 1, start + Duration::from_secs(i), (800, 600));
            assert!(timeline.record_confirmed(
                stamp.observed_at,
                stamp,
                scope(0),
                Some(if i % 2 == 0 { "A" } else { "B" }),
                Some(10)
            ));
        }
        let now = start + Duration::from_secs(11);
        let sample = ledger.stamp(12, now, (800, 600));
        let evidence = timeline
            .view_for(now, sample, model::GAME, 32)
            .model_evidence(now);
        let changes = evidence["确认变化（按时间升序）"].as_array().unwrap();
        assert_eq!(changes.len(), 8);
        assert_eq!(changes[0]["之后确认距提问毫秒"], 7000);
        assert_eq!(changes[7]["之后确认距提问毫秒"], 0);
        assert_eq!(evidence["上次确认地点"]["读数"], "B");
        let serialized = evidence.to_string();
        assert!(!serialized.contains("capture_id") && !serialized.contains("identity_epoch"));
        assert!(serialized.contains("不能证明战果"));
        let unknown = timeline
            .view_for(now + Duration::from_secs(5), sample, model::GAME, 32)
            .model_evidence(now);
        assert_eq!(unknown["状态"], "无可核对的连续观测");
        assert!(unknown.get("确认变化（按时间升序）").is_none());
    }

    #[test]
    fn review_is_narrow_read_only_and_requires_current_exact_snapshot() {
        for (text, expected) in [
            ("刚才地图有什么变化？", ReviewQuery::Map),
            (" 上一个地图？ ", ReviewQuery::Map),
            ("最近等级变化", ReviewQuery::Level),
            ("复盘：近期观测", ReviewQuery::Overview),
        ] {
            assert_eq!(ReviewQuery::parse(text), Some(expected));
        }
        for text in [
            "帮我去上一个地图",
            "刚才地图变化后怎么打?",
            "最近等级变化，打开任务",
            "复盘刚才战斗",
            "",
        ] {
            assert_eq!(ReviewQuery::parse(text), None);
        }
        let mut timeline = Timeline::default();
        let ledger = FrameLedger::default();
        let start = Instant::now();
        let a = ledger.stamp(1, start, (800, 600));
        let b = ledger.stamp(2, start + Duration::from_secs(2), (800, 600));
        assert!(timeline.record_confirmed(start, a, scope(0), Some("A"), Some(10)));
        assert!(timeline.record_confirmed(b.observed_at, b, scope(0), Some("B"), Some(11)));
        let now = b.observed_at;
        let view = timeline.view_for(now, b, model::GAME, 8);
        let map = ReviewQuery::Map.answer(&view, now);
        assert!(map.contains("上次确认地点：B") && map.contains("A → B"));
        assert!(!map.contains("10 → 11"));
        let level = ReviewQuery::Level.answer(&view, now);
        assert!(level.contains("上次确认等级：11") && level.contains("10 → 11"));
        assert!(!level.contains("A → B"));
        let combined = ReviewQuery::Overview.answer(&view, now);
        assert!(combined.contains("A → B") && combined.contains("10 → 11"));
        for invalid in [
            timeline.view_for(now, a, model::GAME, 8),
            timeline.view_for(now, b, "wrong-game", 8),
            timeline.view_for(now + Duration::from_secs(5), b, model::GAME, 8),
        ] {
            assert!(
                ReviewQuery::Overview
                    .answer(&invalid, now)
                    .contains("无法确认")
            );
        }
        let baseline = TimelineView {
            game: Some(model::GAME.into()),
            ..Default::default()
        };
        let unknown = ReviewQuery::Overview.answer(&baseline, now);
        assert!(
            unknown.contains("地点未确认")
                && unknown.contains("等级未确认")
                && unknown.contains("没有确认到相关变化")
        );
        timeline.reset();
        assert!(timeline.view_for(now, b, model::GAME, 8).game.is_none());
    }

    #[test]
    fn confirmed_transitions_do_not_inherit_commentary_cooldowns_or_cached_hud() {
        let mut state = CompanionState::default();
        let mut timeline = Timeline::default();
        let mut ledger = FrameLedger::default();
        let start = Instant::now();
        // A → B → A occurs inside the 90-second commentary suppression
        // window; both actual map observations still belong in history.
        let mut last_moment = None;
        for (i, (seconds, map, level)) in [
            (0, "艾尔文森林", Some(10)),
            (2, "艾尔文森林", Some(10)),
            (3, "西部荒野", Some(11)),
            (5, "西部荒野", Some(11)),
            (6, "艾尔文森林", Some(11)),
            (8, "艾尔文森林", Some(11)),
            (9, "", None),
        ]
        .into_iter()
        .enumerate()
        {
            let at = start + Duration::from_secs(seconds);
            let stamp = ledger.stamp(i as u64 + 1, at, (1920, 1080));
            assert!(ledger.record(stamp));
            let observation = Observation {
                game: model::GAME.into(),
                minimap: map.into(),
                tracker: String::new(),
                target: String::new(),
            };
            let result = model::recognize(&observation);
            let player = level.map(|level| PlayerReading {
                name: "fixture-only".into(),
                level,
            });
            let moment = state.observe(at, &observation, &result, player.as_ref());
            if seconds == 8 {
                last_moment = moment;
            }
            assert!(timeline.observe(at, stamp, 0, &state, &observation, &result, player.as_ref()));
        }
        let view = timeline.view(start + Duration::from_secs(9), 8);
        assert!(
            last_moment.is_none(),
            "the old commentary path suppresses the revisit"
        );
        assert_eq!(view.events.len(), 3);
        assert!(
            matches!(&view.events[0].change, Change::Map { from, to } if from == "西部荒野" && to == "艾尔文森林")
        );
        assert!(matches!(
            view.events[1].change,
            Change::Level { from: 10, to: 11 }
        ));
        assert!(
            matches!(&view.events[2].change, Change::Map { from, to } if from == "艾尔文森林" && to == "西部荒野")
        );
        assert_eq!(
            view.last_zone.unwrap().stamp.seq,
            6,
            "empty OCR did not refresh location"
        );
        assert_eq!(
            view.last_level.unwrap().stamp.seq,
            6,
            "missing player read was not counted"
        );
        assert!(
            timeline
                .view(start + Duration::from_secs(16), 8)
                .events
                .is_empty()
        );
    }

    #[test]
    fn rejects_replays_and_resets_on_geometry_capture_identity_revision_and_gap() {
        let mut timeline = Timeline::default();
        let ledger = FrameLedger::default();
        let start = Instant::now();
        let stamp =
            |seq, seconds, size| ledger.stamp(seq, start + Duration::from_secs(seconds), size);
        let a = (800, 600);
        let b = (1280, 720);
        let s1 = stamp(1, 0, a);
        let s2 = stamp(2, 1, a);
        assert!(timeline.record_confirmed(s1.observed_at, s1, scope(0), Some("A"), Some(10)));
        assert!(timeline.record_confirmed(s2.observed_at, s2, scope(0), Some("B"), Some(11)));
        assert_eq!(timeline.view(s2.observed_at, 8).events.len(), 2);
        assert!(!timeline.record_confirmed(s2.observed_at, s2, scope(0), Some("bad"), Some(99)));
        let future = stamp(3, 2, a);
        assert!(!timeline.record_confirmed(
            s2.observed_at,
            future,
            scope(0),
            Some("bad"),
            Some(99)
        ));
        assert!(!timeline.record_confirmed(
            future.observed_at + MAX_SAMPLE_AGE,
            future,
            scope(0),
            Some("bad"),
            Some(99)
        ));
        let resized = stamp(3, 2, b);
        assert!(timeline.record_confirmed(
            resized.observed_at,
            resized,
            scope(0),
            Some("C"),
            Some(13)
        ));
        assert!(timeline.view(resized.observed_at, 8).events.is_empty());
        let restored = stamp(4, 3, a);
        assert!(timeline.record_confirmed(
            restored.observed_at,
            restored,
            scope(0),
            Some("A"),
            Some(15)
        ));
        assert!(timeline.view(restored.observed_at, 8).events.is_empty());
        assert!(!timeline.record_confirmed(
            restored.observed_at,
            s2,
            scope(0),
            Some("B"),
            Some(11)
        ));
        let other_capture = FrameLedger::default();
        let new = other_capture.stamp(1, start + Duration::from_secs(4), a);
        assert!(timeline.record_confirmed(new.observed_at, new, scope(0), Some("D"), Some(20)));
        assert!(timeline.view(new.observed_at, 8).events.is_empty());
        let next = other_capture.stamp(2, start + Duration::from_secs(5), a);
        assert!(timeline.record_confirmed(next.observed_at, next, scope(1), Some("E"), Some(1)));
        assert!(timeline.view(next.observed_at, 8).events.is_empty());
        let mut revision = scope(1);
        revision.revision = "new-pack".into();
        let next = other_capture.stamp(3, start + Duration::from_secs(6), a);
        assert!(timeline.record_confirmed(
            next.observed_at,
            next,
            revision.clone(),
            Some("F"),
            Some(2)
        ));
        assert!(timeline.view(next.observed_at, 8).events.is_empty());
        let gap = other_capture.stamp(4, start + Duration::from_secs(11), a);
        assert!(timeline.record_confirmed(gap.observed_at, gap, revision, Some("G"), Some(5)));
        assert!(timeline.view(gap.observed_at, 8).events.is_empty());
        assert!(
            timeline
                .view(gap.observed_at + MAX_SAMPLE_AGE, 8)
                .game
                .is_none()
        );
        assert!(
            timeline
                .view(gap.observed_at + SAMPLE_GAP + Duration::from_millis(1), 8)
                .game
                .is_none()
        );
        timeline.reset();
        assert!(timeline.view(gap.observed_at, 8).game.is_none());
    }

    #[test]
    fn changed_unconfirmed_role_and_invalid_pack_clear_history_before_reuse() {
        let mut state = CompanionState::default();
        let mut timeline = Timeline::default();
        let ledger = FrameLedger::default();
        let start = Instant::now();
        for (index, (seconds, name, level, map)) in [
            (0, "A", 10, "艾尔文森林"),
            (2, "A", 10, "艾尔文森林"),
            (3, "A", 10, "西部荒野"),
            (5, "A", 10, "西部荒野"),
            (6, "B", 20, "西部荒野"),
            (8, "B", 20, "西部荒野"),
        ]
        .into_iter()
        .enumerate()
        {
            let at = start + Duration::from_secs(seconds);
            let stamp = ledger.stamp(index as u64 + 1, at, (800, 600));
            let observation = Observation {
                game: model::GAME.into(),
                minimap: map.into(),
                tracker: String::new(),
                target: String::new(),
            };
            let result = model::recognize(&observation);
            let player = PlayerReading {
                name: name.into(),
                level,
            };
            state.observe(at, &observation, &result, Some(&player));
            assert!(timeline.observe(
                at,
                stamp,
                u64::from(seconds >= 8),
                &state,
                &observation,
                &result,
                Some(&player)
            ));
            if seconds == 5 {
                assert_eq!(timeline.view(at, 8).events.len(), 1);
            }
            if seconds == 6 {
                assert!(timeline.view(at, 8).game.is_none());
            }
            if seconds == 8 {
                assert!(timeline.view(at, 8).events.is_empty());
            }
        }
        let at = start + Duration::from_secs(9);
        let observation = Observation {
            game: model::GAME.into(),
            minimap: "西部荒野".into(),
            tracker: String::new(),
            target: String::new(),
        };
        let mut result = model::recognize(&observation);
        result.revision = "incorrect-revision".into();
        assert!(!timeline.observe(
            at,
            ledger.stamp(7, at, (800, 600)),
            1,
            &state,
            &observation,
            &result,
            None
        ));
        assert!(timeline.view(at, 8).game.is_none());
    }

    #[test]
    fn missing_field_is_not_a_transition_and_history_is_bounded() {
        let mut timeline = Timeline::default();
        let ledger = FrameLedger::default();
        let start = Instant::now();
        for i in 0..=11 {
            let at = start + Duration::from_secs(i);
            let stamp = ledger.stamp(i + 1, at, (800, 600));
            let zone = if i == 0 {
                Some("A")
            } else if i == 11 {
                Some("B")
            } else {
                None
            };
            assert!(timeline.record_confirmed(at, stamp, scope(0), zone, None));
        }
        let at = start + Duration::from_secs(11);
        assert!(
            timeline.view(at, 32).events.is_empty(),
            "expired unknown gap cannot invent a transition"
        );
        for i in 12..=60 {
            let at = start + Duration::from_secs(i);
            let stamp = ledger.stamp(i + 1, at, (800, 600));
            assert!(timeline.record_confirmed(
                at,
                stamp,
                scope(0),
                Some(if i % 2 == 0 { "A" } else { "B" }),
                None
            ));
        }
        assert_eq!(
            timeline
                .view(start + Duration::from_secs(60), 99)
                .events
                .len(),
            MAX_EVENTS
        );
        for n in 1..=32 {
            let at = start + Duration::from_secs(60 + 4 * n);
            let stamp = ledger.stamp(61 + n, at, (800, 600));
            assert!(timeline.record_confirmed(at, stamp, scope(0), Some("A"), None));
        }
        assert!(
            timeline
                .view(start + Duration::from_secs(188), 32)
                .events
                .is_empty()
        );
        assert!(timeline.events.is_empty());
    }
}
