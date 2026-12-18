//! Each player order has its own goal, rolling progress, action history and
//! outstanding request. No model worker receives an input capability.
use anyhow::{Result, ensure};
use azeroth_companion::{
    assistant::{
        Settings,
        pilot::{self, Action, Decision, DialogButton},
    },
    realtime::VideoFrame,
};
use image::RgbaImage;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

pub(super) struct Model {
    pub settings: Settings,
    pub http: bool,
    pub slots: String,
    pub spells: String,
    pub interact: bool,
    pub attack: String,
    pub map: bool,
    pub journal: bool,
}

struct Pending {
    frame: Arc<VideoFrame>,
    size: (u32, u32),
    cancelled: Arc<AtomicBool>,
    rx: mpsc::Receiver<Result<Decision>>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

pub(super) struct Pilot {
    goal: String,
    previous: String,
    progress: String,
    pending: Option<Pending>,
    history: Vec<String>,
    requests: usize,
    stale: u8,
    unchanged: u8,
    last: Option<Arc<VideoFrame>>,
    started: Instant,
}

impl Model {
    fn allows(&self, action: &Action) -> bool {
        match action {
            Action::Cast { slot } => {
                (1..=10).contains(slot) && self.slots.contains(char::from(b'0' + slot % 10))
            }
            Action::Interact => self.interact,
            Action::Map => self.map,
            Action::Journal => self.journal,
            Action::Point { x, y } => (120..=820).contains(x) && (180..=760).contains(y),
            _ => true,
        }
    }
}

// Compare a sparse grid in the world view, or a smaller region around a
// proposed selection. The two images must belong to the same window size.
pub(super) fn difference(a: &RgbaImage, b: &RgbaImage, point: Option<(u16, u16)>) -> u32 {
    if a.dimensions() != b.dimensions() || a.width() == 0 || a.height() == 0 {
        return 255;
    }
    let (left, top, step) = match point {
        Some((x, y)) => (
            u32::from(x).saturating_sub(24),
            u32::from(y).saturating_sub(24),
            3,
        ),
        None => (100, 100, 50),
    };
    let mut diff = 0u32;
    for row in 0..16 {
        for col in 0..16 {
            let x = (left + step * col).min(999) * a.width() / 1000;
            let y = (top + step * row).min(999) * a.height() / 1000;
            let (old, new) = (a.get_pixel(x, y), b.get_pixel(x, y));
            diff += (0..3)
                .map(|k| u32::from(old[k].abs_diff(new[k])))
                .sum::<u32>();
        }
    }
    diff / (256 * 3)
}

impl Pilot {
    pub fn new(goal: String, previous: String) -> Self {
        Self {
            goal,
            previous,
            progress: String::new(),
            pending: None,
            history: vec![],
            requests: 0,
            stale: 0,
            unchanged: 0,
            last: None,
            started: Instant::now(),
        }
    }

    fn state(&self, model: &Model) -> String {
        // Keep model summaries separate from the player's immutable instruction.
        // No game-specific OCR, entity lookup or local objective is required.
        serde_json::json!({
            "当前进度摘要（仅作参考，以最新画面为准）": self.progress,
            "前一次已结束的任务（仅供指代消解，不要继续执行）": self.previous,
            "攻击键": model.attack,
            "允许施法的数字键（0对应第十格）": model.slots,
            "玩家配置的技能": model.spells,
            "允许使用互动键": model.interact,
            "允许切换地图": model.map,
            "允许切换任务日志": model.journal,
            "场景点选范围": "x=120..820，y=180..760。超出时先调整位置或朝向。",
            "任务面板": "只用 dialog 指定完整标题和按钮，程序会验证位置，奖励由玩家选择。",
        })
        .to_string()
    }

    pub fn completion(&self, progress: &str, reason: &str) -> String {
        let confirmed = if progress.trim().is_empty() {
            &self.progress
        } else {
            progress
        };
        format!("{} / {confirmed} / {reason}", self.goal)
    }

    pub fn status(&self) -> String {
        let last = self
            .history
            .last()
            .map(String::as_str)
            .unwrap_or("观察游戏画面");
        let progress: String = self.progress.chars().take(72).collect();
        format!("AI 看图 · 第 {} 次 · {last}  {progress}", self.requests)
    }

    /// Record a step only once the OS accepted it, including the final click
    /// for a multi-frame pointer path. Never remember a proposed but stale step.
    pub fn record(&mut self, decision: Decision) {
        if !decision.progress.trim().is_empty() {
            self.progress = decision.progress;
        }
        let label = match decision.action {
            Action::Wait => "等待画面变化".into(),
            Action::Attack => "攻击".into(),
            Action::Cast { slot } => format!("施放第 {slot} 格技能"),
            Action::Target => "切换目标".into(),
            Action::Point { x, y } => format!("点选场景 ({x}, {y})"),
            Action::Move { key, ms } => format!("移动 {key} {ms} 毫秒"),
            Action::Jump => "跳跃".into(),
            Action::Interact => "互动".into(),
            Action::Map => "切换地图".into(),
            Action::Journal => "切换任务日志".into(),
            Action::Dialog { ref title, button } => {
                let label = match button {
                    DialogButton::Quest => "选择任务",
                    DialogButton::Continue => "继续",
                    DialogButton::Accept => "接受",
                    DialogButton::Complete => "完成任务",
                };
                format!("任务面板「{title}」点击「{label}」，等待下一帧核对结果")
            }
            Action::Stop { .. } | Action::Done { .. } => return,
        };
        if self.history.len() >= 8 {
            self.history.remove(0);
        }
        self.history.push(label);
    }

    pub fn propose(
        &mut self,
        model: &Model,
        window: usize,
        frame: &Arc<VideoFrame>,
        size: (u32, u32),
    ) -> Result<Option<Decision>> {
        ensure!(
            self.started.elapsed() < Duration::from_secs(600),
            "已到单条指令的十分钟上限"
        );
        if let Some(task) = &self.pending {
            let decision = match task.rx.try_recv() {
                Ok(result) => result?,
                Err(mpsc::TryRecvError::Empty) => {
                    ensure!(
                        task.frame.time.elapsed() < Duration::from_secs(12),
                        "看图决策超时"
                    );
                    return Ok(None);
                }
                Err(_) => anyhow::bail!("看图决策已中断"),
            };
            let task = self.pending.take().expect("pending decision");
            if matches!(decision.action, Action::Stop { .. }) {
                return Ok(Some(decision));
            }
            if task.size != size
                || task.frame.time.elapsed() > Duration::from_secs(10)
                || difference(&task.frame.preview, &frame.preview, None) > 36
                || matches!(decision.action, Action::Point{x,y} if difference(&task.frame.preview, &frame.preview, Some((x,y)))>22)
            {
                self.stale += 1;
                ensure!(self.stale < 3, "画面变化过快，已丢弃过时动作");
                return Ok(None);
            }
            ensure!(
                model.allows(&decision.action),
                "模型动作超出了已配置按键、技能槽或场景范围"
            );
            self.stale = 0;
            if !matches!(decision.action, Action::Done { .. }) {
                if self
                    .last
                    .as_ref()
                    .is_some_and(|last| difference(&last.preview, &frame.preview, None) < 3)
                {
                    self.unchanged += 1;
                    ensure!(
                        self.unchanged < 5,
                        "连续多步画面没有变化，请核对按键和角色状态"
                    );
                } else {
                    self.unchanged = 0;
                }
                self.last = Some(frame.clone());
            }
            return Ok(Some(decision));
        }
        ensure!(self.requests < 100, "已到单条指令一百次看图上限");
        let (tx, rx) = mpsc::sync_channel(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel = cancelled.clone();
        let image = frame.clone();
        let settings = model.settings.clone();
        let http = model.http;
        let goal = self.goal.clone();
        let state = self.state(model);
        let history = self.history.clone();
        thread::Builder::new()
            .name("game-vision".into())
            .spawn(move || {
                let result = (|| {
                    let mut jpeg = vec![];
                    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 82)
                        .encode_image(&image.preview)?;
                    ensure!(
                        !cancel.load(Ordering::Acquire)
                            && image.time.elapsed() < Duration::from_secs(2)
                            && unsafe { GetForegroundWindow().0 as usize } == window,
                        "已取消本次看图"
                    );
                    pilot::decide(&settings, &goal, &state, &history, &jpeg, http)
                })();
                let _ = tx.send(result);
            })?;
        self.requests += 1;
        self.pending = Some(Pending {
            frame: frame.clone(),
            size,
            cancelled,
            rx,
        });
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const SIZE: (u32, u32) = (1600, 900);

    fn model() -> Model {
        Model {
            settings: Settings::default(),
            http: false,
            slots: "20".into(),
            spells: String::new(),
            interact: true,
            attack: "1".into(),
            map: true,
            journal: false,
        }
    }

    fn frame(shade: u8) -> Arc<VideoFrame> {
        Arc::new(VideoFrame {
            time: Instant::now(),
            seq: 1,
            preview: RgbaImage::from_pixel(160, 90, image::Rgba([shade; 4])),
        })
    }

    fn simulated(ai: &mut Pilot, frame: &Arc<VideoFrame>) -> mpsc::SyncSender<Result<Decision>> {
        let (tx, rx) = mpsc::sync_channel(1);
        ai.pending = Some(Pending {
            frame: frame.clone(),
            size: SIZE,
            cancelled: Arc::new(AtomicBool::new(false)),
            rx,
        });
        tx
    }

    #[test]
    fn novel_goal_uses_visual_decisions_across_stages_without_an_ocr_match() {
        let goal = "帮我解决右边追踪栏里的委托，办完回来";
        let mut ai = Pilot::new(goal.into(), String::new());
        for (i, action) in [
            Action::Map,
            Action::Map,
            Action::Move {
                key: "A".into(),
                ms: 180,
            },
            Action::Move {
                key: "W".into(),
                ms: 700,
            },
            Action::Target,
            Action::Attack,
            Action::Cast { slot: 2 },
            Action::Point { x: 510, y: 440 },
            Action::Interact,
            Action::Dialog {
                title: "雾中回音".into(),
                button: DialogButton::Complete,
            },
        ]
        .into_iter()
        .enumerate()
        {
            let view = frame(20 * i as u8);
            let progress = format!("风铃峡谷，任务进度 {i}/37");
            simulated(&mut ai, &view)
                .send(Ok(Decision {
                    action: action.clone(),
                    progress: progress.clone(),
                }))
                .unwrap();
            let result = ai.propose(&model(), 0, &view, SIZE).unwrap().unwrap();
            assert_eq!(result.action, action);
            assert!(!ai.state(&model()).contains(&progress));
            ai.record(result);
            assert!(ai.state(&model()).contains(&progress));
            assert_eq!(ai.goal, goal);
        }
        assert_eq!(ai.history.len(), 8);
        assert!(ai.history.last().unwrap().contains("雾中回音"));
    }

    #[test]
    fn follow_up_keeps_confirmed_context_but_starts_with_no_pending_steps() {
        let mut first = Pilot::new("帮我把追踪栏第二项推进到可交付".into(), String::new());
        first.record(Decision {
            action: Action::Wait,
            progress: "第二项在山谷，等待核对进度".into(),
        });
        let summary = first.completion("已显示可交付", "已看见完成标志");
        let next = Pilot::new("回去交任务".into(), summary);
        let state = next.state(&model());
        assert!(state.contains("追踪栏第二项") && state.contains("已显示可交付"));
        assert!(!state.contains("等待核对进度"));
        assert_eq!(next.goal, "回去交任务");
        assert!(next.pending.is_none() && next.history.is_empty() && next.progress.is_empty());
    }

    #[test]
    fn cancelled_or_stale_results_never_change_the_progress_or_issue_input() {
        let mut ai = Pilot::new("沿河边赶到对岸".into(), String::new());
        let initial = frame(0);
        let decision = || Decision {
            action: Action::Move {
                key: "W".into(),
                ms: 300,
            },
            progress: "抵达渡口".into(),
        };
        let tx = simulated(&mut ai, &initial);
        let cancelled = ai.pending.as_ref().unwrap().cancelled.clone();
        ai.pending = None;
        assert!(cancelled.load(Ordering::Acquire));
        assert!(tx.send(Ok(decision())).is_err());
        simulated(&mut ai, &initial).send(Ok(decision())).unwrap();
        assert!(
            ai.propose(&model(), 0, &frame(255), SIZE)
                .unwrap()
                .is_none()
        );
        assert!(ai.history.is_empty() && ai.progress.is_empty());
    }

    #[test]
    fn only_player_enabled_controls_and_scene_points_are_permitted() {
        let m = model();
        assert!(!m.allows(&Action::Cast { slot: 1 }));
        assert!(m.allows(&Action::Cast { slot: 10 }));
        assert!(!m.allows(&Action::Journal));
        assert!(!m.allows(&Action::Point { x: 2, y: 2 }));
    }
}
