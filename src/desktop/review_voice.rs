//! Serialize the two answers without blocking the remote model or the UI.
use super::{App, Mood, PendingAnswer, Turn, assistant::speech_diff, egui, join_voice};
use anyhow::Result;
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DraftVoice {
    Silent,
    Playing(u64),
    Heard,
    Stopped,
}

pub(super) struct Review {
    after: u64,
    full: String,
    extra: Option<String>,
    voice_end: Option<Instant>,
}

impl Review {
    fn next(self, played: bool) -> Option<(String, Option<Instant>)> {
        if played {
            self.extra.map(|text| (text, None))
        } else {
            Some((self.full, self.voice_end))
        }
    }
}

impl App {
    pub(super) fn speak_review(
        &mut self,
        ctx: &egui::Context,
        turn: &Turn,
        pending: Option<&PendingAnswer>,
    ) {
        if !self.speech {
            return;
        }
        let ended = pending.and_then(|p| p.voice_end);
        let Some((state, draft)) = pending.and_then(|p| {
            p.preliminary
                .as_ref()
                .map(|(_, text)| (p.draft_voice, text))
        }) else {
            self.say_answer(ctx, turn.answer.clone(), ended);
            return;
        };
        let extra = || speech_diff::difference(&turn.question, draft, &turn.answer);
        match state {
            DraftVoice::Silent => {
                self.say_answer(ctx, turn.answer.clone(), ended);
            }
            DraftVoice::Heard => {
                if let Some(text) = extra() {
                    self.say(ctx, text);
                }
            }
            DraftVoice::Playing(after) if after == self.speech_id => {
                // Keep a fallback even for matching answers. A TTS request can
                // fail before it makes a sound while the review is in flight.
                self.queued_review = Some(Review {
                    after,
                    full: turn.answer.clone(),
                    extra: extra(),
                    voice_end: ended,
                });
            }
            DraftVoice::Playing(_) | DraftVoice::Stopped => {}
        }
    }

    pub(super) fn finish_speech(&mut self, ctx: &egui::Context, id: u64, result: Result<()>) {
        self.speaking_cancel = None;
        join_voice(&mut self.speaking_worker);
        self.narrator.previewing = false;
        if let Some(pending) = &mut self.pending_answer
            && pending.draft_voice == DraftVoice::Playing(id)
        {
            pending.draft_voice = if result.is_ok() {
                DraftVoice::Heard
            } else {
                DraftVoice::Silent
            };
        }
        self.mood = if self.pending_answer.is_some() {
            Mood::Thinking
        } else {
            Mood::Idle
        };
        let next = self
            .queued_review
            .take()
            .filter(|q| q.after == id)
            .and_then(|q| q.next(result.is_ok()));
        if let Some((text, ended)) = next {
            self.say_answer(ctx, text, ended);
        } else if let Err(error) = result {
            self.notice = error.to_string();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::Event;
    use std::{
        sync::{Arc, atomic::AtomicBool},
        time::Duration,
    };

    fn pending() -> App {
        let mut app = App::new();
        let mut p = PendingAnswer::new();
        p.preliminary = Some((Duration::ZERO, "推测是潜行者。".into()));
        p.draft_voice = DraftVoice::Playing(8);
        p.voice_end = Some(Instant::now());
        app.pending_answer = Some(p);
        app.speech_id = 8;
        app.speaking_cancel = Some(Arc::new(AtomicBool::new(false)));
        app.mood = Mood::Speaking;
        app
    }

    fn finish(app: &mut App, text: &str) {
        let turn = Turn {
            question: "我是什么职业？".into(),
            answer: String::new(),
        };
        app.tx
            .send(Event::Answer(
                app.request_id,
                turn,
                Ok(text.into()),
                Vec::new(),
            ))
            .unwrap();
        app.poll(&egui::Context::default());
    }

    #[test]
    fn remote_first_waits_for_tts_and_identical_results_stay_silent() {
        let mut app = pending();
        assert!(app.busy());
        finish(&mut app, "你是盗贼。");
        assert_eq!(app.speech_id, 8);
        assert!(app.queued_review.is_some() && app.mood == Mood::Speaking);
        app.tx.send(Event::Spoken(8, Ok(()))).unwrap();
        app.poll(&egui::Context::default());
        assert!(
            app.queued_review.is_none() && app.speaking_worker.is_none() && app.mood == Mood::Idle
        );
        assert_eq!(app.history[0].answer, "你是盗贼。");
    }

    #[test]
    fn final_only_after_success_and_full_answer_on_voice_failure() {
        for played in [true, false] {
            let mut app = pending();
            finish(&mut app, "你是盗贼。建议先单拉一只怪。");
            let (text, ended) = app.queued_review.take().unwrap().next(played).unwrap();
            assert!(text.contains("单拉"));
            assert_eq!(text.contains("盗贼"), !played);
            assert_eq!(ended.is_some(), !played);
        }
    }

    #[test]
    fn playback_does_not_end_the_request_or_restart_after_manual_stop() {
        let mut app = pending();
        let ctx = egui::Context::default();
        app.tx
            .send(Event::FirstAudio(7, Duration::from_secs(10)))
            .unwrap();
        app.tx
            .send(Event::FirstAudio(8, Duration::from_secs(2)))
            .unwrap();
        app.tx.send(Event::Spoken(8, Ok(()))).unwrap();
        app.poll(&ctx);
        assert_eq!(app.first_audio, Some(Duration::from_secs(2)));
        assert!(app.mood == Mood::Thinking && app.busy());
        assert!(app.pending_answer.as_ref().unwrap().draft_voice == DraftVoice::Heard);
        finish(&mut app, "潜行者。");
        assert!(app.mood == Mood::Idle && app.speaking_worker.is_none());

        for during in [true, false] {
            let mut app = pending();
            if during {
                app.stop_speech();
            }
            finish(&mut app, "建议先潜行。");
            if !during {
                app.stop_speech();
            }
            app.tx.send(Event::Spoken(8, Ok(()))).unwrap();
            app.poll(&ctx);
            assert!(app.queued_review.is_none() && app.speaking_worker.is_none() && !app.busy());
        }
    }
}
