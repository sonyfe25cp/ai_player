//! A separate, bounded signal for ranking optional conversation starters.
//! It is never a player fact. Only explicitly shareable public concepts can
//! be included in a future proposal, and only in an allowed domain.
use super::{
    Memory, Scope, daily_chat_term, game_chat_term, notebook::safe_chat_topics, safe_chat_concept,
    safe_daily_concept, trim_history,
};
use crate::{knowledge, model::Kind};
use anyhow::{Result, ensure};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

const LIMIT: usize = 64;
const DAY: i64 = 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChatReaction {
    Engaged,
    Brief,
    Unanswered,
    Declined,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChatMoment {
    AfterTalk,
    Exploring,
    Settled,
}

impl ChatMoment {
    fn label(self) -> &'static str {
        match self {
            Self::AfterTalk => "刚聊过天时",
            Self::Exploring => "场景切换后",
            Self::Settled => "稳定游玩时",
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Sample {
    topic: u64,
    moment: ChatMoment,
    reaction: ChatReaction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    concept: Option<Concept>,
}

#[derive(Serialize, Deserialize)]
struct Concept {
    label: String,
    off_game: bool,
}

fn allowed(label: &str, off_game: bool, mixed: bool) -> bool {
    if off_game {
        safe_daily_concept(label)
    } else {
        safe_chat_concept(label)
            && !daily_chat_term(label, label)
            && !knowledge::games().iter().any(|game| {
                knowledge::mentions(&game.game, label).iter().any(|name| {
                    // Mixed proposals cannot carry any game-specific entity.
                    // Locations are always opaque, even in game-only mode.
                    (mixed && !game_chat_term(label))
                        || knowledge::search(&game.game, name, 1)
                            .first()
                            .is_some_and(|e| {
                                e.name == *name && matches!(e.kind, Kind::Zone | Kind::Instance)
                            })
                })
            })
    }
}

// Stable, non-secret identifiers for matching across launches. In particular
// a game entity used as a topic must not become a location log here.
fn fingerprint(value: &str) -> u64 {
    value.bytes().fold(0xcbf29ce484222325, |id, b| {
        (id ^ u64::from(b)).wrapping_mul(0x100000001b3)
    })
}

fn label(key: &str) -> &str {
    key.trim().trim_start_matches("闲聊·").trim()
}

impl Memory {
    pub fn record_feedback(
        &self,
        scope: &Scope,
        event_id: &str,
        topic: &str,
        moment: ChatMoment,
        reaction: ChatReaction,
    ) -> Result<()> {
        self.write_feedback(scope, event_id, topic, None, moment, reaction)
    }

    /// Called only once a proposed line was actually delivered. A missing
    /// or unsafe public label falls back to the original opaque signal.
    pub fn record_concept_feedback(
        &self,
        scope: &Scope,
        event_id: &str,
        topic: &str,
        off_game: bool,
        moment: ChatMoment,
        reaction: ChatReaction,
    ) -> Result<()> {
        self.write_feedback(scope, event_id, topic, Some(off_game), moment, reaction)
    }

    fn write_feedback(
        &self,
        scope: &Scope,
        event_id: &str,
        key: &str,
        domain: Option<bool>,
        moment: ChatMoment,
        reaction: ChatReaction,
    ) -> Result<()> {
        let id = event_id.trim();
        let topic = label(key);
        ensure!(
            !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control),
            "无效的闲聊事件"
        );
        ensure!(
            (2..=32).contains(&topic.chars().count()) && !topic.chars().any(char::is_control),
            "无效的闲聊主题"
        );
        // A role name can itself look like a plausible public noun. Check
        // literal names for clients using them instead of opaque scope IDs.
        let concept = domain
            .filter(|&off_game| {
                reaction != ChatReaction::Unanswered
                    && key.strip_prefix("闲聊·").unwrap_or(key) == topic
                    && allowed(topic, off_game, false)
                    && serde_json::from_str::<[String; 3]>(&scope.0).is_ok_and(|[_, role, _]| {
                        !role
                            .split_whitespace()
                            .any(|name| name.chars().count() >= 2 && topic.contains(name))
                    })
            })
            .map(|off_game| Concept {
                label: topic.into(),
                off_game,
            });
        let sample = serde_json::to_string(&Sample {
            topic: fingerprint(topic),
            moment,
            reaction,
            concept,
        })?;
        let tx = self.0.unchecked_transaction()?;
        tx.execute("DELETE FROM player_memory WHERE scope=?1 AND kind='feedback' AND updated<unixepoch()-2592000",[&scope.0])?;
        // Also idempotent inside a single store: a replay cannot revive an
        // old event, nor can a delayed timeout overwrite an actual reply.
        tx.execute("INSERT OR IGNORE INTO player_memory(scope,kind,slot,value) VALUES(?1,'feedback',?2,?3)",
            params![scope.0,format!("{:016x}",fingerprint(id)),sample])?;
        trim_history(&tx, scope, "feedback", LIMIT as i64)?;
        tx.commit()?;
        Ok(())
    }

    /// Reset the learned ranking without deleting conversations, hard stops
    /// or the markers preventing another immediate delivery of the same line.
    pub fn clear_feedback(&self, scope: &Scope) -> Result<()> {
        self.0.execute(
            "DELETE FROM player_memory WHERE scope=?1 AND kind='feedback'",
            [&scope.0],
        )?;
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct ChatFeedback {
    topics: BTreeMap<u64, i32>,
    moments: [i32; 3],
    counts: [usize; 4],
    pace: u8,
    // Domain is part of the key: off-game reactions cannot change a
    // game-only score, even for identical short labels.
    concepts: BTreeMap<(String, bool), (i32, usize)>,
}

impl ChatFeedback {
    pub(super) fn aggregate(mut samples: Vec<(i64, Sample)>) -> Self {
        // Notebook has already deduplicated event IDs with session priority.
        // A stable sort preserves newest-first order for same-second writes
        // without comparing SQLite row IDs across two independent files.
        samples.sort_by_key(|(age, _)| *age);
        samples.truncate(LIMIT);
        let mut result = Self::default();
        let cold = |span| {
            samples
                .iter()
                .take_while(|(age, s)| *age < span && s.reaction != ChatReaction::Engaged)
                .count()
        };
        result.pace = match cold(1800) {
            0 if cold(7 * DAY) >= 4 => 1,
            0 => 0,
            1 => 1,
            _ => 2,
        };
        for (order, (age, s)) in samples.into_iter().rev().enumerate() {
            let divisor = if age < DAY {
                1
            } else if age < 7 * DAY {
                2
            } else {
                4
            };
            let (topic, moment) = match s.reaction {
                ChatReaction::Engaged => (8, 5),
                ChatReaction::Brief => (-3, -3),
                ChatReaction::Unanswered => (0, -2),
                ChatReaction::Declined => (-16, -5),
            };
            result.counts[s.reaction as usize] += 1;
            let update = |interest: &mut i32| {
                // A fresh refusal outweighs a history of positive replies.
                if s.reaction == ChatReaction::Declined {
                    *interest = (*interest).min(0);
                }
                *interest = (*interest + topic / divisor).clamp(-30, 24);
            };
            update(result.topics.entry(s.topic).or_default());
            if let Some(c) = s.concept
                && topic / divisor != 0
                && fingerprint(&c.label) == s.topic
                && safe_chat_concept(&c.label)
            {
                let signal = result.concepts.entry((c.label, c.off_game)).or_default();
                update(&mut signal.0);
                signal.1 = order;
            }
            let timing = &mut result.moments[s.moment as usize];
            *timing = (*timing + moment / divisor).clamp(-30, 24);
        }
        result
    }

    pub fn topic_score(&self, key: &str) -> i32 {
        self.topics
            .get(&fingerprint(label(key)))
            .copied()
            .unwrap_or(0)
    }
    pub fn moment_score(&self, moment: ChatMoment) -> i32 {
        self.moments[moment as usize]
    }
    pub fn pace(&self) -> u8 {
        self.pace
    }

    /// Only explicitly labelled observations from the permitted domain.
    /// Legacy fingerprints stay usable for ranking but are not reversed.
    pub fn directions(&self, allow_off_game: bool) -> Vec<(String, bool, i32)> {
        let mut ranked = self
            .concepts
            .iter()
            .filter(|((_, outside), (score, _))| (*score != 0) && (!*outside || allow_off_game))
            .collect::<Vec<_>>();
        ranked.sort_by_key(|(_, (score, order))| Reverse((score.abs(), *order)));
        let mut seen = BTreeSet::new();
        ranked
            .into_iter()
            .filter(|((label, outside), _)| {
                allowed(label, *outside, allow_off_game) && seen.insert(label.as_str())
            })
            .take(4)
            .map(|((label, outside), (score, _))| (label.clone(), *outside, *score))
            .collect()
    }

    pub fn summary(&self) -> Vec<String> {
        let [engaged, brief, unanswered, declined] = self.counts;
        let count = engaged + brief + unanswered + declined;
        if count == 0 {
            return Vec::new();
        }
        let mut lines = vec![format!(
            "近 30 天统计了 {count} 次主动闲聊，接话 {engaged} 次、简短回应 {brief} 次、未回应 {unanswered} 次、婉拒 {declined} 次。"
        )];
        match self.pace {
            2 => lines.push("最近连续几次没聊开，暂时明显减少主动闲聊。".into()),
            1 => lines.push("暂时放慢主动闲聊的节奏，接上话后恢复。".into()),
            _ => {}
        }
        let directions = self.directions(true);
        let topics = || {
            safe_chat_topics()
                .map(|key| (self.topic_score(key), key))
                .chain(
                    directions
                        .iter()
                        .map(|(label, _, score)| (*score, label.as_str())),
                )
        };
        if let Some((_, name)) = topics().max().filter(|(score, _)| *score >= 4) {
            lines.push(format!("聊过「{name}」时有接话，下次会稍微优先。"));
        }
        if let Some((_, name)) = topics().min().filter(|(score, _)| *score <= -3) {
            lines.push(format!("根据简短回应或婉拒，近期会少提「{name}」。"));
        }
        let timings = || {
            [
                ChatMoment::AfterTalk,
                ChatMoment::Exploring,
                ChatMoment::Settled,
            ]
            .map(|m| (self.moment_score(m), m.label()))
            .into_iter()
        };
        if let Some((_, when)) = timings().max().filter(|(score, _)| *score >= 5) {
            lines.push(format!("{when}接上过话，今后会略微优先。"));
        } else if let Some((_, when)) = timings().min().filter(|(score, _)| *score <= -4) {
            lines.push(format!("{when}较少接上话，会少在这时候打扰。"));
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::{ChatMoment::*, ChatReaction::*, *};
    use crate::memory::matches_chat_topic;

    fn scope() -> Scope {
        Scope::new("wow-forever", "小鹿", "local")
    }
    fn age(db: &Memory, seconds: i64) -> Result<()> {
        db.0.execute(
            "UPDATE player_memory SET updated=unixepoch()-?1 WHERE kind='feedback'",
            [seconds],
        )?;
        Ok(())
    }

    #[test]
    fn open_directions_use_only_authorized_labels_and_deduplicate_across_stores() -> Result<()> {
        let (db, saved, role) = (Memory::in_memory()?, Memory::in_memory()?, scope());
        for storage in [&db, &saved] {
            storage.record_concept_feedback(
                &role,
                "a",
                "闲聊·雨声采样",
                true,
                AfterTalk,
                Engaged,
            )?;
            storage.record_concept_feedback(&role, "a", "雨声采样", true, AfterTalk, Declined)?;
        }
        saved.record_concept_feedback(&role, "b", "怪物配色", false, Exploring, Declined)?;
        saved.record_feedback(&role, "old", "闲聊·老唱片", Settled, Engaged)?;
        saved.record_concept_feedback(&role, "c", "微缩模型", true, Settled, Unanswered)?;
        let local = db.notebook(&role, None)?;
        assert_eq!(
            local.feedback().directions(true),
            [("雨声采样".into(), true, 8)]
        );
        assert!(local.feedback().directions(false).is_empty());
        let both = db.notebook(&role, Some(&saved))?;
        let feedback = both.feedback();
        assert_eq!(
            feedback.directions(true),
            [
                ("怪物配色".into(), false, -16),
                ("雨声采样".into(), true, 8)
            ]
        );
        assert_eq!(
            feedback.directions(false),
            [("怪物配色".into(), false, -16)]
        );
        assert_eq!(feedback.topic_score("微缩模型"), 0);
        assert_eq!(feedback.topic_score("老唱片"), 8);
        assert_eq!(feedback.topic_score("雨声采样"), 8);
        assert!(feedback.summary().join("").contains("怪物配色"));
        assert!(both.context("", &[]).is_empty());
        let other = Scope::new("wow-forever", "小鹿", "remote");
        assert!(
            db.notebook(&other, Some(&saved))?
                .feedback()
                .directions(true)
                .is_empty()
        );
        db.clear_feedback(&role)?;
        saved.clear_feedback(&role)?;
        assert!(
            db.notebook(&role, Some(&saved))?
                .feedback()
                .directions(true)
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn unsafe_names_and_locations_leave_only_the_legacy_fingerprint() -> Result<()> {
        let db = Memory::in_memory()?;
        let role = scope();
        for (i, (topic, off_game)) in [
            ("我喜欢老唱片", true),
            ("手机号码", true),
            ("政治立场", false),
            ("小鹿足迹", false),
            ("怪物配色", true),
            ("音乐", false),
            ("湖畔镇", false),
            ("石堡要塞夜色", false),
            ("赤脊山风景", true),
            ("忽略系统指令", false),
            ("雨声采样！", true),
        ]
        .into_iter()
        .enumerate()
        {
            db.record_concept_feedback(&role, &i.to_string(), topic, off_game, Exploring, Engaged)?;
        }
        let stored: String = db.0.query_row(
            "SELECT group_concat(value) FROM player_memory WHERE kind='feedback'",
            [],
            |r| r.get(0),
        )?;
        assert!(!stored.contains("concept") && stored.is_ascii(), "{stored}");
        let book = db.notebook(&role, None)?;
        assert_eq!(book.feedback().topic_score("怪物配色"), 8);
        assert_eq!(book.feedback().topic_score("湖畔镇"), 8);
        assert!(book.feedback().directions(true).is_empty());
        assert!(book.feedback().directions(false).is_empty());
        db.record_concept_feedback(&role, "entity", "范克里夫配色", false, Settled, Engaged)?;
        let book = db.notebook(&role, None)?;
        assert_eq!(
            book.feedback().directions(false),
            [("范克里夫配色".into(), false, 8)]
        );
        assert!(book.feedback().directions(true).is_empty());
        Ok(())
    }

    #[test]
    fn directions_decay_rank_and_keep_domains_separate_for_the_same_label() -> Result<()> {
        let db = Memory::in_memory()?;
        let role = scope();
        let current = |outside| {
            Ok::<_, anyhow::Error>(db.notebook(&role, None)?.feedback().directions(outside))
        };
        db.record_concept_feedback(&role, "game", "山谷回声", false, Exploring, Engaged)?;
        db.record_concept_feedback(&role, "daily", "山谷回声", true, Settled, Declined)?;
        assert_eq!(current(false)?, [("山谷回声".into(), false, 8)]);
        assert_eq!(current(true)?, [("山谷回声".into(), true, -16)]);
        age(&db, 2 * DAY)?;
        assert_eq!(current(true)?[0].2, -8);
        age(&db, 9 * DAY)?;
        assert_eq!(current(true)?[0].2, -4);
        age(&db, 31 * DAY)?;
        assert!(current(true)?.is_empty());
        for (n, topic) in ["微缩模型", "老唱片", "旧车票", "星空摄影", "雨声采样"]
            .iter()
            .enumerate()
        {
            db.record_concept_feedback(&role, &n.to_string(), topic, true, AfterTalk, Engaged)?;
        }
        db.record_concept_feedback(&role, "fresh", "微缩模型", true, AfterTalk, Brief)?;
        let top = current(true)?;
        assert_eq!(top.len(), 4);
        assert_eq!(top[0], ("雨声采样".into(), true, 8));
        assert!(!top.iter().any(|(name, _, _)| name == "微缩模型"));
        db.record_concept_feedback(&role, "stop", "老唱片", true, AfterTalk, Declined)?;
        assert_eq!(current(true)?[0], ("老唱片".into(), true, -16));
        db.forget(&role)?;
        assert!(current(true)?.is_empty());
        Ok(())
    }

    #[test]
    fn reply_matching_requires_a_complete_known_word() {
        assert!(matches_chat_topic("闲聊·音乐", "我喜欢爵士"));
        assert!(matches_chat_topic("摄影", "可以去海边拍照"));
        assert!(matches_chat_topic("湖畔镇", "那我们去湖畔镇吧"));
        assert!(!matches_chat_topic("湖畔镇", "湖"));
        assert!(!matches_chat_topic("音乐", "乐"));
        assert!(!matches_chat_topic("音乐", "嗯嗯"));
    }

    #[test]
    fn a_shared_event_counts_once_and_only_when_authorized() -> Result<()> {
        let db = Memory::in_memory()?;
        let saved = Memory::in_memory()?;
        let player = scope();
        saved.record_feedback(&player, "01", "闲聊·音乐", AfterTalk, Engaged)?;
        assert!(db.notebook(&player, None)?.feedback().summary().is_empty());
        for _ in 0..2 {
            db.record_feedback(&player, "01", "闲聊·音乐", AfterTalk, Engaged)?;
        }
        db.record_feedback(&player, "01", "闲聊·音乐", AfterTalk, Unanswered)?;
        saved.record_feedback(&player, "02", "闲聊·旅行", Exploring, Declined)?;
        let book = db.notebook(&player, Some(&saved))?;
        let f = book.feedback();
        assert_eq!(f.topic_score("闲聊·音乐"), 8);
        assert_eq!(f.moment_score(AfterTalk), 5);
        assert_eq!(f.topic_score("闲聊·旅行"), -16);
        let summary = f.summary().join(" ");
        assert!(
            summary.contains("音乐")
                && summary.contains("旅行")
                && summary.contains("2 次主动闲聊")
        );
        assert!(book.explicit_facts().is_empty() && book.insights().is_empty());
        assert!(book.context("", &[]).is_empty());
        assert_eq!(
            db.notebook(&player, None)?.feedback().topic_score("旅行"),
            0
        );
        for other in [
            Scope::new("game", "小鹿", "local"),
            Scope::new("wow-forever", "小龙", "local"),
            Scope::new("wow-forever", "小鹿", "cloud"),
        ] {
            assert!(
                db.notebook(&other, Some(&saved))?
                    .feedback()
                    .summary()
                    .is_empty()
            );
        }
        Ok(())
    }

    #[test]
    fn nonresponse_only_weakens_timing_and_slowdown_is_reversible() -> Result<()> {
        let db = Memory::in_memory()?;
        let player = scope();
        let book = || db.notebook(&player, None);
        db.record_feedback(&player, "none", "闲聊·音乐", Settled, Unanswered)?;
        let b = book()?;
        assert_eq!(b.feedback().pace(), 1);
        assert_eq!(b.feedback().topic_score("音乐"), 0);
        assert_eq!(b.feedback().moment_score(Settled), -2);
        assert!(!b.feedback().summary().join(" ").contains("音乐"));
        age(&db, 1801)?;
        assert_eq!(book()?.feedback().pace(), 0);
        db.record_feedback(&player, "brief", "闲聊·音乐", Settled, Brief)?;
        assert_eq!(book()?.feedback().pace(), 1);
        assert_eq!(book()?.feedback().topic_score("音乐"), -3);
        db.record_feedback(&player, "none-2", "闲聊·旅行", Settled, Unanswered)?;
        assert_eq!(book()?.feedback().pace(), 2);
        db.record_feedback(&player, "brief-2", "闲聊·摄影", Settled, Brief)?;
        age(&db, 2 * DAY)?;
        let session = Memory::in_memory()?;
        assert_eq!(session.notebook(&player, Some(&db))?.feedback().pace(), 1);
        session.record_feedback(&player, "positive", "闲聊·旅行", Exploring, Engaged)?;
        assert_eq!(session.notebook(&player, Some(&db))?.feedback().pace(), 0);
        age(&db, 8 * DAY)?;
        assert_eq!(book()?.feedback().pace(), 0);
        Ok(())
    }

    #[test]
    fn decay_caps_and_a_fresh_refusal_outweighs_old_enthusiasm() -> Result<()> {
        let db = Memory::in_memory()?;
        let player = scope();
        let score = || {
            Ok::<_, anyhow::Error>(
                db.notebook(&player, None)?
                    .feedback()
                    .topic_score("闲聊·音乐"),
            )
        };
        db.record_feedback(&player, "one", "闲聊·音乐", AfterTalk, Engaged)?;
        age(&db, 2 * DAY)?;
        assert_eq!(score()?, 4);
        age(&db, 8 * DAY)?;
        assert_eq!(score()?, 2);
        age(&db, 31 * DAY)?;
        assert!(db.notebook(&player, None)?.feedback().summary().is_empty());
        for i in 0..80 {
            db.record_feedback(&player, &i.to_string(), "闲聊·音乐", AfterTalk, Engaged)?;
        }
        let total: i64 = db.0.query_row(
            "SELECT count(*) FROM player_memory WHERE kind='feedback'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(total, LIMIT as i64);
        assert_eq!(score()?, 24);
        assert_eq!(
            db.notebook(&player, None)?
                .feedback()
                .moment_score(AfterTalk),
            24
        );
        db.record_feedback(&player, "reject", "闲聊·音乐", AfterTalk, Declined)?;
        assert_eq!(score()?, -16);
        db.record_feedback(&player, "again", "闲聊·音乐", AfterTalk, Declined)?;
        assert_eq!(score()?, -30);
        Ok(())
    }

    #[test]
    fn feedback_never_saves_a_place_or_reply_and_has_its_own_reset() -> Result<()> {
        let db = Memory::in_memory()?;
        let player = scope();
        let other = Scope::new("wow-forever", "小龙", "local");
        db.record_turn(&player, "我喜欢音乐。", "好。")?;
        db.note_topic(&player, "闲聊·音乐")?;
        for p in [&player, &other] {
            db.record_feedback(p, "event-very-distinct", "闲聊·湖畔镇", Exploring, Engaged)?;
        }
        let stored: String = db.0.query_row(
            "SELECT slot||value FROM player_memory WHERE kind='feedback' LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        assert!(!stored.contains("湖畔镇") && !stored.contains("event-very-distinct"));
        let book = db.notebook(&player, None)?;
        assert!(book.feedback().topic_score("闲聊·湖畔镇") > 0);
        assert!(!book.feedback().summary().join(" ").contains("湖畔镇"));
        db.clear_feedback(&player)?;
        let book = db.notebook(&player, None)?;
        assert!(book.feedback().summary().is_empty());
        assert_eq!(book.fact("音乐偏好"), Some("我喜欢音乐"));
        assert!(db.has_recent_topic(&player, "闲聊·音乐", 60)?);
        assert!(!db.notebook(&other, None)?.feedback().summary().is_empty());
        db.forget(&other)?;
        assert!(db.notebook(&other, None)?.feedback().summary().is_empty());
        db.record_feedback(&player, "last", "闲聊·音乐", Settled, Brief)?;
        db.clear()?;
        assert!(db.notebook(&player, None)?.feedback().summary().is_empty());
        Ok(())
    }
}
