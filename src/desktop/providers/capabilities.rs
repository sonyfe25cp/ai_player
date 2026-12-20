use super::{ACCENT, App, MUTED, Models, Settings, Success, assistant, cc_switch, egui};
use anyhow::{Context, Result};
use azeroth_companion::realtime;
use std::{
    sync::{Arc, Weak, mpsc},
    thread,
};

#[derive(
    Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, serde::Serialize, serde::Deserialize,
)]
pub(in crate::desktop) enum Capability {
    Text,
    Image,
    Timed,
    Decision,
    Stream,
}

impl Capability {
    pub(super) const ALL: [Self; 5] = [
        Self::Text,
        Self::Image,
        Self::Timed,
        Self::Decision,
        Self::Stream,
    ];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Text => "文本问答",
            Self::Image => "截图问答",
            Self::Timed => "定时看图",
            Self::Decision => "游戏操作决策",
            Self::Stream => "实时视频模型",
        }
    }
}

impl Models {
    pub(super) fn check(&self, which: Capability) -> &Check {
        match which {
            Capability::Text => &self.text_check,
            Capability::Image => &self.image_check,
            Capability::Timed => &self.timed_check,
            Capability::Decision => &self.decision_check,
            Capability::Stream => &self.stream_check,
        }
    }

    pub(super) fn check_mut(&mut self, which: Capability) -> &mut Check {
        match which {
            Capability::Text => &mut self.text_check,
            Capability::Image => &mut self.image_check,
            Capability::Timed => &mut self.timed_check,
            Capability::Decision => &mut self.decision_check,
            Capability::Stream => &mut self.stream_check,
        }
    }
}

// A receiver belongs to a single configuration. Editing or switching drops it
// immediately, so a late result can never certify a different model or key.
#[derive(Default)]
pub(super) enum Check {
    #[default]
    Idle,
    Editing,
    Queued,
    Running {
        rx: mpsc::Receiver<Result<()>>,
        _active: Arc<()>,
    },
    Verified,
    Used,
    Previous,
    RepliedBefore,
    ConnectedBefore,
    Unsupported(String),
    Unknown(String),
    Unavailable,
}

impl Check {
    pub(super) fn finish_edit(&mut self, focused: bool, ready: bool) -> bool {
        if matches!(self, Self::Editing) && !focused {
            *self = if ready { Self::Queued } else { Self::Idle };
            return ready;
        }
        false
    }

    fn run(
        ctx: &egui::Context,
        work: impl FnOnce(Weak<()>) -> Result<()> + Send + 'static,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let active = Arc::new(());
        let scope = Arc::downgrade(&active);
        thread::spawn(move || {
            let _ = tx.send(work(scope));
            ctx.request_repaint();
        });
        Self::Running {
            rx,
            _active: active,
        }
    }

    fn poll(&mut self) {
        let Self::Running { rx, .. } = self else {
            return;
        };
        *self = match rx.try_recv() {
            Ok(Ok(())) => Self::Verified,
            Ok(Err(e)) if assistant::vision_probe::is_unsupported(&e) => {
                Self::Unsupported(e.to_string())
            }
            Ok(Err(e)) => Self::Unknown(e.to_string()),
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Self::Unknown("检测已中断".into()),
        };
    }

    pub(super) fn running(&self) -> bool {
        matches!(self, Self::Running { .. } | Self::Queued)
    }

    pub(super) fn status(&self) -> (&'static str, &str, egui::Color32) {
        let (label, hint) = match self {
            Self::Idle => ("未检测", "当前配置尚未检测"),
            Self::Editing => ("待检测", "结束编辑后自动检测"),
            Self::Queued | Self::Running { .. } => ("检测中…", "正在等待测试结果"),
            Self::Verified => ("已验证", "本次启动后专项测试已通过"),
            Self::Used => ("已收到回复", "本次使用成功，仍可单独运行专项测试"),
            Self::Previous => ("上次通过", "上次专项检测通过，本次启动后尚未复测"),
            Self::RepliedBefore => ("上次有回复", "此前实际使用时收到回复，尚未通过专项检测"),
            Self::ConnectedBefore => ("上次已连接", "曾建立实时会话，尚未核实视频理解"),
            Self::Unsupported(reason) => ("不支持", reason.as_str()),
            Self::Unknown(reason) => ("未确认", reason.as_str()),
            Self::Unavailable => ("不可用", "远程明文 HTTP 不允许实时推流，请改用 HTTPS"),
        };
        let color = match self {
            Self::Verified | Self::Used => egui::Color32::from_rgb(130, 208, 169),
            Self::Unknown(_) | Self::Unsupported(_) | Self::Unavailable => ACCENT,
            _ => MUTED,
        };
        (label, hint, color)
    }

    pub(super) fn show(&self, ui: &mut egui::Ui, name: &str, detail: &str) {
        let (label, hint, color) = self.status();
        ui.colored_label(color, format!("{name} · {label}"))
            .on_hover_text(format!("{detail}\n{hint}"));
    }
}

impl App {
    pub(in crate::desktop) fn note_model_use(&mut self, which: Capability) {
        let check = self.models.check_mut(which);
        if !check.running() && !matches!(check, Check::Verified) {
            *check = Check::Used;
        }
        // A previous write may have failed or the saved copy may have been
        // cleared since the last reply. Store::commit skips identical saves.
        self.remember_model(which, Success::Reply);
    }

    pub(in crate::desktop) fn image_unsupported(&self) -> bool {
        matches!(self.models.image_check, Check::Unsupported(_))
    }

    pub(in crate::desktop) fn image_rejected(&mut self, error: &anyhow::Error) {
        self.models.image_check = Check::Unsupported(error.to_string());
    }

    pub(super) fn separate_stream(&self) -> bool {
        self.models.provider.is_bailian()
            || self.models.custom_realtime
            || (self.manual_models()
                && (!self.has_model() || self.models.chat_provider.is_bailian()))
    }

    pub(super) fn stream_settings(&self) -> Result<Settings> {
        if self.separate_stream() {
            if self.models.provider.is_bailian() {
                realtime::validate(self.models.provider, &self.watch.settings)?;
            }
            return Ok(self.watch.settings.clone());
        }
        let (mut settings, _) = self.model_settings()?;
        settings.endpoint =
            cc_switch::realtime_endpoint(&settings.endpoint).context("该地址不可用于实时推流")?;
        if !self.models.realtime_model.trim().is_empty() {
            settings.model.clone_from(&self.models.realtime_model);
        }
        Ok(settings)
    }

    pub(in crate::desktop) fn poll_capabilities(&mut self, ctx: &egui::Context) {
        for which in Capability::ALL {
            if !self.models.check(which).running() {
                continue;
            }
            if matches!(self.models.check(which), Check::Queued) {
                let pending = self.start_check(which, ctx);
                *self.models.check_mut(which) = pending;
            }
            let state = self.models.check_mut(which);
            state.poll();
            if !state.running() {
                let passed = matches!(state, Check::Verified);
                let (label, reason, _) = state.status();
                self.notice = if passed {
                    format!("{}测试通过。", which.name())
                } else {
                    format!("{} · {label} · {reason}", which.name())
                };
                if passed {
                    self.remember_model(which, Success::Tested);
                }
                ctx.request_repaint();
            }
        }
    }

    fn start_check(&self, which: Capability, ctx: &egui::Context) -> Check {
        if which == Capability::Stream {
            let provider = self.models.provider;
            return if !self.separate_stream()
                && self.models.bound.as_ref().is_some_and(|p| p.insecure)
            {
                Check::Unavailable
            } else {
                match self.stream_settings() {
                    Ok(settings) => Check::run(ctx, move |_| {
                        realtime::probe_frames_with_provider(provider, &settings)
                    }),
                    Err(e) => Check::Unknown(e.to_string()),
                }
            };
        }
        let (settings, http) = match self.model_settings() {
            Ok(config) => config,
            Err(e) => return Check::Unknown(e.to_string()),
        };
        Check::run(ctx, move |scope| {
            let mut valid = |_: u8| {
                anyhow::ensure!(scope.upgrade().is_some(), "模型检测已取消");
                Ok(())
            };
            valid(0)?;
            match which {
                Capability::Text => {
                    let answer = assistant::ask_with_images(
                        &settings,
                        "连接测试，请只回复“收到”。",
                        None,
                        &[],
                        &[],
                        http,
                        &mut valid,
                    )?;
                    anyhow::ensure!(!answer.trim().is_empty(), "文字连接未收到有效回复");
                    Ok(())
                }
                Capability::Image => {
                    assistant::vision_probe::probe_image_with_retry(&settings, http, &mut valid)
                }
                Capability::Timed => assistant::vision_probe::probe_timed(&settings, http),
                Capability::Decision => assistant::vision_probe::probe_decision(&settings, http),
                Capability::Stream => unreachable!(),
            }
        })
    }

    pub(in crate::desktop) fn online_check_failed(&mut self, timed: bool, message: &str) {
        let which = if timed {
            Capability::Timed
        } else {
            Capability::Stream
        };
        if !self.models.check(which).running() {
            *self.models.check_mut(which) = Check::Unknown(message.to_owned());
        }
    }
}
