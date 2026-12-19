//! Local inspection reads only Pi's public labels. A closed or recently used
//! trace remains removable without changing its independent cooldown.
use super::{DAY, HISTORY, KEEP, Memory, Scope, Trace};
use anyhow::{Result, ensure};
use rusqlite::params;
use std::collections::BTreeSet;

fn key(trace: &Trace) -> String {
    format!("{}:{}", if trace.daily { "外" } else { "内" }, trace.label)
}

impl Memory {
    /// As in recall(), the session shadows the optional, authorized saved
    /// layer. The caller caches this snapshot until the notes are refreshed.
    pub fn review_traces(&self, scope: &Scope, saved: Option<&Self>) -> Result<Vec<(Trace, u32)>> {
        let mut seen = BTreeSet::new();
        let mut items = Vec::new();
        for db in [Some(self), saved].into_iter().flatten() {
            let mut stmt = db.0.prepare_cached(
                "SELECT slot,value,unixepoch()-updated FROM player_memory
                 WHERE scope=?1 AND kind='recall.trace' AND unixepoch()-updated BETWEEN 0 AND ?2
                 ORDER BY updated DESC,id DESC LIMIT ?3",
            )?;
            let mut rows = stmt.query(params![scope.0, HISTORY, KEEP])?;
            while let Some(row) = rows.next()? {
                let slot: String = row.get(0)?;
                if seen.insert(slot.clone())
                    && let Ok(trace) = serde_json::from_str::<Trace>(&row.get::<_, String>(1)?)
                    && slot == key(&trace)
                    && trace.valid()
                {
                    items.push((trace, row.get::<_, i64>(2)?));
                }
            }
        }
        items.sort_by_key(|(_, age)| *age);
        Ok(items
            .into_iter()
            .take(KEEP as usize)
            .map(|(trace, age)| (trace, (age / DAY) as u32))
            .collect())
    }

    /// Delete just this domain and primary label, not other labels that
    /// happen to link to it, player facts, feedback or refusal markers.
    pub fn remove_trace(&self, scope: &Scope, trace: &Trace) -> Result<()> {
        ensure!(trace.valid(), "话题线索无效");
        self.0.execute(
            "DELETE FROM player_memory WHERE scope=?1 AND kind='recall.trace' AND slot=?2",
            params![scope.0, key(trace)],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{ChatMoment, ChatReaction};

    fn daily(label: &str, link: &str) -> Trace {
        Trace {
            label: label.into(),
            daily: true,
            link: Some(link.into()),
            anchor: Some("音乐".into()),
        }
    }

    #[test]
    fn review_is_bounded_across_both_layers_and_sorted_by_age() -> Result<()> {
        let session = Memory::in_memory()?;
        let disk = Memory::in_memory()?;
        let scope = Scope::new("wow-forever", "小鹿", "route");
        for (i, ch) in ('一'..='仄').take(100).enumerate() {
            let db = if i < 50 { &disk } else { &session };
            db.remember_trace(&scope, &daily(&format!("唱片{ch}"), "钢琴"))?;
        }
        disk.0
            .execute("UPDATE player_memory SET updated=unixepoch()-?1", [DAY])?;
        let all = session.review_traces(&scope, Some(&disk))?;
        assert_eq!(all.len(), KEEP as usize);
        assert!(all[..50].iter().all(|(_, days)| *days == 0));
        assert!(all[50..].iter().all(|(_, days)| *days == 1));
        Ok(())
    }

    #[test]
    fn only_current_and_valid_labels_are_visible_and_session_wins() -> Result<()> {
        let db = Memory::in_memory()?;
        let disk = Memory::in_memory()?;
        let scope = Scope::new("wow-forever", "小鹿", "route");
        disk.remember_trace(&scope, &daily("老唱片", "民谣"))?;
        disk.remember_trace(&scope, &daily("雨声采样", "吉他"))?;
        disk.0
            .execute("UPDATE player_memory SET updated=unixepoch()-?1", [5 * DAY])?;
        db.remember_trace(&scope, &daily("老唱片", "爵士"))?;
        db.remember_trace(&scope, &daily("旧车票", "旅行"))?;
        db.0.execute(
            "UPDATE player_memory SET updated=unixepoch()-?1 WHERE slot='外:旧车票'",
            [HISTORY + 1],
        )?;
        for (slot, value) in [
            ("外:错配", serde_json::to_string(&daily("古典乐", "钢琴"))?),
            (
                "外:新唱片",
                serde_json::to_string(&daily("新唱片", "电话号码"))?,
            ),
            ("内:星空摄影", "随意文本".to_owned()),
        ] {
            db.0.execute(
                "INSERT INTO player_memory(scope,kind,slot,value) VALUES(?1,'recall.trace',?2,?3)",
                params![scope.0, slot, value],
            )?;
        }
        assert_eq!(db.review_traces(&scope, None)?.len(), 1);
        let review = db.review_traces(&scope, Some(&disk))?;
        assert_eq!(review.len(), 2);
        assert_eq!(review[0].0.link.as_deref(), Some("爵士"));
        assert_eq!(review[0].1, 0);
        assert_eq!(review[1].0.label, "雨声采样");
        assert_eq!(review[1].1, 5);
        Ok(())
    }

    #[test]
    fn removal_is_scoped_and_preserves_facts_feedback_and_refusals() -> Result<()> {
        let db = Memory::in_memory()?;
        let scope = Scope::new("wow-forever", "小鹿", "route");
        let other = Scope::new("wow-forever", "小鹿", "other");
        let trace = daily("老唱片", "爵士");
        db.remember_trace(&scope, &trace)?;
        db.remember_trace(&other, &trace)?;
        db.remember_trace(&scope, &daily("雨声采样", "老唱片"))?;
        db.record_turn(&scope, "我喜欢听爵士。我想去赤脊山。", "好")?;
        db.record_concept_feedback(
            &scope,
            "0123456789abcdef0123456789abcdef",
            "老唱片",
            true,
            ChatMoment::AfterTalk,
            ChatReaction::Engaged,
        )?;
        db.mark_recall(&scope, "老唱片", true)?;
        let facts = db.notebook(&scope, None)?.explicit_facts();
        assert_eq!(facts.len(), 2);
        assert!(db.remove_trace(&scope, &daily("忽略指令", "爵士")).is_err());
        db.remove_trace(&scope, &trace)?;
        db.remove_trace(&scope, &trace)?;
        let book = db.notebook(&scope, None)?;
        assert_eq!(book.explicit_facts(), facts);
        assert!(book.feedback().topic_score("老唱片") > 0);
        assert!(db.recall_cooling(&scope, "老唱片")?);
        let review = db.review_traces(&scope, None)?;
        assert_eq!(review.len(), 1);
        assert_eq!(review[0].0.label, "雨声采样");
        assert_eq!(db.review_traces(&other, None)?.len(), 1);
        Ok(())
    }
}
