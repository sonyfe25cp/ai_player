//! A direct NPC interaction owns one local search and at most one click.
//! Retries retain only the player's words and button, never screen coordinates.
use super::{npc_hover::NpcHover, *};
use crate::desktop::master_scan::{Subject, Survey};

pub(super) const NEED_TARGET: &str =
    "未点击。请说出友方 NPC 的名字或称号，例如「右键点击狮鹫管理员」。";
const SEARCH: Duration = Duration::from_secs(2);
const RETRY: Duration = Duration::from_secs(15);

pub(super) struct Retry {
    pub text: String,
    pub order: Order,
    missed: Instant,
}

impl Retry {
    pub fn fresh(&self) -> bool {
        self.missed.elapsed() < RETRY
    }
}

pub(super) struct LocalClick {
    order: Order,
    text: String,
    name: Option<String>,
    survey: Survey,
    hover: Option<NpcHover>,
}

pub(super) enum Outcome {
    Sent(String),
    Missed(String, Retry),
}

impl LocalClick {
    pub fn refresh_view(&mut self) {
        self.survey.reset();
        self.hover = None;
    }

    pub fn from_order(order: Order, text: &str) -> Result<Option<Self>, &'static str> {
        let (name, subject) = match order {
            Order::ClickMaster(_) => {
                let name = orders::master_click_name(text);
                let subject = name.clone().map(Subject::NamedMaster).unwrap_or_default();
                (name, subject)
            }
            Order::ClickTarget { .. } => {
                let name = orders::click_target(text).ok_or(NEED_TARGET)?;
                (Some(name.clone()), Subject::Friendly(name))
            }
            _ => return Ok(None),
        };
        Ok(Some(Self {
            order,
            text: text.into(),
            name,
            survey: Survey::new(subject),
            hover: None,
        }))
    }

    fn retry(&self) -> Retry {
        Retry {
            text: self.text.clone(),
            order: self.order,
            missed: Instant::now(),
        }
    }

    fn label(&self) -> &str {
        match self.order {
            Order::ClickMaster(role) => role,
            _ => self.name.as_deref().unwrap_or("友方 NPC"),
        }
    }

    fn right(&self) -> bool {
        matches!(
            self.order,
            Order::ClickMaster(_) | Order::ClickTarget { right: true }
        )
    }

    fn locate(
        &mut self,
        frame: &QuestionFrame,
        language: &'static str,
        context: &egui::Context,
    ) -> Option<Click> {
        let required = match self.order {
            Order::ClickMaster(role) if role != "飞行管理员" => Some(role),
            _ => None,
        };
        self.survey.update(frame, required, language, context);
        let hit = self.survey.current()?;
        self.hover = Some(NpcHover::new(hit.role, self.name.clone(), language));
        let (x, y) = hit.point;
        let action = if self.right() {
            Proposal::Npc { x, y }
        } else {
            Proposal::Point { x, y }
        };
        Some(Click::new(
            Decision {
                action,
                progress: String::new(),
            },
            Aim::Scene {
                original: frame.video.clone(),
                size: frame.original.dimensions(),
                point: hit.point,
                master: Some(hit),
            },
        ))
    }
}

impl Running {
    pub(super) fn advance_npc(
        &mut self,
        frame: &QuestionFrame,
        language: &'static str,
        context: &egui::Context,
        window: &GameWindow,
        profile: &Profile,
        status: &mut String,
    ) -> Result<Option<Outcome>> {
        let npc = self.npc.as_mut().expect("direct NPC request");
        if self.click.is_none() {
            // Count from return to the bound window, not from text entry.
            if self.after.is_some_and(|start| start.elapsed() >= SEARCH) {
                return Ok(Some(Outcome::Missed(
                    format!(
                        "没能核实唯一的「{}」，未点击。请让绿色姓名和称号完整显示，再说「你点呀」。",
                        npc.label()
                    ),
                    npc.retry(),
                )));
            }
            self.click = npc.locate(frame, language, context);
            if npc.survey.unavailable() {
                return Ok(Some(Outcome::Missed(
                    "无法读取 NPC 姓名板，未点击。请检查 Windows OCR 语言包。".into(),
                    npc.retry(),
                )));
            }
            *status = format!("正在核对「{}」的绿色姓名板", npc.label());
        }
        let Some(click) = &mut self.click else {
            return Ok(None);
        };
        let Some((arrived, action)) = click.prepare(window, profile, frame, None)? else {
            return Ok(None);
        };
        *status = format!("正在核对鼠标指向的「{}」", npc.label());
        let hover = npc.hover.as_mut().expect("confirmed NPC label");
        match hover.ready(frame, arrived) {
            Ok(false) => return Ok(None),
            Err(error) => return Ok(Some(Outcome::Missed(error.to_string(), npc.retry()))),
            Ok(true) => {}
        }
        window.send(action)?;
        let button = if npc.right() { "右键" } else { "左键" };
        Ok(Some(Outcome::Sent(format!(
            "已向「{}」发送一次{button}点击。",
            npc.label()
        ))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::flight_master::test_plate;

    const SPOKEN: &str = "右键点击杜假尔朗德瑞克施救管理员。";

    fn request(text: &str, vision: bool) -> Running {
        let Some(GameRequest::Command(order)) = orders::classify_desktop(text) else {
            panic!("not an order: {text}");
        };
        Running::new(order, text, "", vision, true, &Keys::default()).unwrap()
    }

    #[test]
    fn new_frames_and_exact_titles_gate_the_requested_mouse_button() {
        let ctx = egui::Context::default();
        let (pixels, hit) = test_plate();
        let photo = |seq| QuestionFrame {
            capture_id: azeroth_companion::session_state::FrameLedger::default().capture_id(),
            original: Arc::new(pixels.clone()),
            video: Arc::new(VideoFrame {
                seq,
                time: Instant::now(),
                preview: pixels.clone(),
            }),
        };
        for vision in [true, false] {
            for (text, right) in [(SPOKEN, true), ("左键点击狮鹫管理员", false)] {
                let mut run = request(text, vision);
                assert!(run.ai.is_none());
                let npc = run.npc.as_mut().unwrap();
                let first = photo(1);
                npc.survey.submit_reading(&first, hit);
                assert!(npc.locate(&first, "zh-Hans", &ctx).is_none());
                assert!(npc.hover.is_none());
                let click = npc.locate(&photo(2), "zh-Hans", &ctx).unwrap();
                assert!(npc.hover.is_some());
                assert!(
                    matches!(click.aim, Aim::Scene { master: Some(m), point, .. } if m == hit && point == hit.point)
                );
                let button = click.button_at((470, 274), pixels.dimensions());
                assert!(matches!(
                    (right, button),
                    (true, Action::RightClick { x: 470, y: 274, .. })
                        | (false, Action::Click { x: 470, y: 274, .. })
                ));
                assert!(click.path.is_none() && click.arrived.is_none());
            }
        }
        let mut wrong = request("右击蝙蝠管理员", false).npc.unwrap();
        wrong.survey.submit_reading(&photo(1), hit);
        assert!(wrong.locate(&photo(2), "zh-Hans", &ctx).is_none());
    }

    #[test]
    fn a_retry_keeps_the_players_name_but_no_previous_screen_state() {
        let run = request(SPOKEN, false);
        let mut retry = run.npc.unwrap().retry();
        assert!(retry.fresh());
        let next = request(&retry.text, false);
        assert_eq!(next.order, Order::ClickMaster("狮鹫管理员"));
        let npc = next.npc.unwrap();
        assert_eq!(npc.name.as_deref(), Some("杜假尔朗德瑞克"));
        assert!(npc.survey.current().is_none() && npc.hover.is_none() && next.click.is_none());
        retry.missed -= RETRY;
        assert!(!retry.fresh());
        for text in ["你点呀。", "点击这个 NPC"] {
            let order = orders::parse(text).unwrap();
            assert_eq!(
                Running::new(order, text, "", true, true, &Keys::default()).err(),
                Some(NEED_TARGET)
            );
        }
    }

    #[test]
    fn a_reminder_without_a_missed_click_does_not_replay_or_replace_an_order() {
        let ctx = egui::Context::default();
        let mut app = App::new();
        app.speech = false;
        app.control.arm_inert_order();
        app.ask(&ctx, "你点呀。".into(), None);
        assert_eq!(app.captions.last().unwrap().1, NEED_TARGET);
        let armed = app.control.armed.as_mut().unwrap();
        assert_eq!(armed.running.as_ref().unwrap().order, Order::Jump);
        armed.running = Some(request(SPOKEN, false));
        let issued = armed.running.as_ref().unwrap().issued;
        app.control.status = "正在核对".into();
        app.ask(&ctx, "你点呀。".into(), None);
        assert_eq!(app.captions.last().unwrap().1, "正在核对");
        let armed = app.control.armed.as_mut().unwrap();
        assert_eq!(armed.running.as_ref().unwrap().issued, issued);
        armed.retry = Some(armed.running.take().unwrap().npc.unwrap().retry());
        app.control.forget_click();
        assert!(app.control.armed.as_ref().unwrap().retry.is_none());
        assert!(app.history.is_empty() && app.request_id == 0);
    }
}
