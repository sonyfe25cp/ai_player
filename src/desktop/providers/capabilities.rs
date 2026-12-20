use super::{ACCENT, App, MUTED, Settings, assistant, cc_switch, egui};
use anyhow::{Context, Result};
use azeroth_companion::realtime;
use std::{
    sync::{Arc, Weak, mpsc},
    thread,
};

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

    pub(super) fn show(&self, ui: &mut egui::Ui, name: &str, detail: &str) {
        let (label, hint) = match self {
            Self::Idle => ("未检测", "当前配置尚未检测"),
            Self::Editing => ("待检测", "结束编辑后自动检测"),
            Self::Queued | Self::Running { .. } => ("检测中…", "正在核对合成色块图的识别结果"),
            Self::Verified => ("已验证", "已正确读出测试图"),
            Self::Unsupported(reason) => ("不支持", reason.as_str()),
            Self::Unknown(reason) => ("未确认", reason.as_str()),
            Self::Unavailable => ("不可用", "远程明文 HTTP 不允许实时推流，请改用 HTTPS"),
        };
        let color = match self {
            Self::Verified => egui::Color32::from_rgb(130, 208, 169),
            Self::Unknown(_) | Self::Unsupported(_) | Self::Unavailable => ACCENT,
            _ => MUTED,
        };
        ui.colored_label(color, format!("{name} · {label}"))
            .on_hover_text(format!("{detail}\n{hint}"));
    }
}

impl App {
    pub(in crate::desktop) fn image_unsupported(&self) -> bool {
        matches!(self.models.image_check, Check::Unsupported(_))
    }

    pub(in crate::desktop) fn image_rejected(&mut self, error: &anyhow::Error) {
        self.models.image_check = Check::Unsupported(error.to_string());
    }

    pub(super) fn separate_stream(&self) -> bool {
        self.models.provider.is_bailian()
            || (self.manual_models()
                && (self.models.custom_realtime
                    || !self.has_model()
                    || self.models.chat_provider.is_bailian()))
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
        let image_pending = self.models.image_check.running();
        let stream_pending = self.models.stream_check.running();
        if matches!(self.models.image_check, Check::Queued) {
            self.models.image_check = match self.model_settings() {
                Ok((settings, http)) => Check::run(ctx, move |scope| {
                    assistant::vision_probe::probe_image_with_retry(&settings, http, &mut |_| {
                        anyhow::ensure!(scope.upgrade().is_some(), "模型检测已取消");
                        Ok(())
                    })
                }),
                Err(e) => Check::Unknown(e.to_string()),
            };
        }
        if matches!(self.models.stream_check, Check::Queued) {
            let provider = self.models.provider;
            self.models.stream_check = if !provider.is_bailian()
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
        self.models.image_check.poll();
        self.models.stream_check.poll();
        if (image_pending && !self.models.image_check.running())
            || (stream_pending && !self.models.stream_check.running())
        {
            ctx.request_repaint();
        }
    }
}
