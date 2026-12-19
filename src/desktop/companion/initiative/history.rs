//! Cross-session association is an optional part of the existing text turns.
//! The memory layer ranks public words locally. Pi can use one or ignore all.
use super::{Binding, Companion, Instant, Notebook, Recall};
use azeroth_companion::{
    memory::{Trace, daily_chat_term, explicit_goal_turn, safe_daily_concept, safe_game_concept},
    pi::{Action, Interest},
};

impl Companion {
    pub(super) fn recall_ready(&self, b: &Binding, label: &str) -> bool {
        !self
            .permitted_stores(b)
            .any(|db| db.recall_cooling(&b.scope, label).unwrap_or(true))
    }

    pub(super) fn associations(
        &self,
        b: &Binding,
        book: &Notebook,
        now: Instant,
        query: Option<&str>,
        scene: &[&str],
    ) -> Vec<Recall> {
        let d = &self.initiative;
        let changed_mind = query.is_some_and(|q| {
            "别聊 不想聊 不要再 不喜欢 讨厌 换个话题 算了 说完 忘掉 忘记 别提 不提了 先不 提醒我"
                .split_whitespace()
                .any(|s| q.contains(s))
                || explicit_goal_turn(q)
        });
        if !d.enabled
            || !d.long_term
            || d.silent
            || d.focused(now)
            || book.no_chatter()
            || d.rhythm.scope.as_ref() != Some(&b.scope)
            || changed_mind
        {
            return vec![];
        }
        let outside = d.outside && !book.game_only();
        let mut cues: Vec<&str> = query.into_iter().collect();
        d.recent_signals(now, outside, &mut cues);
        cues.extend(scene.iter().copied().filter(|s| !s.ends_with('级')));
        if let Some(zone) = self.state.zone(now) {
            cues.push(zone);
        }
        let saved = self
            .saved
            .as_ref()
            .filter(|_| self.use_saved && b.identified);
        let mut items = self
            .session
            .recall(&b.scope, saved, book, &cues, outside, d.learn)
            .unwrap_or_default();
        items.retain(|r| {
            self.public_label(&r.topic, now)
                && r.hint.as_ref().is_none_or(|h| self.public_label(h, now))
        });
        items
    }

    pub(super) fn mark_association(&mut self, b: &Binding, label: &str, closed: bool) {
        for db in [
            Some(&self.session),
            self.saved.as_ref().filter(|_| b.identified),
        ]
        .into_iter()
        .flatten()
        {
            if let Err(e) = db.mark_recall(&b.scope, label, closed) {
                self.error = Some(format!("更新话题记录失败 · {e}"));
            }
        }
    }

    /// Only accepted, completed foreground generations get here. Never put
    /// the previous assistant opening or a reply transcript into the index.
    pub(super) fn index_exchange(
        &mut self,
        b: &Binding,
        q: &str,
        answer: &str,
        now: Instant,
        book: &Notebook,
    ) -> Option<String> {
        let d = &self.initiative;
        if !d.long_term || !d.flow.matches(q) || d.focused(now) {
            return None;
        }
        let choice = d.flow.choice(q)?;
        if choice.action == Action::Quiet {
            return None;
        }
        let outside = d.outside && !book.game_only();
        if choice.action == Action::Finish
            || (choice.action == Action::Shift && choice.interest == Interest::Low)
        {
            if let Some((term, daily)) = d.flow.ending_topic(q, d.last_topic(now))
                && (!daily || outside)
                && self.public_label(term, now)
                && (if daily {
                    safe_daily_concept(term)
                } else {
                    safe_game_concept(term, true)
                })
            {
                let label = term.to_string();
                self.mark_association(b, &label, true);
            }
            return None;
        }
        if let Some(item) = d.flow.offered(q)
            && (answer.contains(&item.topic)
                || item.hint.as_ref().is_some_and(|h| answer.contains(h)))
        {
            let label = item.topic.clone();
            self.mark_association(b, &label, false);
        }
        let d = &self.initiative;
        let (label, daily, related) = d.flow.semantic_pair(q)?;
        if choice.interest == Interest::Low
            || choice.action == Action::Shift
            || (daily && !outside)
            || explicit_goal_turn(q)
            || q.chars().count() < 4
            || "不要 别再 不聊 不喜欢 讨厌 不想聊 忘掉 忘记 换个话题 不提了"
                .split_whitespace()
                .any(|s| q.contains(s))
            || (choice.interest != Interest::High
                && !q.contains(label)
                && !related.is_some_and(|t| q.contains(t)))
        {
            return None;
        }
        let safe = |term: &str| {
            self.public_label(term, now)
                && !book.blocks(term)
                && (if daily {
                    safe_daily_concept(term)
                } else {
                    safe_game_concept(term, true)
                })
        };
        if !safe(label) || related.is_some_and(|a| !safe(a)) {
            return None;
        }
        let anchor = book
            .recent_chat_term(q, outside)
            .filter(|(topic, _)| daily_chat_term(topic, topic) == daily)
            .and_then(|(topic, hint)| {
                hint.into_iter()
                    .chain([topic])
                    .find(|v| v != label && Some(v.as_str()) != related && safe(v))
            });
        let record = Trace {
            label: label.to_owned(),
            daily,
            link: related.map(str::to_owned),
            anchor,
        };
        for db in [
            Some(&self.session),
            self.saved.as_ref().filter(|_| b.identified),
        ]
        .into_iter()
        .flatten()
        {
            if let Err(e) = db.remember_trace(&b.scope, &record) {
                self.error = Some(format!("记录话题线索失败 · {e}"));
            }
        }
        record.link
    }
}
