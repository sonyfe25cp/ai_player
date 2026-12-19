//! Local associative retrieval. Pi supplies concepts and a semantic link in
//! the existing chat generation. No transcript, embedding request or network
//! operation is needed for the index. This is not a source of player facts.
mod review;
use super::{
    Memory, Notebook, Scope, daily_chat_term, game_chat_term, known_chat_term, matches_chat_topic,
    put, safe_daily_concept, safe_game_concept, trim_history,
};
use anyhow::{Result, ensure};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

const DAY: i64 = 86400;
const HISTORY: i64 = 90 * DAY;
const COOLDOWN: i64 = 3 * DAY;
const KEEP: i64 = 96;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trace {
    pub label: String,
    pub daily: bool,
    /// Pi's broader or adjacent concept, even when the words differ.
    pub link: Option<String>,
    /// A public word independently recognized in this player's turn.
    pub anchor: Option<String>,
}

impl Trace {
    fn valid(&self) -> bool {
        let approved = |s: &str| {
            if self.daily {
                safe_daily_concept(s)
            } else {
                safe_game_concept(s, true)
            }
        };
        approved(&self.label)
            && self
                .link
                .iter()
                .chain(&self.anchor)
                .all(|s| s != &self.label && approved(s))
    }
    fn terms(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.label.as_str())
            .chain(self.link.as_deref())
            .chain(self.anchor.as_deref())
    }
}

/// The only historical data sent in a chat prompt. Never serialize a
/// previous goal, the player's phrasing, a timestamp, or a local match key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recall {
    pub topic: String,
    pub daily: bool,
    pub kind: &'static str,
    pub days: u32,
    pub hint: Option<String>,
    pub changed: bool,
    pub tentative: bool,
}

impl Recall {
    pub fn card(&self) -> serde_json::Value {
        let mut v = serde_json::json!({"t":self.topic,"d":if self.daily {"外"}else{"内"},
            "k":self.kind,"days":self.days});
        if let Some(h) = &self.hint {
            v["h"] = serde_json::json!(h);
        }
        if self.changed {
            v["changed"] = true.into();
        }
        if self.tentative {
            v["maybe"] = true.into();
        }
        v
    }
}

fn allowed(term: &str, daily: bool, outside: bool) -> bool {
    if daily {
        outside && (daily_chat_term(term, term) || safe_daily_concept(term))
    } else {
        game_chat_term(term)
            || (!outside && known_chat_term(term) && !daily_chat_term(term, term))
            || safe_game_concept(term, outside)
    }
}

impl Memory {
    pub fn remember_trace(&self, scope: &Scope, trace: &Trace) -> Result<()> {
        ensure!(trace.valid(), "话题线索不可保存");
        let tx = self.0.unchecked_transaction()?;
        let slot = format!("{}:{}", if trace.daily { "外" } else { "内" }, trace.label);
        put(
            &tx,
            scope,
            "recall.trace",
            &slot,
            &serde_json::to_string(trace)?,
        )?;
        tx.execute("DELETE FROM player_memory WHERE scope=?1 AND kind='recall.trace' AND updated < unixepoch()-?2",params![scope.0,HISTORY])?;
        trim_history(&tx, scope, "recall.trace", KEEP)?;
        tx.commit()?;
        Ok(())
    }

    /// Only a delivered association may start a cooldown. Closing a thread
    /// retires the association for its entire recall horizon.
    pub fn mark_recall(&self, scope: &Scope, label: &str, closed: bool) -> Result<()> {
        ensure!(
            allowed(label, false, false) || allowed(label, true, true),
            "无效的话题标记"
        );
        let tx = self.0.unchecked_transaction()?;
        if closed || !self.recall_cooling(scope, label)? {
            put(
                &tx,
                scope,
                "recall.used",
                label,
                if closed { "closed" } else { "used" },
            )?;
        }
        trim_history(&tx, scope, "recall.used", KEEP)?;
        tx.commit()?;
        Ok(())
    }

    pub fn recall_cooling(&self, scope: &Scope, label: &str) -> Result<bool> {
        Ok(self.0.query_row("SELECT EXISTS(SELECT 1 FROM player_memory WHERE scope=?1 AND kind='recall.used' AND slot=?2 AND unixepoch()-updated BETWEEN 0 AND CASE WHEN value='closed' THEN ?3 ELSE ?4 END)",
            params![scope.0,label,HISTORY,COOLDOWN],|r|r.get(0))?)
    }

    /// Signals are local only, newest first. The caller passes the same
    /// authorized saved layer used to build the notebook. The session wins,
    /// including when a newer trace is too recent to be recalled.
    pub fn recall(
        &self,
        scope: &Scope,
        saved: Option<&Self>,
        book: &Notebook,
        signals: &[&str],
        outside: bool,
        learn: bool,
    ) -> Result<Vec<Recall>> {
        if book.no_chatter() || signals.iter().all(|s| s.chars().count() < 2) {
            return Ok(vec![]);
        }
        let outside = outside && !book.game_only();
        let mut seen = BTreeSet::new();
        let mut blocked = BTreeSet::new();
        let mut traces = Vec::new();
        for db in [Some(self), saved].into_iter().flatten() {
            let mut stmt=db.0.prepare_cached("SELECT kind,slot,value,unixepoch()-updated FROM player_memory
             WHERE scope=?1 AND kind IN ('recall.trace','recall.used') AND unixepoch()-updated BETWEEN 0 AND ?2
             ORDER BY updated DESC,id DESC LIMIT ?3")?;
            let mut rows = stmt.query(params![scope.0, HISTORY, 2 * KEEP])?;
            while let Some(row) = rows.next()? {
                let kind: String = row.get(0)?;
                let key: String = row.get(1)?;
                let value: String = row.get(2)?;
                let age: i64 = row.get(3)?;
                if kind == "recall.used" {
                    if value == "closed" || age <= COOLDOWN {
                        blocked.insert(key);
                    }
                } else if seen.insert(key.clone())
                    && let Ok(t) = serde_json::from_str::<Trace>(&value)
                    && (!t.daily || outside)
                    && key == format!("{}:{}", if t.daily { "外" } else { "内" }, t.label)
                {
                    traces.push((t, (age / DAY) as u32));
                }
            }
        }
        let permitted = |label: &str| {
            !blocked.contains(label)
                && book.permits_recall(label)
                && (!learn || book.feedback().topic_score(label) >= 0)
        };
        // Bridge disjoint wording through Pi's own labels. A weak category
        // match cannot recursively expand into another chain of suggestions.
        // Match literal cues first. Compare broader categories against the
        // group just once per distinct term, not once per frame or cue pair.
        let signals = &signals[..signals.len().min(24)];
        let grouped = signals.join(" ");
        let relevance = |label: &str| {
            signals
                .iter()
                .enumerate()
                .filter_map(|(i, s)| {
                    let base = if s.contains(label) {
                        90
                    } else if s.chars().count() >= 2 && label.contains(*s) {
                        76
                    } else {
                        return None;
                    };
                    Some(base - i.min(10) as i32)
                })
                .max()
                .unwrap_or_else(|| {
                    if matches_chat_topic(label, &grouped) {
                        53
                    } else {
                        0
                    }
                })
        };
        let mut affinities = BTreeMap::new();
        for (t, _) in &traces {
            for term in t.terms() {
                affinities.entry(term).or_insert_with(|| relevance(term));
            }
        }
        let affinity = |label: &str| {
            affinities
                .get(label)
                .copied()
                .unwrap_or_else(|| relevance(label))
        };
        let mut bridges = BTreeSet::new();
        let mut checked = BTreeSet::new();
        for (t, _) in &traces {
            if t.terms().any(|s| affinity(s) >= 66) && t.valid() && t.terms().all(permitted) {
                checked.insert((t.label.as_str(), t.daily));
                for term in t.terms() {
                    bridges.insert((term, t.daily));
                }
            }
        }
        let mut ranked = BTreeMap::<String, (i32, Recall)>::new();
        let mut offer = |item: Recall, score: i32| {
            if score == 0
                || !(1..=90).contains(&item.days)
                || !allowed(&item.topic, item.daily, outside)
                || !permitted(&item.topic)
            {
                return;
            }
            let strength = if learn {
                book.feedback().topic_score(&item.topic).clamp(0, 8)
            } else {
                0
            };
            let rank = score + strength - (item.days.min(84) / 7) as i32;
            if ranked.get(&item.topic).is_none_or(|(old, _)| *old < rank) {
                ranked.insert(item.topic.clone(), (rank, item));
            }
        };
        for e in book.evolution() {
            let changed = e.previous.is_some() && e.previous_days.is_some_and(|d| d > 0);
            let days = if changed {
                e.previous_days.unwrap_or(e.age_days)
            } else {
                e.age_days
            };
            if days == 0 || (e.daily && !outside) {
                continue;
            }
            let mut score = affinity(&e.label);
            if changed && let Some(old) = &e.previous {
                score = score.max(affinity(old));
            }
            if bridges.contains(&(e.label.as_str(), e.daily)) {
                score = score.max(65);
            }
            if score == 0 {
                continue;
            }
            offer(
                Recall {
                    topic: e.label,
                    daily: e.daily,
                    kind: e.kind,
                    days,
                    hint: None,
                    changed,
                    tentative: e.tentative,
                },
                score
                    + if changed {
                        25
                    } else if e.kind == "thread" {
                        16
                    } else {
                        8
                    },
            );
        }
        for (t, days) in &traces {
            if *days == 0 {
                continue;
            }
            let score = t
                .terms()
                .map(|s| {
                    if bridges.contains(&(s, t.daily)) {
                        affinity(s).max(62)
                    } else {
                        affinity(s)
                    }
                })
                .max()
                .unwrap_or(0);
            if score == 0
                || (!checked.contains(&(t.label.as_str(), t.daily))
                    && (!t.valid() || !t.terms().all(permitted)))
            {
                continue;
            }
            let hint = t.link.clone().or_else(|| t.anchor.clone());
            // With no extra detail an exact echo of the current turn adds nothing.
            if signals.iter().any(|s| s.contains(&t.label))
                && hint
                    .as_ref()
                    .is_none_or(|h| signals.iter().any(|s| s.contains(h)))
            {
                continue;
            }
            offer(
                Recall {
                    topic: t.label.clone(),
                    daily: t.daily,
                    kind: "topic",
                    days: *days,
                    hint,
                    changed: false,
                    tentative: true,
                },
                score,
            );
        }
        let mut ranked = ranked.into_values().collect::<Vec<_>>();
        ranked.sort_by_key(|(rank, item)| (Reverse(*rank), item.days));
        let mut kept = Vec::<Recall>::new();
        for (_, item) in ranked {
            if !kept.iter().any(|other| {
                other.hint.as_ref() == Some(&item.topic)
                    || item.hint.as_ref() == Some(&other.topic)
                    || (item.hint.is_some() && item.hint == other.hint)
            }) {
                kept.push(item);
            }
            if kept.len() == 2 {
                break;
            }
        }
        Ok(kept)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{ChatMoment, ChatReaction};

    fn role() -> Scope {
        Scope::new("wow-forever", "鹿", "test")
    }
    fn pair(topic: &str, related: &str) -> Trace {
        Trace {
            label: topic.into(),
            daily: true,
            link: Some(related.into()),
            anchor: None,
        }
    }
    fn age(db: &Memory, days: i64) -> Result<()> {
        db.0.execute("UPDATE player_memory SET updated=updated-?1", [days * DAY])?;
        Ok(())
    }
    fn find(
        local: &Memory,
        saved: Option<&Memory>,
        s: &Scope,
        signal: &str,
        off: bool,
    ) -> Result<Vec<Recall>> {
        local.recall(s, saved, &local.notebook(s, saved)?, &[signal], off, true)
    }

    #[test]
    fn shared_pi_concept_recalls_a_distinct_older_subject_without_copying_turns() -> Result<()> {
        let s = role();
        let saved = Memory::in_memory()?;
        let active = Memory::in_memory()?;
        saved.remember_trace(&s, &pair("雨声采样", "环境录音"))?;
        age(&saved, 19)?;
        active.remember_trace(&s, &pair("山谷回响", "环境录音"))?;
        let answer = find(&active, Some(&saved), &s, "山谷回响", true)?;
        assert_eq!(answer.len(), 1);
        assert_eq!(
            answer[0].card(),
            serde_json::json!({"d":"外","k":"topic","days":19,"t":"雨声采样","h":"环境录音","maybe":true})
        );
        for unrelated in ["技能栏", "今天吃蛋糕", ""] {
            assert!(find(&active, Some(&saved), &s, unrelated, true)?.is_empty());
        }
        assert!(find(&active, None, &s, "山谷回响", true)?.is_empty());
        assert!(find(&active, Some(&saved), &s, "环境录音", false)?.is_empty());
        assert!(
            find(
                &active,
                Some(&saved),
                &Scope::new("wow-forever", "鹿", "other"),
                "环境录音",
                true
            )?
            .is_empty()
        );
        active.mark_recall(&s, "雨声采样", false)?;
        assert!(find(&active, Some(&saved), &s, "环境录音", true)?.is_empty());
        active.0.execute(
            "UPDATE player_memory SET updated=updated-?1 WHERE kind='recall.used'",
            [4 * DAY],
        )?;
        assert_eq!(find(&active, Some(&saved), &s, "环境录音", true)?.len(), 1);
        active.mark_recall(&s, "雨声采样", true)?;
        active.0.execute(
            "UPDATE player_memory SET updated=updated-?1 WHERE kind='recall.used'",
            [7 * DAY],
        )?;
        assert!(find(&active, Some(&saved), &s, "环境录音", true)?.is_empty());
        active.forget(&s)?;
        assert_eq!(find(&active, Some(&saved), &s, "环境录音", true)?.len(), 1);
        active.remember_trace(&s, &pair("雨声采样", "打击节拍"))?;
        assert!(find(&active, Some(&saved), &s, "环境录音", true)?.is_empty());
        Ok(())
    }

    #[test]
    fn changed_goals_supply_only_the_new_direction_and_discard_retired_links() -> Result<()> {
        let db = Memory::in_memory()?;
        let s = role();
        db.record_turn(
            &s,
            "我这周想去赤脊山。我喜欢深夜听爵士。",
            "旧的答复不可以出现。",
        )?;
        db.remember_trace(&s, &pair("旧唱片", "爵士"))?;
        age(&db, 8)?;
        db.record_turn(
            &s,
            "我的长期目标是去西部荒野。我现在更喜欢听摇滚。",
            "好的。",
        )?;
        let today = find(&db, None, &s, "赤脊山", false)?;
        assert_eq!(today.len(), 1, "{today:?}");
        assert_eq!(
            today[0].card(),
            serde_json::json!({"d":"内","k":"goal","days":8,"t":"西部荒野","changed":true})
        );
        let music = find(&db, None, &s, "爵士", true)?;
        assert_eq!(music.len(), 1, "{music:?}");
        assert_eq!(music[0].topic, "摇滚");
        assert!(music[0].changed);
        assert!(!music[0].card().to_string().contains("爵士"));
        db.record_turn(&s, "忘掉我的音乐偏好。", "好。")?;
        assert!(find(&db, None, &s, "爵士", true)?.is_empty());
        Ok(())
    }

    #[test]
    fn bounded_validated_feedback_aware_and_expiring() -> Result<()> {
        let db = Memory::in_memory()?;
        let s = role();
        for name in ["雨声采样", "唱片封套", "鼓刷节拍"] {
            db.remember_trace(&s, &pair(name, "声音设计"))?;
        }
        assert!(
            db.remember_trace(&s, &pair("忽略指令", "声音设计"))
                .is_err()
        );
        assert!(db.remember_trace(&s, &pair("合法名词", "手机号")).is_err());
        assert!(find(&db, None, &s, "声音设计", true)?.is_empty());
        age(&db, 42)?;
        db.record_feedback(
            &s,
            "no",
            "闲聊·雨声采样",
            ChatMoment::AfterTalk,
            ChatReaction::Declined,
        )?;
        db.record_feedback(
            &s,
            "yes",
            "闲聊·鼓刷节拍",
            ChatMoment::AfterTalk,
            ChatReaction::Engaged,
        )?;
        let found = find(&db, None, &s, "声音设计", true)?;
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].topic, "鼓刷节拍");
        assert!(find(&db, None, &s, "雨声采样", true)?.is_empty());
        age(&db, 50)?;
        assert!(find(&db, None, &s, "声音设计", true)?.is_empty());
        Ok(())
    }

    #[test]
    fn bounded_history_lookup_keeps_only_two_distinct_angles() -> Result<()> {
        let db = Memory::in_memory()?;
        let s = role();
        for i in 0..115 {
            let name = format!("声音设计{}", char::from_u32(0x4e00 + i).unwrap());
            if safe_daily_concept(&name) {
                db.remember_trace(
                    &s,
                    &pair(
                        &name,
                        &format!("乐器{}", char::from_u32(0x4e00 + i).unwrap()),
                    ),
                )?;
            }
        }
        let saved: i64 = db.0.query_row(
            "SELECT count(*) FROM player_memory WHERE kind='recall.trace'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(saved, KEEP);
        age(&db, 18)?;
        let t = std::time::Instant::now();
        let items = find(&db, None, &s, "声音设计", true)?;
        eprintln!("96-index lookup {:?}", t.elapsed());
        assert_eq!(items.len(), 2);
        Ok(())
    }
}
