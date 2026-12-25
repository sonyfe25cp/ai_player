//! Local-only evidence for the standard left-hand NPC panel. A word's rectangle
//! is in the enlarged OCR crop; clicks are in the original window frame.
use super::{OcrEngine, Result, RgbaImage, imageops, ocr_pixels};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DialogAction {
    Quest(u32, u32),
    Accept(u32, u32),
    Continue(u32, u32),
    Complete(u32, u32),
    ChooseReward,
}

pub struct QuestDialog {
    rows: Vec<Label>,
    button: Label,
    choose_reward: bool,
    pub flight_service: Option<(u32, u32)>,
}

struct Label {
    text: String,
    x: u32,
    y: u32,
    height: u32,
    red: bool,
    paper: bool,
}

fn compact(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| {
            if c == '：' {
                ':'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect()
}

fn bare_title(text: &str) -> &str {
    let text = text.trim_start_matches(['?', '？', '!', '！']);
    let text = text
        .strip_prefix('[')
        .and_then(|s| s.split_once(']'))
        .filter(|(level, _)| !level.is_empty() && level.chars().all(|c| c.is_ascii_digit()))
        .map_or(text, |(_, name)| name);
    ["（完成）", "(完成)", "(complete)"]
        .into_iter()
        .find_map(|suffix| text.strip_suffix(suffix))
        .unwrap_or(text)
}

fn quest_section(text: &str) -> bool {
    matches!(
        text.trim_end_matches(':'),
        "可接受的任务"
            | "可接任务"
            | "可用任务"
            | "进行中的任务"
            | "当前任务"
            | "可交任务"
            | "availablequests"
            | "currentquests"
            | "activequests"
    )
}

fn detail_section(text: &str) -> bool {
    matches!(
        text.trim_end_matches(':'),
        "任务目标" | "questobjectives" | "任务奖励" | "questrewards" | "奖励" | "rewards"
    )
}

fn list_row(rows: &[Label], index: usize) -> bool {
    let text = &rows[index].text;
    if quest_section(text) || detail_section(text) {
        return false;
    }
    // NPC gossip can include services or conversation choices. A plain
    // sentence above Goodbye isn't evidence of a quest entry.
    if bare_title(text) != text {
        return true;
    }
    // Only adjacent rows in the same section. Do not carry quest context
    // across large gaps to the NPC's unrelated conversation options.
    for pair in rows[..=index].windows(2).rev() {
        if pair[1].y - pair[0].y > pair[0].height * 3 {
            break;
        }
        if quest_section(&pair[0].text) {
            return true;
        }
        if pair[0].text.ends_with(':') || detail_section(&pair[0].text) {
            break;
        }
    }
    false
}

// Only a known request to open the flight service is actionable. A mention
// of flying, a destination, a quest title or a training offer is insufficient.
fn flight_row(rows: &[Label]) -> Option<(u32, u32)> {
    let mut options = rows.iter().enumerate().filter(|(_, row)| {
        matches!(
            row.text.trim_end_matches(['。', '.', '！', '!']),
            "我要搭乘航班"
                | "我想搭乘航班"
                | "我想要飞行"
                | "我要飞行"
                | "我想飞行"
                | "我需要飞行服务"
                | "ineedaride"
        )
    });
    let (index, service) = options.next()?;
    if options.next().is_some()
        || list_row(rows, index)
        || rows.iter().enumerate().any(|(i, row)| {
            detail_section(&row.text)
                || (i != index
                    && row.y.abs_diff(service.y) < row.height.max(service.height).div_ceil(2))
        })
    {
        return None;
    }
    Some((service.x, service.y))
}

impl QuestDialog {
    /// A list of quests has no selected title. Reuse the click validator's
    /// heading and ambiguity checks without exposing control coordinates.
    pub(in crate::desktop) fn summary(&self) -> (Option<&str>, bool) {
        let title = self.rows.first().and_then(|row| {
            let title = bare_title(&row.text);
            match self.action(title)? {
                DialogAction::Quest(..) => None,
                _ => Some(title),
            }
        });
        (title, self.choose_reward)
    }

    pub fn action(&self, title: &str) -> Option<DialogAction> {
        let title = compact(title);
        if !title.chars().any(char::is_alphanumeric)
            || quest_section(&title)
            || detail_section(&title)
        {
            return None;
        }
        let mut titles = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, item)| bare_title(&item.text) == title);
        let (index, quest) = titles.next()?;
        let listing = matches!(self.button.text.as_str(), "再见" | "goodbye");
        if titles.next().is_some()
            || (listing && !list_row(&self.rows, index))
            || (!listing && index != 0)
            || self
                .rows
                .iter()
                .enumerate()
                .any(|(i, row)| i != index && row.y.abs_diff(quest.y) < quest.height / 2)
        {
            return None;
        }
        if self.choose_reward {
            return Some(DialogAction::ChooseReward);
        }
        if !self.button.red {
            return None;
        }
        let (x, y) = (self.button.x, self.button.y);
        match self.button.text.as_str() {
            "再见" | "goodbye" => Some(DialogAction::Quest(quest.x, quest.y)),
            "接受" | "accept" | "接受任务" | "acceptquest" => {
                Some(DialogAction::Accept(x, y))
            }
            "继续" | "continue" => Some(DialogAction::Continue(x, y)),
            "完成任务" | "completequest" => Some(DialogAction::Complete(x, y)),
            _ => None,
        }
    }

    fn from_labels(labels: Vec<Label>) -> Option<Self> {
        let mut rows = Vec::new();
        let mut primary = Vec::new();
        let mut secondary = Vec::new();
        for label in labels {
            match label.text.as_str() {
                "继续" | "continue" | "完成任务" | "completequest" | "再见" | "goodbye"
                | "接受" | "accept" | "接受任务" | "acceptquest" => primary.push(label),
                "取消" | "cancel" | "拒绝" | "decline" => secondary.push(label),
                _ if label.paper && !label.text.is_empty() => rows.push(label),
                _ => {}
            }
        }
        if primary.len() != 1 || secondary.len() > 1 {
            return None;
        }
        let button = primary.pop()?;
        rows.retain(|r| {
            r.y + button.height < button.y && r.x.abs_diff(button.x) <= button.height * 30
        });
        rows.sort_by_key(|r| r.y);
        let heading = rows.first()?;
        if heading.y + button.height * 3 >= button.y {
            return None;
        }
        let other = secondary.first();
        if other.is_some_and(|b| {
            !b.red || b.y.abs_diff(button.y) > button.height || b.x <= button.x + button.height
        }) {
            return None;
        }
        let objectives = rows.iter().skip(1).any(|r| detail_section(&r.text));
        let cancel = other.is_some_and(|b| matches!(b.text.as_str(), "取消" | "cancel"));
        let decline = other.is_some_and(|b| matches!(b.text.as_str(), "拒绝" | "decline"));
        let flight_service = if button.red && matches!(button.text.as_str(), "再见" | "goodbye") {
            flight_row(&rows)
        } else {
            None
        };
        let panel = match button.text.as_str() {
            "再见" | "goodbye" => {
                other.is_none()
                    && (flight_service.is_some() || (0..rows.len()).any(|i| list_row(&rows, i)))
            }
            "接受" | "accept" => (decline && rows.len() > 1) || (other.is_none() && objectives),
            "接受任务" | "acceptquest" => decline || other.is_none(),
            "继续" | "continue" => cancel || (other.is_none() && objectives),
            "完成任务" | "completequest" => cancel || other.is_none(),
            _ => false,
        };
        if !panel {
            return None;
        }
        let text: String = rows.iter().skip(1).map(|row| row.text.as_str()).collect();
        let choose_reward = !matches!(button.text.as_str(), "再见" | "goodbye")
            && [
                "选择",
                "任选",
                "挑选",
                "选一",
                "choose",
                "select",
                "oneofthefollowing",
            ]
            .iter()
            .any(|cue| text.contains(cue));
        if !button.red && other.is_none() && !choose_reward {
            return None;
        }
        Some(Self {
            rows,
            button,
            choose_reward,
            flight_service,
        })
    }

    pub(super) fn read(engine: &OcrEngine, frame: &RgbaImage) -> Result<Option<Self>> {
        let (w, h) = frame.dimensions();
        let width = (w * 2 / 5).min(h / 2);
        let height = h * 7 / 8;
        let crop = imageops::crop_imm(frame, 0, 0, width, height);
        // Use an integral 2x scale through 1080p to preserve small glyphs.
        let out_h = (height * 2).min(OcrEngine::MaxImageDimension()?).min(2048);
        let out_w = width * out_h / height;
        let pixels = imageops::resize(&*crop, out_w, out_h, imageops::FilterType::Triangle);
        let mut labels = Vec::new();
        for line in ocr_pixels(engine, pixels)?.Lines()? {
            // Windows can group adjacent controls into a single line. Split
            // large gaps, but keep the words of "Complete Quest" together.
            let mut words = line.Words()?.into_iter().peekable();
            while let Some(word) = words.next() {
                let mut text = word.Text()?.to_string_lossy();
                let rect = word.BoundingRect()?;
                let (left, mut top) = (rect.X, rect.Y);
                let (mut right, mut bottom) = (left + rect.Width, top + rect.Height);
                while let Some(next) = words.peek() {
                    let rect = next.BoundingRect()?;
                    if rect.X - right > rect.Height {
                        break;
                    }
                    text.push_str(&next.Text()?.to_string_lossy());
                    right = right.max(rect.X + rect.Width);
                    top = top.min(rect.Y);
                    bottom = bottom.max(rect.Y + rect.Height);
                    words.next();
                }
                let x = |v: f32| ((v * width as f32 / out_w as f32) as u32).min(width);
                let y = |v: f32| ((v * height as f32 / out_h as f32) as u32).min(height);
                let area = [x(left), y(top), x(right), y(bottom)];
                if let Some(label) = Label::new(frame, area, &text) {
                    labels.push(label);
                }
            }
        }
        Ok(Self::from_labels(labels))
    }
}

impl Label {
    fn new(frame: &RgbaImage, [left, top, right, bottom]: [u32; 4], text: &str) -> Option<Self> {
        if right <= left || bottom <= top {
            return None;
        }
        let area = (right - left) * (bottom - top);
        let (mut red, mut paper) = (0, 0);
        for y in top..bottom {
            for x in left..right {
                let [r, g, b, _] = frame.get_pixel(x, y).0;
                red += u32::from(r >= 65 && g < r / 2 && b < r / 2);
                paper += u32::from(r >= 140 && r >= g && g >= 95 && g.saturating_sub(b) >= 20);
            }
        }
        Some(Self {
            text: compact(text),
            x: (left + right) / 2,
            y: (top + bottom) / 2,
            height: bottom - top,
            red: red * 5 >= area,
            paper: paper * 3 >= area,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn label(text: &str, x: u32, y: u32, color: [u8; 4]) -> Label {
        let frame = RgbaImage::from_pixel(300, 300, Rgba(color));
        Label::new(&frame, [x - 30, y - 10, x + 30, y + 10], text).unwrap()
    }

    fn paper(text: &str, y: u32) -> Label {
        label(text, 80, y, [225, 190, 127, 255])
    }

    fn button(text: &str) -> Label {
        let secondary = matches!(text, "取消" | "拒绝" | "Decline" | "Cancel");
        label(
            text,
            if secondary { 210 } else { 70 },
            250,
            [131, 18, 12, 255],
        )
    }

    fn action(title: &str, labels: Vec<Label>) -> Option<DialogAction> {
        QuestDialog::from_labels(labels)?.action(title)
    }

    #[test]
    fn only_one_explicit_flight_request_on_a_goodbye_panel_is_actionable() {
        for (text, exit) in [
            ("我要搭乘航班。", "再见"),
            ("我 想 要 飞 行！", "再见"),
            ("I need a ride.", "Goodbye"),
        ] {
            let dialog = QuestDialog::from_labels(vec![
                paper("欢迎来到营地", 40),
                paper("让我看看你的商品", 80),
                paper(text, 120),
                button(exit),
            ])
            .unwrap();
            assert_eq!(dialog.flight_service, Some((80, 120)));
            assert_eq!(dialog.action(text), None);
        }
        for text in [
            "我想学习飞行",
            "我要搭乘航班去暴风城",
            "我想要飞行，你能给我介绍一下吗？",
            "让我看看你的商品",
            "把这里设为我的家",
            "飞行服务",
            "I need a ride to town",
            "!我要搭乘航班",
        ] {
            let dialog = QuestDialog::from_labels(vec![paper(text, 80), button("再见")]);
            assert!(dialog.and_then(|d| d.flight_service).is_none(), "{text}");
        }
    }

    #[test]
    fn ambiguous_flight_rows_and_non_gossip_panels_cannot_authorize_a_click() {
        let ride = || paper("我要搭乘航班", 80);
        for labels in [
            vec![ride(), paper("我想要飞行", 120), button("再见")],
            vec![ride(), paper("我要搭乘航班", 120), button("再见")],
            vec![ride(), paper("学习", 82), button("再见")],
            vec![paper("可接任务", 45), ride(), button("再见")],
            vec![ride(), paper("奖励", 120), button("再见")],
            vec![ride(), button("再见"), button("取消")],
            vec![ride(), button("接受任务")],
            vec![ride(), paper("请选择奖励", 120), button("完成任务")],
            vec![ride(), label("再见", 70, 250, [100, 100, 100, 255])],
            vec![
                label("我要搭乘航班", 80, 40, [50, 50, 50, 255]),
                button("再见"),
            ],
        ] {
            assert!(
                QuestDialog::from_labels(labels)
                    .and_then(|d| d.flight_service)
                    .is_none()
            );
        }
    }

    #[test]
    fn flight_service_rechecks_stable_ocr_before_clicking() -> Result<()> {
        use crate::desktop::{
            capture::{DialogSample, Snapshot},
            quest::DialogCheck,
        };
        use azeroth_companion::model;
        use std::{
            sync::Arc,
            time::{Duration, Instant},
        };

        let started = Instant::now() - Duration::from_millis(1200);
        let at = |ms| started + Duration::from_millis(ms);
        let size = (300, 300);
        let frame = |ms, text, y| {
            let observation = model::Observation {
                game: model::GAME.into(),
                minimap: String::new(),
                tracker: String::new(),
                target: String::new(),
            };
            Snapshot {
                capture_id: azeroth_companion::session_state::FrameLedger::default().capture_id(),
                seq: 1,
                time: at(ms),
                player: None,
                result: model::recognize(&observation),
                observation,
                server: false,
                frame_size: size,
                dialog: QuestDialog::from_labels(vec![paper(text, y), button("再见")]).map(
                    |panel| DialogSample {
                        panel,
                        video: Arc::new(azeroth_companion::realtime::VideoFrame {
                            time: at(ms),
                            seq: 1,
                            preview: RgbaImage::new(size.0, size.1),
                        }),
                    },
                ),
            }
        };
        let mut check = DialogCheck::flight_service(started);
        let first = frame(100, "我想要飞行", 80);
        assert_eq!(check.observe(Some(&first), size, at(100))?, None);
        assert_eq!(check.observe(Some(&first), size, at(500))?, None);
        let second = frame(600, "我想要飞行", 82);
        let dest = check.observe(Some(&second), size, at(600))?.unwrap();
        assert_eq!(dest, (80, 82));
        check.verify(&frame(800, "我想要飞行", 81), size, dest)?;
        assert!(
            check
                .verify(&frame(900, "我想学习飞行", 82), size, dest)
                .is_err()
        );
        assert!(
            check
                .verify(&frame(950, "我想要飞行", 92), size, dest)
                .is_err()
        );
        assert!(check.verify(&second, (800, 600), dest).is_err());
        assert!(check.observe(None, size, at(9000)).is_err());
        Ok(())
    }

    #[test]
    fn list_matches_only_the_requested_quest_and_skips_gossip() {
        let dialog = QuestDialog::from_labels(vec![
            paper("让我看看你的商品", 35),
            paper("当前任务：", 70),
            paper("[17] 深 林 的 钟 声 （完成）", 103),
            paper("!青石上的潮汐", 135),
            paper("冬港的灯", 166),
            button("再见"),
        ])
        .unwrap();
        assert_eq!(dialog.summary(), (None, false));
        assert_eq!(
            dialog.action("深林的钟声"),
            Some(DialogAction::Quest(80, 103))
        );
        assert_eq!(
            dialog.action("青石上的潮汐"),
            Some(DialogAction::Quest(80, 135))
        );
        assert_eq!(
            dialog.action("冬港的灯"),
            Some(DialogAction::Quest(80, 166))
        );
        for text in [
            "",
            "深林",
            "深林的钟声！",
            "让我看看你的商品",
            "当前任务：",
            "另一个委托",
        ] {
            assert_eq!(dialog.action(text), None);
        }
    }

    #[test]
    fn observations_distinguish_a_reward_panel_from_a_completed_quest() {
        let panel = QuestDialog::from_labels(vec![
            paper("渡鸦的足迹", 40),
            paper("请选择一件奖励", 90),
            button("完成任务"),
        ])
        .unwrap();
        assert_eq!(panel.summary(), (Some("渡鸦的足迹"), true));
        let duplicate = QuestDialog::from_labels(vec![
            paper("渡鸦的足迹", 40),
            paper("渡鸦的足迹", 90),
            button("完成任务"),
        ])
        .unwrap();
        assert_eq!(duplicate.summary(), (None, false));
    }

    #[test]
    fn accepts_only_matching_headings_on_quest_panels() {
        for (title, accept, decline) in [
            ("黑沙滩：最后一盏灯", "接受", "拒绝"),
            ("Wind and Snow", "Accept", "Decline"),
        ] {
            let dialog = QuestDialog::from_labels(vec![
                paper(&title.replace('：', ":"), 40),
                paper("沿着雪线寻找灯塔", 95),
                button(accept),
                button(decline),
            ])
            .unwrap();
            assert_eq!(dialog.action(title), Some(DialogAction::Accept(70, 250)));
            assert_eq!(dialog.action("沿着雪线寻找灯塔"), None);
        }
        assert_eq!(
            action(
                "云巅的信",
                vec![paper("云巅的信", 40), paper("任务目标", 94), button("接受")]
            ),
            Some(DialogAction::Accept(70, 250))
        );
    }

    #[test]
    fn recognized_turn_in_controls_require_an_exact_title() {
        for (title, next, cancel, complete) in [
            ("翡翠色的梦", "继续", "取消", "完成任务"),
            ("A Brand New Ballad", "Continue", "Cancel", "Complete Quest"),
        ] {
            assert_eq!(
                action(title, vec![paper(title, 40), button(next), button(cancel)]),
                Some(DialogAction::Continue(70, 250))
            );
            assert_eq!(
                action(title, vec![paper(title, 40), button(complete)]),
                Some(DialogAction::Complete(70, 250))
            );
        }
    }

    #[test]
    fn unrelated_ordinary_text_and_generic_buttons_are_not_panels() {
        for labels in [
            vec![paper("选择物品", 40)],
            vec![paper("买点什么？", 40), button("再见")],
            vec![button("完成任务")],
            vec![paper("朋友邀请", 40), button("接受")],
            vec![paper("朋友邀请", 40), button("接受"), button("拒绝")],
            vec![
                paper("可接任务", 40),
                paper("让我看看你的商品", 160),
                button("再见"),
            ],
            vec![paper("设置", 40), button("取消")],
            vec![paper("继续使用？", 40), button("继续")],
            vec![paper("继续使用？", 40), button("继续"), button("拒绝")],
        ] {
            assert!(QuestDialog::from_labels(labels).is_none());
        }
    }

    #[test]
    fn ambiguity_disabled_controls_and_missing_headings_never_authorize_input() {
        let name = "渡鸦的足迹";
        for rows in [
            vec![paper(name, 40), paper(name, 90), button("完成任务")],
            vec![
                paper("!渡鸦的足迹", 40),
                paper("!渡鸦的足迹", 90),
                button("再见"),
            ],
            vec![paper("渡鸦的足迹（未完成）", 40), button("再见")],
            vec![paper(name, 40), paper("落羽之谜", 40), button("完成任务")],
            vec![paper(name, 40), button("继续"), button("完成任务")],
            vec![
                paper(name, 40),
                label("完成任务", 75, 240, [100, 100, 100, 255]),
                button("取消"),
            ],
            vec![
                paper(name, 40),
                label("完成任务", 75, 20, [131, 18, 12, 255]),
            ],
            vec![label(name, 80, 40, [50, 50, 50, 255]), button("完成任务")],
            vec![paper("渡鸦的足迹：后续", 40), button("完成任务")],
        ] {
            assert_eq!(action(name, rows), None);
        }
    }

    #[test]
    fn reward_choices_require_the_player_even_when_the_button_looks_enabled() {
        assert_eq!(
            action(
                "艰难的选择",
                vec![paper("艰难的选择", 40), button("完成任务")]
            ),
            Some(DialogAction::Complete(70, 250))
        );
        assert_eq!(
            action(
                "银色雨林",
                vec![
                    paper("银色雨林", 40),
                    paper("请选择一件奖励", 90),
                    label("完成任务", 70, 250, [90, 90, 90, 255])
                ]
            ),
            Some(DialogAction::ChooseReward)
        );
        for prompt in ["你可以从以下奖励中选 择一件", "Choose one of the following"] {
            assert_eq!(
                action(
                    "石楠林的守望者",
                    vec![
                        paper("石楠林的守望者", 40),
                        paper(prompt, 90),
                        button("完成任务")
                    ]
                ),
                Some(DialogAction::ChooseReward)
            );
        }
    }
}
