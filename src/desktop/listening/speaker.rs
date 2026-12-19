//! One explicitly enrolled player. Speaker matching precedes both SenseVoice
//! and any downstream effects of a transcript, including game commands.
use super::{
    ACCENT, App, Arc, AtomicBool, Context, Event, Extractor, InputEvent, MUTED, Mode, Ordering,
    Outcome, RATE, Result, WINDOW, egui, ensure,
    profile::{self, Profile},
    rms, speaker_model, thread,
};
#[cfg(test)]
mod tests;

pub(super) const ENROLL_SECONDS: u64 = 8;
const PROMPT: &str = "我正在和朋友一起玩游戏，咱们先看地图，然后去交任务吧。";
// Cosine similarity with this specific CAM++ model, not a probability.
const MATCH: f32 = 0.57;
const STRICT_MATCH: f32 = 0.65;

#[derive(Default)]
pub(super) struct Speaker {
    pub extractor: Option<Arc<Extractor>>,
    pub progress: Option<String>,
    pub model_error: Option<String>,
    pub recorded: usize,
    profile: Option<Profile>,
    damaged: Option<String>,
    confirm_delete: bool,
}

impl Speaker {
    pub fn enabled(&self) -> bool {
        self.damaged.is_some() || self.profile.as_ref().is_some_and(|p| p.enabled)
    }

    pub fn blocked(&self) -> bool {
        self.damaged.is_some() || (self.enabled() && self.extractor.is_none())
    }

    pub fn gate(&self) -> Result<Option<Gate>> {
        ensure!(
            !self.blocked(),
            "声纹保护尚未就绪，请查看「设置 → 语音输入」。"
        );
        Ok(match self.profile.as_ref().filter(|p| p.enabled) {
            Some(profile) => Some(Gate {
                extractor: self.extractor.clone().context("声纹模型尚未就绪")?,
                profile: profile.clone(),
            }),
            None => None,
        })
    }

    pub fn save_enrollment(&mut self, embedding: Vec<f32>) -> Result<()> {
        self.save(Profile {
            embedding,
            enabled: true,
            strict: self.profile.as_ref().is_some_and(|p| p.strict),
        })
    }

    fn save(&mut self, profile: Profile) -> Result<()> {
        profile::save(&profile)?;
        self.profile = Some(profile);
        self.damaged = None;
        self.confirm_delete = false;
        Ok(())
    }
}

pub(super) struct Gate {
    extractor: Arc<Extractor>,
    profile: Profile,
}

fn similarity(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

impl Gate {
    pub fn accepts(&self, pcm: &[i16]) -> Result<bool> {
        if pcm.len() < RATE * 2 / 5 {
            return Ok(false);
        }
        let threshold = if self.profile.strict {
            STRICT_MATCH
        } else {
            MATCH
        };
        let score = |pcm: &[i16]| -> Result<f32> {
            Ok(similarity(&self.profile.embedding, &(self.extractor)(pcm)?))
        };
        // A long matching utterance can mask a second speaker's short order.
        // Require both a whole-clip match and consistent local matches.
        let overall = score(pcm)?;
        if !overall.is_finite() || overall < threshold {
            return Ok(false);
        }
        const SPAN: usize = RATE;
        if pcm.len() > SPAN + RATE / 2 {
            let tail = pcm.len() - SPAN;
            let hops = tail.div_ceil(4 * RATE / 5);
            // One-second clips have less phonetic variety than the whole.
            // Allow some variation, but reject a sharp change of speaker.
            let minimum = (threshold - 0.12).max(overall - 0.29);
            for start in (0..=hops).map(|i| i * tail / hops) {
                let part = &pcm[start..start + SPAN];
                if rms(part) >= 80 && score(part)? < minimum {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

pub(super) fn enroll(
    extractor: &Extractor,
    cancel: &AtomicBool,
    send: &impl Fn(InputEvent),
    capture: impl FnOnce(&mut dyn FnMut(&[i16]) -> bool) -> Result<()>,
) -> Result<Outcome> {
    let limit = ENROLL_SECONDS as usize * RATE;
    let mut audio = Vec::with_capacity(limit);
    let mut progress = 0;
    capture(&mut |pcm| {
        audio.extend_from_slice(&pcm[..pcm.len().min(limit - audio.len())]);
        if audio.len() - progress >= RATE / 10 {
            progress = audio.len();
            send(InputEvent::Enrolling(progress));
        }
        audio.len() < limit
    })?;
    ensure!(!cancel.load(Ordering::Relaxed), "已取消录入");
    let levels: Vec<_> = audio.chunks_exact(WINDOW).map(rms).collect();
    let mut sorted = levels.clone();
    sorted.sort_unstable();
    let max = sorted.get(sorted.len() * 9 / 10).copied().unwrap_or(0);
    let floor = sorted.get(sorted.len() / 10).copied().unwrap_or(0);
    ensure!(
        max >= 160 && max > floor.saturating_mul(4),
        "声音太轻或背景声太大，请靠近麦克风，在安静处重新录入。"
    );
    let cutoff = (max / 8).max(80).max(floor.saturating_mul(2));
    let voiced: Vec<_> = levels
        .iter()
        .enumerate()
        .filter_map(|(index, &v)| (v >= cutoff).then_some(index))
        .collect();
    ensure!(voiced.len() >= 100, "有效语音不足两秒，请完整读出提示语。");
    let start = voiced[0] * WINDOW;
    let mid = voiced[voiced.len() / 2] * WINDOW;
    let end = (voiced[voiced.len() - 1] + 1) * WINDOW;
    let first = extractor(&audio[start..mid])?;
    let second = extractor(&audio[mid..end])?;
    ensure!(
        similarity(&first, &second) >= MATCH,
        "前后两段声音不一致，请暂停电视，独自读完提示语。"
    );
    ensure!(!cancel.load(Ordering::Relaxed), "已取消录入");
    Ok(Outcome::Enrolled(extractor(&audio[start..end])?))
}

impl App {
    pub(super) fn restore_speaker(&mut self, context: &egui::Context) {
        match profile::load() {
            Ok(profile) => self.input.speaker.profile = profile,
            Err(error) => self.input.speaker.damaged = Some(error.to_string()),
        }
        if speaker_model::installed() {
            self.load_speaker(context, false);
        }
    }

    fn load_speaker(&mut self, context: &egui::Context, install: bool) {
        self.input.speaker.progress = Some("正在准备声纹模型…".into());
        self.input.speaker.model_error = None;
        let tx = self.tx.clone();
        let context = context.clone();
        thread::spawn(move || {
            let send = |event| {
                let _ = tx.send(Event::Input(event));
                context.request_repaint();
            };
            let result = (|| {
                if install {
                    speaker_model::install(|s| send(InputEvent::SpeakerProgress(s)))?;
                }
                speaker_model::load()
            })();
            send(InputEvent::SpeakerEngine(result));
        });
    }

    pub(super) fn speaker_controls(&mut self, ui: &mut egui::Ui, manual: bool) {
        let mut install = false;
        let mut enroll = false;
        let mut delete = false;
        let mut update = None;
        let enrolling = manual && self.input.pending.unwrap_or(self.input.mode) == Mode::Enroll;
        let speaker = &mut self.input.speaker;
        if enrolling {
            ui.colored_label(ACCENT, "录入我的声音 · 请用平常打游戏的音量朗读");
            ui.label(PROMPT);
            let progress = speaker.recorded as f32 / RATE as f32;
            ui.add(
                egui::ProgressBar::new(progress / ENROLL_SECONDS as f32)
                    .text(format!("{progress:.1} / {ENROLL_SECONDS} 秒")),
            );
            return;
        }
        ui.add_enabled_ui(!manual, |ui| {
            ui.horizontal_wrapped(|ui| {
                if let Some(mut saved) = speaker.profile.clone() {
                    let toggle = ui.checkbox(&mut saved.enabled, "只听我的声音").changed();
                    let strict = ui
                        .add_enabled(
                            saved.enabled,
                            egui::Checkbox::new(&mut saved.strict, "严格过滤"),
                        )
                        .on_hover_text("电视或旁人仍能触发时开启。很短或很轻的指令也更容易被忽略。")
                        .changed();
                    if toggle || strict {
                        update = Some(saved);
                    }
                } else {
                    ui.label("只听我的声音");
                }
                if let Some(progress) = &speaker.progress {
                    ui.spinner();
                    ui.colored_label(MUTED, progress);
                } else if speaker.extractor.is_none() {
                    install = ui
                        .button("安装或修复声纹模型 · 27 MiB")
                        .on_hover_text("从 GitHub 下载并校验，之后可离线使用。")
                        .clicked();
                } else {
                    let title = if speaker.profile.is_some() {
                        "重新录入"
                    } else {
                        "录入我的声音 · 8 秒"
                    };
                    enroll = ui.button(title).clicked();
                }
                if speaker.profile.is_some() || speaker.damaged.is_some() {
                    if speaker.confirm_delete {
                        delete = ui.button("确认删除声纹").clicked();
                        if ui.button("保留").clicked() {
                            speaker.confirm_delete = false;
                        }
                    } else if ui.button("删除声纹").clicked() {
                        speaker.confirm_delete = true;
                    }
                }
            });
        });
        if let Some(error) = speaker.damaged.as_ref().or(speaker.model_error.as_ref()) {
            ui.colored_label(ACCENT, error);
        }
        if speaker.blocked() {
            ui.colored_label(
                ACCENT,
                "声纹保护尚未就绪，已暂停语音输入。可修复模型或重新录入。",
            );
        } else if speaker.profile.is_none() {
            ui.colored_label(
                MUTED,
                "暂停电视，在安静处读一句话。录入后自动开启，仅在本机加密保存声纹，不保存录音。",
            );
        } else if speaker.enabled() {
            ui.colored_label(
                MUTED,
                "同时过滤连续语音和单次提问。多人同时说话时仍可能误判，急停请用 Ctrl+Alt+F9。",
            );
        } else {
            ui.colored_label(
                MUTED,
                "声纹已保留，当前未开启过滤。旁人和电视对白也可能被识别。",
            );
        }
        if install {
            self.load_speaker(ui.ctx(), true);
        } else if enroll {
            self.reset_voice_consent();
            self.input.speaker.recorded = 0;
            self.start_manual(ui.ctx(), Mode::Enroll);
        } else if delete || update.is_some() {
            self.reset_voice_consent();
            self.input.feedback = None;
            let speaker = &mut self.input.speaker;
            let result = if let Some(profile) = update {
                speaker.save(profile)
            } else {
                profile::delete().map(|()| {
                    speaker.profile = None;
                    speaker.damaged = None;
                    speaker.confirm_delete = false;
                })
            };
            self.notice = match result {
                Err(error) => error.to_string(),
                Ok(()) if delete => "已删除本机声纹，已恢复普通输入。".into(),
                Ok(()) => "已更新声纹设置。".into(),
            };
        }
    }
}
