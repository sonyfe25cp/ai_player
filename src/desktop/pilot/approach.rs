//! Bind flight proposals to locally read nameplates. A search-only order
//! ends on fresh visual evidence; it never needs a click or a model's "done".
use super::*;
use crate::desktop::{
    capture::QuestionFrame, egui, flight_master::FlightMaster, master_scan::location,
};
use azeroth_companion::orders::goal::Stage;
use serde_json::{Value, json};

impl Pilot {
    pub fn checking_master(&self) -> bool {
        matches!(self.plan.current(), Stage::Flight { .. })
            && self.plan.confirmed().is_none()
            && (self.plan.seeking_flight_master() || self.plan.allowed_actions().contains(&"npc"))
    }

    /// Return true only to release a movement key. Confirmation happens on
    /// a later stationary frame, including when the camera coasts after release.
    pub fn survey_flight(
        &mut self,
        frame: &QuestionFrame,
        language: &'static str,
        moving: bool,
        settled: bool,
        ctx: &egui::Context,
    ) -> bool {
        if !self.checking_master() || frame.video.time <= self.sample_after {
            return false;
        }
        self.survey
            .update(frame, self.plan.flight_master_role(), language, ctx);
        if !self.plan.seeking_flight_master() {
            return false;
        }
        if moving && self.survey.candidate() {
            return true;
        }
        if !moving && settled && self.survey.current().is_some() {
            self.plan.confirm_flight_master(frame.video.seq);
        }
        false
    }

    pub fn master(&self) -> Option<FlightMaster> {
        self.checking_master()
            .then(|| self.survey.current())
            .flatten()
    }

    pub(super) fn verified_summary(&self, evidence: &str) -> String {
        if self.plan.seeking_flight_master()
            && let Some(found) = self.survey.current()
        {
            return format!("{}。已停下，未互动。", location(&found));
        }
        evidence.to_owned()
    }

    pub(super) fn master_hint(&self) -> Value {
        if let Some(hit) = self.master() {
            json!({"称号":hit.role,"称号中心":hit.title,"人物躯干":hit.point,
                "指引":"本机已在连续画面核对称号。位置是千分坐标，不能据此判断距离。若需要且可安全互动，请先核实人物轮廓并对躯干用 npc。"})
        } else if self.survey.unavailable() {
            json!("姓名板 OCR 不可用。无法核对职业时停下提示玩家检查语言包。")
        } else {
            json!(
                "尚未核实唯一的绿色飞行管理员称号。不要将公会、角色名字、狮鹫坐骑或小地图图标当作管理员。先看当前视野，再向同一方向小幅搜索，避免左右反复。"
            )
        }
    }

    /// Keep the selected action and direction. Limit large camera rotations
    /// close to a sighted NPC; never turn a distant or unrelated click into
    /// a right-click on the locally detected character.
    pub fn refine_approach(&self, decision: &mut Decision) {
        if self.checking_master() {
            refine(
                &mut decision.action,
                self.master(),
                self.plan.seeking_flight_master(),
            );
        }
    }
}

fn refine(action: &mut Action, hit: Option<FlightMaster>, seeking: bool) {
    match action {
        Action::Interact => {
            *action = Action::Stop {
                reason: "无法核对当前选中的 NPC 是否为飞行管理员，未发送互动键。".into(),
            };
        }
        Action::Npc { x, y } if !seeking => {
            if let Some(target) = hit
                && target.point.0.abs_diff(*x) <= 36
                && *y >= target.title.1.saturating_sub(24)
                && *y <= target.point.1.saturating_add(65)
            {
                (*x, *y) = target.point;
            } else {
                *action=Action::Stop{reason:"提议位置与飞行管理员的称号无法对应，未点击。请打开友方姓名板并让人物保持可见。".into()};
            }
        }
        Action::Move { key, ms } if matches!(key.as_str(), "A" | "D") => {
            // Angular position, not the size of the text, determines how
            // much room is left for a correction near the centre of view.
            let cap = hit.map_or(550, |t| 100 + u64::from(t.point.0.abs_diff(500)) / 2);
            *ms = (*ms).min(cap);
        }
        Action::Move { ms, .. } if seeking => *ms = (*ms).min(450),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::flight_master::test_plate;

    fn photo(pixels: &RgbaImage, seq: u64) -> QuestionFrame {
        QuestionFrame {
            capture_id: azeroth_companion::session_state::FrameLedger::default().capture_id(),
            video: Arc::new(VideoFrame {
                time: Instant::now(),
                seq,
                preview: pixels.clone(),
            }),
            original: Arc::new(pixels.clone()),
        }
    }

    #[test]
    fn local_search_brakes_first_then_confirms_on_a_new_stationary_frame_without_a_model() {
        let (pixels, hit) = test_plate();
        let ctx = egui::Context::default();
        let mut ai = Pilot::new("去找狮鹫管理员".into(), String::new());
        let start = photo(&pixels, 1);
        ai.survey.submit_reading(&start, hit);
        assert!(ai.survey_flight(&start, "zh-Hans", true, false, &ctx));
        assert!(ai.terminal().is_none());
        assert!(!ai.survey_flight(&start, "zh-Hans", false, true, &ctx));
        assert!(ai.terminal().is_none());
        let next = photo(&pixels, 2);
        assert!(!ai.survey_flight(&next, "zh-Hans", false, true, &ctx));
        let done = ai.terminal().unwrap();
        ai.validate(&done.action).unwrap();
        let Action::Done { reason } = done.action else {
            panic!("expected verified completion")
        };
        assert!(
            reason.contains("狮鹫管理员") && reason.contains("未互动") && reason.contains("39%")
        );
        assert_eq!(ai.outcome(), Status::Verified);
        assert_eq!(ai.requests, 0);
    }

    #[test]
    fn disappearing_or_wrong_title_cannot_finish_the_search() {
        let (pixels, hit) = test_plate();
        let ctx = egui::Context::default();
        for (goal, missing) in [("找狮鹫管理员", true), ("找双足飞龙管理员", false)] {
            let mut ai = Pilot::new(goal.into(), String::new());
            let start = photo(&pixels, 1);
            ai.survey.submit_reading(&start, hit);
            let next = if missing {
                photo(&RgbaImage::new(1200, 800), 2)
            } else {
                photo(&pixels, 2)
            };
            ai.survey_flight(&next, "zh-Hans", false, true, &ctx);
            assert!(ai.master().is_none() && ai.terminal().is_none());
        }
    }

    #[test]
    fn boarding_binds_npc_to_current_body_evidence_without_authorizing_the_interact_key() {
        let (pixels, hit) = test_plate();
        let ctx = egui::Context::default();
        let mut ai = Pilot::new("坐飞机去湖畔镇".into(), String::new());
        let state = |ai: &Pilot| {
            serde_json::from_str::<Value>(&ai.state(&super::super::tests::model())).unwrap()
        };
        let allows = |v: &Value, name: &str| {
            v["allowed_actions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|x| x == name)
        };
        assert!(!allows(&state(&ai), "npc"));
        let start = photo(&pixels, 1);
        ai.survey.submit_reading(&start, hit);
        let next = photo(&pixels, 2);
        ai.survey_flight(&next, "zh-Hans", false, true, &ctx);
        let pinned = state(&ai);
        assert!(allows(&pinned, "npc") && !allows(&pinned, "interact"));
        assert_eq!(pinned["飞行管理员定位"]["人物躯干"], json!(hit.point));
        assert!(ai.terminal().is_none());
        ai.survey_flight(
            &photo(&RgbaImage::new(1200, 800), 3),
            "zh-Hans",
            false,
            true,
            &ctx,
        );
        assert!(!allows(&state(&ai), "npc"));
    }

    fn sighting() -> FlightMaster {
        FlightMaster::synthetic("狮鹫管理员", (425, 261), (425, 337))
    }
    #[test]
    fn near_nameplate_is_aimed_at_torso_but_guild_and_missing_labels_are_rejected() {
        for (x, y) in [(425, 261), (416, 340), (421, 292)] {
            let mut action = Action::Npc { x, y };
            refine(&mut action, Some(sighting()), false);
            assert_eq!(action, Action::Npc { x: 425, y: 337 });
        }
        for (x, y, found) in [
            (170, 330, Some(sighting())),
            (425, 570, Some(sighting())),
            (425, 337, None),
        ] {
            let mut action = Action::Npc { x, y };
            refine(&mut action, found, false);
            assert!(matches!(action, Action::Stop { .. }));
        }
    }

    #[test]
    fn close_alignment_only_shortens_a_turn_and_never_changes_the_chosen_key() {
        for (ms, expected) in [(100, 100), (800, 137)] {
            let mut action = Action::Move {
                key: "A".into(),
                ms,
            };
            refine(&mut action, Some(sighting()), false);
            assert_eq!(
                action,
                Action::Move {
                    key: "A".into(),
                    ms: expected
                }
            );
        }
    }
}
