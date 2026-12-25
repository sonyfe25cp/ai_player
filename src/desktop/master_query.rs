//! Read-only questions about the visible flight master. These have no
//! destination, action proposal, interaction or game-input binding.
use super::{
    App, PendingAnswer, egui,
    master_scan::{Survey, location},
};
use azeroth_companion::{model::GAME, orders::goal::master_title};
use std::time::{Duration, Instant};

const SEARCH_LIMIT: Duration = Duration::from_millis(1400);

pub(super) struct Query {
    role: &'static str,
    window: usize,
    live: bool,
    survey: Survey,
}

fn queried_role(text: &str) -> Option<&'static str> {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let mut text = compact.trim_end_matches(['。', '.', '？', '?', '！', '!']);
    for prefix in ["溪灯", "请问", "现在", "画面里", "画面上", "附近的"] {
        if let Some(rest) = text.strip_prefix(prefix) {
            text = rest.trim_start_matches(['，', ',']);
        }
    }
    if let Some(role) = master_title(text) {
        return Some(role);
    }
    let text = text.trim_end_matches(['啊', '呀', '呢']);
    [
        "在哪",
        "在哪儿",
        "在哪里",
        "在哪边",
        "在哪个方向",
        "在哪个位置",
        "在画面哪里",
        "在画面哪边",
        "的位置",
        "是哪一个",
        "是哪个",
    ]
    .into_iter()
    .find_map(|suffix| master_title(text.strip_suffix(suffix)?.trim_end_matches(['，', ','])))
}

impl App {
    pub(super) fn master_query(&self, question: &str) -> Option<Query> {
        let live = self.watch.live.is_some();
        if self.options.game != GAME
            || (!live && !self.auto_attach)
            || self.pending_answer.is_some()
        {
            return None;
        }
        Some(Query {
            role: queried_role(question)?,
            window: self.session.as_ref()?.window_id(),
            live,
            survey: Survey::default(),
        })
    }

    pub(super) fn start_master_query(
        &mut self,
        context: &egui::Context,
        query: Query,
        voice_end: Option<Instant>,
    ) {
        self.begin_request();
        self.request_id += 1;
        self.notice = format!("正在本机核对「{}」姓名板…", query.role);
        let mut pending = PendingAnswer::new();
        pending.master_query = Some(query);
        pending.voice_end = voice_end;
        self.pending_answer = Some(pending);
        context.request_repaint();
    }

    pub(super) fn poll_master_query(&mut self, context: &egui::Context) {
        let Some(pending) = self.pending_answer.as_mut() else {
            return;
        };
        let Some(query) = &mut pending.master_query else {
            return;
        };
        let Some(session) = self.session.as_ref().filter(|session| {
            self.options.game == GAME
                && self.pending_caption.is_some()
                && self.watch.live.is_some() == query.live
                && (query.live || self.auto_attach)
                && session.window_id() == query.window
                && session.visible_since(pending.started)
        }) else {
            self.pending_answer = None;
            self.end_request();
            self.finish_question(false);
            if self.notice.starts_with("正在本机核对「") {
                self.notice = "画面或附图设置已变化，已取消本次定位。".into();
            }
            return;
        };

        // Survey admits a match only after a newer capture independently
        // confirms the same label and pixels. Never infer "behind" from a miss.
        let role = query.role;
        let answer = if pending.started.elapsed() >= SEARCH_LIMIT {
            format!(
                "当前画面没能确认唯一的「{role}」。请打开友方姓名板，让绿色称号完整显示后再问。"
            )
        } else {
            if let Some(frame) = session
                .question_frame()
                .filter(|f| f.video.time.elapsed() < Duration::from_secs(1))
            {
                let required = (role != "飞行管理员").then_some(role);
                query
                    .survey
                    .update(&frame, required, self.options.language, context);
            }
            if let Some(master) = query.survey.current() {
                format!("{}。", location(&master))
            } else if query.survey.unavailable() {
                format!("本机暂时无法读取「{role}」的称号，请检查 Windows 的 OCR 语言包。")
            } else {
                context.request_repaint_after(Duration::from_millis(40));
                return;
            }
        };
        let voice_end = pending.voice_end;
        self.pending_answer = None;
        self.end_request();
        self.finish_question(true);
        self.notice = "本机姓名板核对完成".into();
        self.caption("溪灯  /  本机定位", answer.clone());
        // Reading an answer aloud stops voice capture. Leave it open for
        // an emergency stop when listening continuously during game control.
        if !(self.control.enabled() && self.input.continuous()) {
            self.say_answer(context, answer, voice_end);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::Session;

    #[test]
    fn only_exact_nouns_and_location_questions_are_intercepted() {
        for question in [
            "施交管理员。",
            "狮鹫管理员在哪？",
            "请问，施救管理员在哪里啊？",
            "溪灯，画面里狮鹫管理员在哪边",
        ] {
            assert_eq!(queried_role(question), Some("狮鹫管理员"));
            assert!(
                azeroth_companion::orders::classify(question).is_none(),
                "{question}"
            );
        }
        assert_eq!(queried_role("飞行师在哪儿"), Some("飞行管理员"));
        for text in [
            "向后转",
            "在你后面",
            "别去找狮鹫管理员",
            "找狮鹫管理员",
            "狮鹫管理员的名字",
            "这是什么管理员？",
            "狮鹫管理员在哪接任务",
            "停下，飞行师在哪？",
            "我刚才说的是狮鹫管理员",
        ] {
            assert!(queried_role(text).is_none(), "{text}");
        }
    }

    #[test]
    fn local_lookup_needs_consent_and_cannot_outlive_its_question() {
        let mut app = App::new();
        app.speech = false;
        let ctx = egui::Context::default();
        let q = "施交管理员。";
        assert!(app.master_query(q).is_none());
        app.session = Some(Session::synthetic_video(Duration::ZERO));
        app.auto_attach = false;
        assert!(app.master_query(q).is_none());
        app.auto_attach = true;
        app.ask(&ctx, q.into(), None);
        assert!(app.busy() && app.pending_answer.as_ref().unwrap().master_query.is_some());
        assert!(app.master_query(q).is_none());
        app.auto_attach = false;
        app.poll_master_query(&ctx);
        assert!(!app.busy() && app.pending_caption.is_none() && app.captions.len() == 1);
        app.auto_attach = true;
        let ended = Instant::now();
        app.caption("你 · 语音", q.into());
        app.send_question(&ctx, q.into(), None, None, true, Some(ended), None);
        assert_eq!(app.pending_answer.as_ref().unwrap().voice_end, Some(ended));
        app.cancel_agent_answer();
        app.poll_master_query(&ctx);
        assert!(!app.busy() && app.pending_caption.is_none() && app.captions.len() == 2);
        assert!(app.history.is_empty());
    }

    #[test]
    fn no_fresh_label_means_no_direction_claim_or_game_command() {
        let mut app = App::new();
        app.speech = false;
        let ctx = egui::Context::default();
        app.session = Some(Session::synthetic_video(Duration::from_secs(2)));
        app.ask(&ctx, "狮鹫管理员在哪？".into(), None);
        app.pending_answer.as_mut().unwrap().started -= SEARCH_LIMIT;
        app.poll_master_query(&ctx);
        let (label, answer) = app.captions.last().unwrap();
        assert!(label.contains("本机定位") && answer.contains("没能确认"));
        assert!(!answer.contains("身后") && !answer.contains("前方"));
        assert!(app.history.is_empty() && app.network.is_empty());
        assert!(!app.busy() && app.pending_caption.is_none() && !app.control.enabled());
    }
}
