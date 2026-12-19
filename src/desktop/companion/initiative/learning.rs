//! One delivered invitation can produce at most one observation. A submitted
//! reply is reserved until its foreground turn succeeds; a failed answer,
//! interruption or competing question cannot later turn into a timeout.
use super::{
    Binding, ChatMoment, ChatReaction, Companion, ConversationSeed, Duration, Initiative, Instant,
    Notebook, Scope, eligible_turn, reaction,
};
use crate::desktop::companion::fingerprint;
use azeroth_companion::{
    memory::chat_category,
    pi::{Action, Interest},
};
use std::time::{SystemTime, UNIX_EPOCH};

const WINDOW: Duration = Duration::from_secs(180);

pub(super) struct Opening {
    at: Instant,
    line: String,
    key: String,
    off_game: bool,
    novel: bool,
    moment: ChatMoment,
    // A statement was never a request for an answer. Even a question gets
    // no silence signal if gameplay, capture or local input intervened.
    uninterrupted_question: bool,
    reply: Option<Reply>,
}

struct Reply {
    query_id: String,
    busy: bool,
}

// Only an otherwise scheduled reflection can review an ambiguous answer.
// Keep timing and the link to the authorized turn on the desktop.
pub(super) struct Review {
    turn: u64,
    topic: &'static str,
    off_game: bool,
    moment: ChatMoment,
}

impl Initiative {
    pub(super) fn recent_invitation(&self, now: Instant) -> Option<(&str, &str, bool)> {
        let o = self.opening.as_ref()?;
        (self.enabled
            && !self.silent
            && o.reply.is_none()
            && now.saturating_duration_since(o.at) < WINDOW)
            .then_some((o.key.trim_start_matches("闲聊·"), &o.line, o.off_game))
    }

    pub(super) fn delivered(&mut self, now: Instant, seed: &ConversationSeed, line: &str) {
        self.flow.clear_thread();
        self.rhythm.waiting = true;
        self.review = None;
        self.opening = Some(Opening {
            at: now,
            line: line.to_owned(),
            key: seed.key.clone(),
            off_game: seed.off_game,
            novel: matches!(seed.kind, "discovery" | "recall" | "recalled_thread"),
            moment: self.rhythm.moment(now),
            uninterrupted_question: line.contains(['?', '？']),
            reply: None,
        });
    }

    pub(in crate::desktop) fn suspend_silence(&mut self) {
        self.drop_extra();
        if let Some(o) = self.opening.as_mut() {
            o.uninterrupted_question = false;
        }
    }

    pub(super) fn submit(&mut self, now: Instant, scope: &Scope, query: &str) {
        self.bind(scope);
        self.cancel();
        self.rhythm.player(now);
        self.next_search = None;
        let Some(mut o) = self.opening.take() else {
            return;
        };
        if !self.enabled
            || self.silent
            || o.reply.is_some()
            || now.saturating_duration_since(o.at) >= WINDOW
            || !eligible_turn(query, "ok")
        {
            return;
        }
        o.reply = Some(Reply {
            query_id: fingerprint(query),
            busy: self.rhythm.focused(now),
        });
        self.opening = Some(o);
    }

    pub(in crate::desktop::companion) fn review_for_batch(
        &self,
        scope: &Scope,
        book: &Notebook,
    ) -> Option<(u64, &'static str)> {
        let review = self.review.as_ref()?;
        (self.learn
            && self.enabled
            && !self.silent
            && self.rhythm.scope.as_ref() == Some(scope)
            && !book.no_chatter()
            && (!review.off_game || (self.outside && !book.game_only())))
        .then_some((review.turn, review.topic))
    }

    pub(in crate::desktop) fn abandon_reply(&mut self) {
        self.flow.cancel();
        if self.opening.as_ref().is_some_and(|o| o.reply.is_some()) {
            self.opening = None;
        }
    }
}

impl Companion {
    pub(in crate::desktop) fn text_chat_reply(&self, query: &str) -> bool {
        self.initiative.flow.matches(query)
    }

    fn feedback_event(
        &mut self,
        binding: &Binding,
        key: &str,
        moment: ChatMoment,
        reaction: ChatReaction,
        concept_domain: Option<bool>,
    ) {
        let d = &mut self.initiative;
        if !d.learn || !d.enabled || d.silent || d.rhythm.scope.as_ref() != Some(&binding.scope) {
            return;
        }
        self.notes = None;
        d.effective = None;
        d.next_search = None;
        // The same event is mirrored to both permitted layers. Only the
        // identifier, broad timing category, topic and reaction reach SQLite.
        let epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let id = format!("{:032x}", epoch | (u128::from(std::process::id()) << 96));
        for db in [
            Some(&self.session),
            self.saved.as_ref().filter(|_| binding.identified),
        ]
        .into_iter()
        .flatten()
        {
            let result = match concept_domain {
                Some(daily) => {
                    db.record_concept_feedback(&binding.scope, &id, key, daily, moment, reaction)
                }
                None => db.record_feedback(&binding.scope, &id, key, moment, reaction),
            };
            if let Err(e) = result {
                self.error = Some(format!("保存闲聊反馈失败 · {e}"));
            }
        }
    }

    pub(in crate::desktop::companion) fn complete_reply(
        &mut self,
        binding: &Binding,
        query: &str,
        answer: &str,
        turn: Option<u64>,
    ) {
        let d = &mut self.initiative;
        if d.rhythm.scope.as_ref() != Some(&binding.scope) {
            return;
        }
        if let Some(o) = d.opening.take()
            && let Some(reply) = &o.reply
            && reply.query_id == fingerprint(query.trim())
        {
            let choice = d.flow.choice(query);
            let quiet = choice.is_some_and(|c| c.action == Action::Quiet);
            if !eligible_turn(query, if quiet { "ok" } else { answer })
                || reply.busy
                || d.rhythm.focused(Instant::now())
            {
                return;
            }
            // Changing the subject does not show interest in the *old* topic.
            // An uncertain estimate is never turned into a negative sample.
            let reaction = choice.and_then(|c| match (c.interest, c.action) {
                (Interest::Low, Action::Shift) => Some(ChatReaction::Declined),
                (_, Action::Shift) => None,
                (Interest::High, _) => Some(ChatReaction::Engaged),
                (Interest::Low, _) => Some(ChatReaction::Brief),
                (Interest::Neutral, _) => None,
            });
            if let Some(reaction) = reaction {
                self.feedback_event(
                    binding,
                    &o.key,
                    o.moment,
                    reaction,
                    o.novel.then_some(o.off_game),
                );
            } else if d.learn
                && !choice.is_some_and(|c| c.action == Action::Shift)
                && let Some(turn) = turn
                && let Some(topic) = chat_category(&o.key)
                && reaction::reviewable(query)
            {
                d.review = Some(Review {
                    turn,
                    topic,
                    off_game: o.off_game,
                    moment: o.moment,
                });
            }
        }
    }

    pub(in crate::desktop::companion) fn confirm_engagement(
        &mut self,
        binding: &Binding,
        turn: u64,
    ) -> bool {
        if self
            .initiative
            .review_for_batch(&binding.scope, &self.notebook(binding))
            .is_some_and(|(id, _)| id == turn)
            && let Some(review) = self.initiative.review.take()
        {
            self.feedback_event(
                binding,
                review.topic,
                review.moment,
                ChatReaction::Engaged,
                None,
            );
            return true;
        }
        false
    }

    pub(super) fn expire_opening(&mut self, binding: &Binding, now: Instant) {
        let d = &mut self.initiative;
        if d.opening
            .as_ref()
            .is_some_and(|o| o.reply.is_none() && now.saturating_duration_since(o.at) >= WINDOW)
            && let Some(o) = d.opening.take()
            && o.uninterrupted_question
            && d.waiting()
            && !d.focused(now)
            && d.rhythm.fresh(now)
        {
            self.feedback_event(binding, &o.key, o.moment, ChatReaction::Unanswered, None);
        }
    }

    pub(in crate::desktop::companion) fn clear_feedback(
        &mut self,
        binding: &Binding,
    ) -> anyhow::Result<()> {
        self.initiative.discard_feedback_context();
        self.notes = None;
        self.session.clear_feedback(&binding.scope)?;
        if let Some(db) = self.saved.as_ref().filter(|_| binding.identified) {
            db.clear_feedback(&binding.scope)?;
        }
        self.show_notes(binding);
        Ok(())
    }
}

/// Learning can narrow a user's ceiling but cannot raise it, override a
/// refusal, shorten the initial settle time or authorize another request.
#[derive(Clone, Copy, Debug)]
pub(super) struct Pace {
    pub limit: usize,
    pub gap: Duration,
    pub score: i32,
    pub slow: bool,
}

impl Pace {
    pub fn for_chat(d: &Initiative, book: &Notebook, now: Instant) -> Self {
        let mut level = 0;
        let mut score = 0;
        if d.learn {
            let feedback = book.feedback();
            score = feedback.moment_score(d.rhythm.moment(now));
            level = feedback.pace().max(match score {
                ..=-10 => 2,
                -9..=-4 => 1,
                _ => 0,
            });
        }
        let (limit, minutes) = match level {
            0 => (d.limit, 3),
            1 => (d.limit.div_ceil(2), 10),
            _ => (1, 30),
        };
        Self {
            limit: if book.quiet() { 1 } else { limit },
            gap: Duration::from_secs(minutes * 60),
            score,
            slow: level > 0,
        }
    }

    pub fn description(&self) -> String {
        let mode = if self.slow {
            "已放慢"
        } else {
            "当前节奏"
        };
        format!(
            "{mode} · 每小时最多 {} 次，至少间隔 {} 分钟",
            self.limit,
            self.gap.as_secs() / 60
        )
    }
}
