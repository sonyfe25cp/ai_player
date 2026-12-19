//! A recall hint never contains a transcript or turns an old value into an
//! active one. Earlier labels are reserved for matching locally.
use super::{Notebook, Suggestion, daily_chat_term, game_chat_term, knowledge, matches_chat_topic};
use crate::memory::{Insight, Scope, interest_slot, safe_chat_concept, trim_history};
use anyhow::Result;
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, BTreeSet};

const DAY: i64 = 86_400;

fn days(age: i64) -> u32 {
    u32::try_from(age.max(0) / DAY).unwrap_or(u32::MAX)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evolution {
    pub kind: &'static str,
    pub label: String,
    pub previous: Option<String>,
    pub previous_days: Option<u32>,
    pub daily: bool,
    pub age_days: u32,
    pub tentative: bool,
}

fn category(slot: &str) -> Option<&'static str> {
    match slot {
        "计划" | "长期目标" => Some("goal"),
        "交流偏好" | "组队偏好" => None,
        _ if slot == "兴趣" || slot.ends_with("偏好") => Some("preference"),
        _ => None,
    }
}

fn public(game: &str, label: &str) -> bool {
    safe_chat_concept(label)
        && (daily_chat_term(label, label)
            || game_chat_term(label)
            || knowledge::mentions(game, label).iter().any(|n| n == label))
}

// Use the same allowlisted nouns as the short chat summary, but independently
// of current permissions: even a closed noun must remain matchable as a veto.
fn term(game: &str, text: &str) -> Option<String> {
    let vocabulary = Notebook {
        game: game.into(),
        ..Notebook::default()
    };
    let (topic, detail) = vocabulary.recent_chat_term(text, true)?;
    let label = detail
        .filter(|d| {
            daily_chat_term(&topic, d) || (game_chat_term(d) && matches_chat_topic(&topic, d))
        })
        .unwrap_or(topic);
    public(game, &label).then_some(label)
}

fn suggested(game: &str, item: &Insight) -> Option<String> {
    if item.text.is_empty() || !item.valid() {
        return None;
    }
    match item.kind.as_str() {
        "thread" => {
            // The player-input guard rejects "聊完". A validated description
            // of an unfinished discussion often contains its negation.
            let text = item.text.replace("没聊完", " ").replace("未聊完", " ");
            term(game, &format!("{} {text}", item.key))
        }
        "goal" => term(game, &format!("{} {}", item.text, item.anchor)),
        "preference" if category(&item.key).is_some() => term(game, &item.text),
        _ => None,
    }
}

fn decode(kind: &str, slot: &str, value: &str) -> Option<Suggestion> {
    let s = serde_json::from_str::<Suggestion>(value).ok()?;
    (s.item.key == slot && kind.strip_prefix("inferred.") == Some(&s.item.kind) && s.item.valid())
        .then_some(s)
}

/// Store only the displaced public noun, its age and the replacement noun.
/// A later note with the same meaning is a refresh, not a change. The enclosing
/// transaction also writes the new value, so these cannot disagree on failure.
pub(in crate::memory) fn remember_change(
    db: &Connection,
    scope: &Scope,
    kind: &str,
    slot: &str,
    value: &str,
) -> Result<()> {
    if !matches!(kind, "fact" | "inferred.goal" | "inferred.preference") {
        return Ok(());
    }
    let Some(class) = category(slot) else {
        return Ok(());
    };
    if kind == "fact" && value.is_empty() && class == "preference" {
        // A forgotten preference must not become "changed from X" later.
        db.execute(
            "DELETE FROM player_memory WHERE scope=?1 AND kind='retired' AND instr(slot,?2)=1",
            params![scope.0, format!("{slot}|")],
        )?;
        // Keep only a slot boundary. If access to a second database returns
        // after a new preference is set, its older label is still forgotten.
        db.execute(
            "INSERT INTO player_memory(scope,kind,slot,value) VALUES(?1,'retired',?2,'')",
            params![scope.0, format!("{slot}|")],
        )?;
        return Ok(());
    }
    let mut stmt = db.prepare_cached(
        "SELECT kind,value,unixepoch()-updated FROM player_memory WHERE scope=?1
         AND slot=?2 AND kind IN ('fact',?3) ORDER BY id DESC",
    )?;
    let mut rows = stmt.query(params![scope.0, slot, format!("inferred.{class}")])?;
    let mut old = None;
    let mut explicit = false;
    while let Some(row) = rows.next()? {
        let source: String = row.get(0)?;
        let text: String = row.get(1)?;
        let age: i64 = row.get(2)?;
        if source == "fact" {
            explicit = true;
            old = term(&scope.1, &text).map(|label| (label, age));
            break;
        }
        if let Some(s) = decode(&source, slot, &text) {
            old = suggested(&scope.1, &s.item).map(|label| (label, age));
            if s.replaces_goal {
                break;
            }
        }
    }
    let Some((before, age)) = old else {
        return Ok(());
    };
    let next = if kind == "fact" {
        term(&scope.1, value)
    } else {
        let Some(s) = decode(kind, slot, value) else {
            return Ok(());
        };
        if explicit && !s.replaces_goal {
            return Ok(());
        }
        suggested(&scope.1, &s.item)
    };
    if next.as_ref() == Some(&before) {
        return Ok(());
    }
    let expired = (class == "goal" && age > if slot == "计划" { DAY } else { 30 * DAY })
        || (!explicit && age > 30 * DAY);
    let after = next.filter(|_| !expired).unwrap_or_default();
    db.execute(
        "INSERT OR REPLACE INTO player_memory(scope,kind,slot,value) VALUES(?1,'retired',?2,?3)",
        params![
            scope.0,
            format!("{slot}|{before}"),
            serde_json::to_string(&(after, age))?
        ],
    )?;
    trim_history(db, scope, "retired", 48)
}

#[derive(Default, Debug)]
pub(super) struct History {
    ages: BTreeMap<(String, String), i64>,
    past: Vec<Past>,
}

#[derive(Debug)]
struct Past {
    slot: String,
    label: String,
    age: i64,
    // None denotes a lower-priority store, "" denotes an explicit end.
    next: Option<String>,
}

impl History {
    pub(super) fn stamp(&mut self, kind: &str, slot: &str, age: i64) {
        self.ages.insert((kind.into(), slot.into()), age);
    }
    pub(super) fn age(&self, kind: &str, slot: &str) -> i64 {
        self.ages
            .get(&(kind.into(), slot.into()))
            .copied()
            .unwrap_or_default()
    }
    pub(super) fn shadow(
        &mut self,
        game: &str,
        kind: &str,
        slot: &str,
        value: &str,
        age: i64,
        expired: bool,
    ) {
        let label = match kind {
            "fact" if category(slot).is_some() => term(game, value),
            "inferred.preference" | "inferred.goal" | "inferred.thread" => {
                decode(kind, slot, value).and_then(|s| suggested(game, &s.item))
            }
            _ => None,
        };
        if let Some(label) = label {
            self.past.push(Past {
                slot: slot.into(),
                label,
                age,
                next: expired.then(String::new),
            });
        }
    }
    pub(super) fn withdraw_thread(&mut self, game: &str, slot: &str) {
        if let Some(label) = term(game, slot) {
            self.past.push(Past {
                slot: String::new(),
                label,
                age: 0,
                next: Some(String::new()),
            });
        }
    }
    pub(super) fn retired(&mut self, game: &str, key: &str, value: &str, age: i64) {
        if let Some(slot) = key.strip_suffix('|')
            && category(slot).is_some()
            && value.is_empty()
        {
            self.past.push(Past {
                slot: slot.into(),
                label: String::new(),
                age,
                next: Some(String::new()),
            });
            return;
        }
        if let Some((slot, label)) = key.split_once('|')
            && category(slot).is_some()
            && public(game, label)
            && let Ok((after, before)) = serde_json::from_str::<(String, i64)>(value)
            && before >= 0
            && (after.is_empty() || public(game, &after))
        {
            self.past.push(Past {
                slot: slot.into(),
                label: label.into(),
                age: age.saturating_add(before),
                next: Some(after),
            });
        }
    }
}

impl Notebook {
    pub fn permits_recall(&self, label: &str) -> bool {
        let label = label.trim_start_matches("闲聊·");
        if !self.permits_seed(label) || (self.game_only() && daily_chat_term(label, label)) {
            return false;
        }
        let explicit = || {
            self.facts.iter().any(|(slot, value)| {
                category(slot).is_some() && term(&self.game, value).as_deref() == Some(label)
            })
        };
        if !self.cleared_preferences.is_empty()
            && (self.cleared_preferences.contains(interest_slot(label))
                || self
                    .dialogue_topic(label)
                    .is_some_and(|topic| self.cleared_preferences.contains(interest_slot(&topic))))
        {
            return explicit();
        }
        let matches =
            |past: &str| matches_chat_topic(label, past) || matches_chat_topic(past, label);
        if self.completed.iter().any(|s| matches(s)) {
            return explicit();
        }
        let mut retired = self.history.past.iter().filter(|p| matches(&p.label));
        let Some(past) = retired.next() else {
            return true;
        };
        // Only a fresh explicit statement may reinstate the retired noun.
        // A validated change within the same category (jazz → rock) may
        // still use its distinct new label, without reactivating the old one.
        explicit()
            || (past.label != label
                && past.next.as_deref().is_none_or(|new| new == label)
                && !retired.any(|p| p.label == label)
                && self.guesses.iter().any(|item| {
                    item.key == past.slot
                        && item.kind != "thread"
                        && suggested(&self.game, item).as_deref() == Some(label)
                }))
    }

    pub fn evolution(&self) -> Vec<Evolution> {
        let mut result = Vec::new();
        let mut add = |kind, slot: &str, label: String, age: i64, tentative| {
            if !self.permits_recall(&label) {
                return;
            }
            let daily = daily_chat_term(&label, &label);
            let prior = matches!(kind, "goal" | "preference")
                .then(|| self.history.past.iter().find(|p| p.slot == slot))
                .flatten()
                .filter(|p| {
                    p.label != label
                        && p.next.as_ref().is_none_or(|to| to == &label)
                        && daily_chat_term(&p.label, &p.label) == daily
                        && self.permits_seed(&p.label)
                });
            result.push(Evolution {
                kind,
                label,
                daily,
                age_days: days(age),
                tentative,
                previous: prior.map(|p| p.label.clone()),
                previous_days: prior.map(|p| days(p.age)),
            });
        };
        for (slot, value) in &self.facts {
            if let Some(kind) = category(slot)
                && let Some(label) = term(&self.game, value)
            {
                add(kind, slot, label, self.history.age("fact", slot), false);
            }
        }
        for s in &self.subjects {
            if !s.cooling
                && s.age >= 600
                && (s.state == "later" || (s.state == "active" && s.mentions >= 2 && s.age >= DAY))
                && let Some(label) = term(&self.game, &s.label)
            {
                add(
                    if s.state == "later" {
                        "thread"
                    } else {
                        "topic"
                    },
                    "",
                    label,
                    s.age,
                    false,
                );
            }
        }
        for item in &self.guesses {
            let source = format!("inferred.{}", item.kind);
            if self
                .recently_used
                .contains(&format!("{source}:{}", item.key))
            {
                continue;
            }
            let Some(label) = suggested(&self.game, item) else {
                continue;
            };
            let kind = match item.kind.as_str() {
                "preference" if !self.facts.contains_key(interest_slot(&label)) => "preference",
                "goal" => "goal",
                "thread" => "thread",
                _ => continue,
            };
            add(
                kind,
                &item.key,
                label,
                self.history.age(&source, &item.key),
                true,
            );
        }
        result.sort_by_key(|e| {
            (
                e.tentative,
                match e.kind {
                    "goal" => 0,
                    "preference" => 1,
                    "thread" => 2,
                    _ => 3,
                },
                e.previous.is_none(),
                e.age_days,
            )
        });
        let mut seen = BTreeSet::new();
        result.retain(|e| seen.insert(e.label.clone()));
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::Memory;

    fn player() -> Scope {
        Scope::new("wow-forever", "小鹿", "model")
    }

    fn age(db: &Memory, secs: i64) -> Result<()> {
        db.0.execute("UPDATE player_memory SET updated=updated-?1", [secs])?;
        db.0.execute("UPDATE player_subjects SET updated=updated-?1", [secs])?;
        Ok(())
    }

    fn guess(kind: &str, key: &str, text: &str) -> Insight {
        Insight {
            kind: kind.into(),
            key: key.into(),
            text: text.into(),
            anchor: String::new(),
        }
    }

    #[test]
    fn replacements_keep_one_public_previous_value_with_its_own_age() -> Result<()> {
        let db = Memory::in_memory()?;
        let scope = player();
        db.record_turn(&scope, "我这周想去赤脊山。我喜欢深夜听爵士。", "好")?;
        age(&db, 4 * DAY)?;
        db.record_turn(
            &scope,
            "我的长期目标是去西部荒野。我现在更喜欢听摇滚。",
            "记住了",
        )?;
        db.record_turn(&scope, "我喜欢摇滚。", "嗯")?;
        let book = db.notebook(&scope, None)?;
        let items = book.evolution();
        assert_eq!(items.len(), 2, "{items:?}");
        for (e, (kind, label, previous, daily)) in items.iter().zip([
            ("goal", "西部荒野", "赤脊山", false),
            ("preference", "摇滚", "爵士", true),
        ]) {
            assert_eq!(
                (e.kind, e.label.as_str(), e.previous.as_deref(), e.daily),
                (kind, label, Some(previous), daily)
            );
            assert_eq!(
                (e.age_days, e.previous_days, e.tentative),
                (0, Some(4), false)
            );
            assert!(!book.permits_recall(previous));
            assert!(book.permits_recall(label));
        }
        let raw: String = db.0.query_row(
            "SELECT group_concat(slot||value) FROM player_memory WHERE kind='retired'",
            [],
            |r| r.get(0),
        )?;
        assert!(!raw.contains("深夜") && !raw.contains("我") && !raw.contains("记住了"));
        db.record_turn(&scope, "忘掉我的音乐偏好", "好")?;
        let book = db.notebook(&scope, None)?;
        assert!(!book.permits_recall("爵士") && !book.permits_recall("摇滚"));
        assert!(!book.evolution().iter().any(|x| x.daily));
        db.record_turn(&scope, "我喜欢听民谣", "好")?;
        assert!(
            db.notebook(&scope, None)?
                .evolution()
                .iter()
                .find(|x| x.daily)
                .unwrap()
                .previous
                .is_none()
        );
        db.forget(&scope)?;
        assert!(db.notebook(&scope, None)?.evolution().is_empty());
        assert!(db.notebook(&scope, None)?.permits_recall("爵士"));
        Ok(())
    }

    #[test]
    fn expired_completed_and_cancelled_goals_never_supply_old_trace_suggestions() -> Result<()> {
        let db = Memory::in_memory()?;
        let scope = player();
        db.record_turn(&scope, "我今天想去赤脊山。我这周想去西部荒野。", "好")?;
        age(&db, DAY + 2)?;
        let book = db.notebook(&scope, None)?;
        assert!(!book.permits_recall("赤脊山"));
        assert_eq!(book.evolution()[0].label, "西部荒野");
        age(&db, 30 * DAY)?;
        let book = db.notebook(&scope, None)?;
        assert!(book.evolution().is_empty() && !book.permits_recall("西部荒野"));
        db.record_turn(&scope, "我想去湖畔镇。", "行")?;
        assert!(db.notebook(&scope, None)?.evolution()[0].previous.is_none());
        db.record_turn(&scope, "我做完了。", "好")?;
        db.record_turn(&scope, "我想钓鱼。", "行")?;
        db.record_turn(&scope, "取消计划。", "好")?;
        age(&db, 45 * DAY)?;
        let book = db.notebook(&scope, None)?;
        assert!(book.evolution().is_empty());
        for label in ["湖畔镇", "钓鱼", "鱼竿"] {
            assert!(!book.permits_recall(label), "{label}");
        }
        db.record_turn(&scope, "我想去湖畔镇。", "行")?;
        assert!(db.notebook(&scope, None)?.permits_recall("湖畔镇"));
        Ok(())
    }

    #[test]
    fn only_authorized_layers_can_supply_a_previous_value_or_a_redirect() -> Result<()> {
        let session = Memory::in_memory()?;
        let disk = Memory::in_memory()?;
        let scope = player();
        disk.record_turn(&scope, "我这周想去赤脊山。我喜欢听爵士。", "好")?;
        age(&disk, 3 * DAY)?;
        session.record_turn(&scope, "我喜欢摇滚。", "好")?;
        session.record_turn(&scope, "沿着西边走吧。", "行")?;
        session.apply_evidenced(
            &scope,
            &[guess("goal", "长期目标", "或许改去西部荒野")],
            &["长期目标".into()],
        )?;
        assert!(
            session
                .notebook(&scope, None)?
                .evolution()
                .iter()
                .all(|e| e.previous.is_none())
        );
        let merged = session.notebook(&scope, Some(&disk))?;
        let evolution = merged.evolution();
        assert_eq!(evolution.len(), 2, "{evolution:?}");
        assert!(evolution.iter().all(|e| e.previous_days == Some(3)));
        assert!(evolution.iter().any(|e| e.label == "西部荒野"
            && e.tentative
            && e.previous.as_deref() == Some("赤脊山")));
        assert!(!merged.permits_recall("赤脊山") && !merged.permits_recall("爵士"));
        session.apply_insights(&scope, &[guess("goal", "长期目标", "")])?;
        let merged = session.notebook(&scope, Some(&disk))?;
        assert!(merged.fact("长期目标").is_none());
        assert!(!merged.permits_recall("赤脊山") && !merged.permits_recall("西部荒野"));
        session.record_turn(&scope, "忘掉音乐偏好。", "好")?;
        assert!(
            session
                .notebook(&scope, Some(&disk))?
                .evolution()
                .is_empty()
        );
        session.record_turn(&scope, "我喜欢听民谣。", "好")?;
        let merged = session.notebook(&scope, Some(&disk))?;
        assert_eq!(merged.evolution()[0].label, "民谣");
        assert_eq!(merged.evolution()[0].previous, None);
        assert!(!merged.permits_recall("爵士"));
        Ok(())
    }

    #[test]
    fn inferred_changes_are_tentative_and_forgotten_aliases_stay_forgotten() -> Result<()> {
        let db = Memory::in_memory()?;
        let scope = player();
        db.apply_insights(&scope, &[guess("preference", "兴趣", "似乎喜欢听爵士")])?;
        age(&db, 3 * DAY)?;
        db.apply_insights(&scope, &[guess("preference", "兴趣", "似乎更喜欢摇滚")])?;
        let book = db.notebook(&scope, None)?;
        let e = book.evolution();
        assert_eq!(e.len(), 1);
        assert!(e[0].tentative && e[0].label == "摇滚" && e[0].previous.as_deref() == Some("爵士"));
        assert_eq!(e[0].previous_days, Some(3));
        assert!(!book.permits_recall("爵士"));
        db.record_turn(&scope, "我喜欢钓鱼。", "行")?;
        db.record_turn(&scope, "忘掉我的钓鱼偏好。", "好")?;
        let book = db.notebook(&scope, None)?;
        assert!(!book.permits_recall("鱼竿") && !book.permits_recall("钓鱼"));
        Ok(())
    }

    #[test]
    fn open_threads_keep_only_the_specific_noun_and_respect_cooldown_and_withdrawal() -> Result<()>
    {
        let session = Memory::in_memory()?;
        let disk = Memory::in_memory()?;
        let scope = player();
        for db in [&session, &disk] {
            db.record_turn(&scope, "回头再聊爵士。", "行")?;
            db.apply_insights(
                &scope,
                &[
                    guess("thread", "钓鱼", "鱼竿的选择还没聊完"),
                    guess("preference", "兴趣", "可能偏爱徒步"),
                ],
            )?;
            age(db, 2 * DAY)?;
        }
        let book = || session.notebook(&scope, Some(&disk));
        let e = book()?.evolution();
        assert!(
            e.iter()
                .any(|i| i.kind == "thread" && i.daily && i.label == "爵士" && !i.tentative)
        );
        assert!(
            e.iter()
                .any(|i| i.kind == "thread" && !i.daily && i.label == "鱼竿" && i.tentative)
        );
        assert!(
            e.iter()
                .any(|i| i.kind == "preference" && i.label == "徒步" && i.tentative)
        );
        assert!(e.iter().all(|i| i.age_days == 2 && i.previous.is_none()));
        session.note_topic(&scope, "闲聊·音乐")?;
        session.resume(&scope, "钓鱼")?;
        assert!(!book()?.evolution().iter().any(|i| i.kind == "thread"));
        age(&session, 21605)?;
        assert!(book()?.evolution().iter().any(|i| i.label == "鱼竿"));
        session.record_turn(&scope, "别再聊爵士。", "好")?;
        session.apply_insights(
            &scope,
            &[guess("thread", "钓鱼", ""), guess("preference", "兴趣", "")],
        )?;
        age(&session, DAY)?;
        let merged = book()?;
        assert!(merged.evolution().is_empty());
        for label in ["爵士", "钓鱼", "鱼竿", "徒步"] {
            assert!(!merged.permits_recall(label), "{label}");
        }
        Ok(())
    }
}
