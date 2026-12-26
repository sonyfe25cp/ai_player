//! Voice preferences are independent of model credentials and microphone settings.
use super::{
    ACCENT, App, Event, MUTED, audio, doubao, edge, egui, qwen, settings_path, system_voice, voice,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{BufRead, BufReader},
    sync::{Arc, atomic::AtomicBool},
    thread,
};

const SAMPLE: &str = "先别急，咱们看看任务日志。嗯，还差两只小怪，打完就可以回去交任务啦！";
const SAMPLE_EN: &str = "Hi, I'm Xideng. Where shall we go today?";

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
enum Engine {
    Edge,
    Qwen,
    Windows,
    Doubao,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Preferences {
    engine: Engine,
    edge: String,
    #[serde(default)]
    allow_edge: bool,
    windows: Option<String>,
    qwen: String,
    #[serde(default)]
    qwen_cpu_only: bool,
    style: usize,
    doubao: String,
}

impl Preferences {
    fn load(installed: bool, edge_installed: bool) -> Self {
        let bytes =
            settings_path().and_then(|path| fs::read(path.with_file_name("voice.json")).ok());
        Self::restore(bytes.as_deref(), installed, edge_installed)
    }

    fn restore(bytes: Option<&[u8]>, installed: bool, edge_installed: bool) -> Self {
        let mut prefs = bytes
            .and_then(|b| serde_json::from_slice(b).ok())
            .unwrap_or_else(|| Self {
                engine: if installed {
                    Engine::Qwen
                } else if edge_installed {
                    Engine::Edge
                } else {
                    Engine::Windows
                },
                windows: None,
                edge: edge::VOICES[0].0.into(),
                allow_edge: false,
                qwen: qwen::VOICES[0].0.into(),
                qwen_cpu_only: false,
                style: 0,
                doubao: doubao::VOICES[0].0.into(),
            });
        if !edge::VOICES.iter().any(|v| v.0 == prefs.edge) {
            prefs.edge = edge::VOICES[0].0.into();
        }
        if !qwen::VOICES.iter().any(|v| v.0 == prefs.qwen) {
            prefs.qwen = qwen::VOICES[0].0.into();
        }
        if prefs.style >= qwen::STYLES.len() {
            prefs.style = 0;
        }
        if !doubao::VOICES.iter().any(|v| v.0 == prefs.doubao) {
            prefs.doubao = doubao::VOICES[0].0.into();
        }
        prefs
    }

    fn save(&self) -> Result<()> {
        let path = settings_path()
            .context("找不到本地设置目录")?
            .with_file_name("voice.json");
        fs::create_dir_all(path.parent().expect("settings parent"))?;
        fs::write(path, serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
}

pub(super) struct Narrator {
    prefs: Preferences,
    voices: Vec<system_voice::Voice>,
    scan_error: Option<String>,
    key: String,
    consent: bool,
    installed: bool,
    edge_installed: bool,
    resident: Option<Arc<qwen::Resident>>,
    installing: bool,
    pub previewing: bool,
    pub progress: String,
}

pub(super) enum Speaker {
    Desktop(&'static str),
    Windows(String),
    Edge(String),
    Qwen(String, usize, bool, Option<Arc<qwen::Resident>>),
    Doubao { speaker: String, key: String },
}

impl Speaker {
    pub fn speak(self, text: &str, cancel: &AtomicBool) -> Result<()> {
        let text = spoken_text(text);
        match self {
            Self::Desktop(lang) => voice::speak(&text, lang, cancel),
            Self::Edge(speaker) => edge::speak(&speaker, &text, cancel),
            Self::Windows(id) => {
                let wav = system_voice::synthesize(&id, &text, cancel)?;
                audio::play_wav(&wav, cancel)
            }
            Self::Qwen(speaker, style, cpu_only, resident) => qwen::speak(
                &speaker,
                style,
                cpu_only,
                resident.as_deref(),
                &text,
                cancel,
            ),
            Self::Doubao { speaker, key } => {
                let pcm = doubao::synthesize(&key, &speaker, &text, cancel)?;
                audio::play_pcm(&pcm, 24_000, cancel)
            }
        }
    }
}

// Captions include visual headings and Markdown. Speak the actual sentences.
fn spoken_text(text: &str) -> String {
    let mut speech = String::new();
    for line in text.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let line = line
            .strip_prefix("看到  ")
            .or_else(|| line.strip_prefix("建议  "))
            .unwrap_or(line)
            .trim_start_matches("- ")
            .replace(['*', '`'], "");
        if !speech.is_empty() && !speech.ends_with(['。', '！', '？', '，', '：', '.', '!', '?'])
        {
            speech.push('。');
        }
        speech.push_str(&line);
    }
    speech.chars().take(350).collect()
}

fn display_name(voice: &system_voice::Voice) -> String {
    let name = match voice.name.as_str() {
        "Microsoft Yaoyao" => "瑶瑶",
        "Microsoft Huihui" => "慧慧",
        "Microsoft Kangkang" => "康康",
        other => other.trim_start_matches("Microsoft "),
    };
    let gender = if voice.female { "女声" } else { "男声" };
    let language = match voice.language.as_str() {
        "zh-CN" => "普通话",
        "en-US" => "美式英语",
        other => other,
    };
    format!("{name}  ·  {language}{gender}")
}

impl Narrator {
    pub fn new() -> Self {
        let installed = qwen::installed();
        let edge_installed = edge::installed();
        Self {
            prefs: Preferences::load(installed, edge_installed),
            voices: Vec::new(),
            scan_error: None,
            key: String::new(),
            consent: false,
            installed,
            edge_installed,
            resident: None,
            installing: false,
            progress: String::new(),
            previewing: false,
        }
    }

    pub fn set_voices(&mut self, result: Result<Vec<system_voice::Voice>>) {
        match result {
            Ok(voices) => {
                self.voices = voices;
                self.scan_error = None;
            }
            Err(err) => self.scan_error = Some(err.to_string()),
        }
    }

    pub(super) fn prepare(&mut self, ctx: &egui::Context, enabled: bool) {
        if !enabled || self.active() != Engine::Qwen {
            self.resident = None;
        } else if !self.resident.as_ref().is_some_and(|r| {
            r.matches(&self.prefs.qwen, self.prefs.style, self.prefs.qwen_cpu_only)
        }) {
            self.resident = None;
            self.resident = Some(qwen::Resident::prepare(
                &self.prefs.qwen,
                self.prefs.style,
                self.prefs.qwen_cpu_only,
                ctx,
            ));
        }
    }

    fn windows_voice(&self, lang: &str) -> Option<&system_voice::Voice> {
        self.voices
            .iter()
            .find(|v| Some(&v.id) == self.prefs.windows.as_ref())
            .or_else(|| self.voices.iter().find(|v| v.language == lang))
    }

    fn ready(&self) -> bool {
        match self.prefs.engine {
            Engine::Edge => self.edge_installed && self.prefs.allow_edge,
            Engine::Qwen => self.installed,
            Engine::Windows => true,
            Engine::Doubao => self.consent && !self.key.trim().is_empty(),
        }
    }

    fn active(&self) -> Engine {
        if self.ready() {
            self.prefs.engine
        } else if self.installed {
            Engine::Qwen
        } else {
            Engine::Windows
        }
    }

    fn can_preview(&self) -> bool {
        self.ready() || (self.prefs.engine == Engine::Edge && self.edge_installed)
    }

    pub fn utterance(&self, lang: &'static str, text: Option<String>) -> (Speaker, String) {
        // Before the user opts in, an explicit Edge preview may only send
        // this built-in line. Captions and answers always use active().
        let engine = if text.is_none() && self.can_preview() {
            self.prefs.engine
        } else {
            self.active()
        };
        let speaker = match engine {
            Engine::Edge => Speaker::Edge(self.prefs.edge.clone()),
            Engine::Doubao => Speaker::Doubao {
                speaker: self.prefs.doubao.clone(),
                key: self.key.clone(),
            },
            Engine::Qwen => Speaker::Qwen(
                self.prefs.qwen.clone(),
                self.prefs.style,
                self.prefs.qwen_cpu_only,
                self.resident.clone(),
            ),
            Engine::Windows => match self.windows_voice(lang) {
                Some(v) => Speaker::Windows(v.id.clone()),
                None => Speaker::Desktop(lang),
            },
        };
        (
            speaker,
            text.unwrap_or_else(|| self.sample(lang).to_owned()),
        )
    }

    fn sample(&self, lang: &str) -> &'static str {
        if self.prefs.engine == Engine::Windows
            && self
                .windows_voice(lang)
                .map_or(lang, |v| &v.language)
                .starts_with("en-")
        {
            SAMPLE_EN
        } else {
            SAMPLE
        }
    }

    fn windows_picker(&mut self, ui: &mut egui::Ui, lang: &str) {
        let chosen = self.windows_voice(lang);
        let missing =
            self.prefs.windows.is_some() && chosen.map(|v| &v.id) != self.prefs.windows.as_ref();
        let label = chosen
            .map(display_name)
            .unwrap_or_else(|| format!("桌面语音  ·  {lang}"));
        let label = if self.prefs.windows.is_none() || missing {
            format!("自动  ·  {label}")
        } else {
            label
        };
        egui::ComboBox::from_id_salt("windows-voice")
            .width(252.)
            .truncate()
            .selected_text(label)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.prefs.windows, None, "自动  ·  跟随提问语言");
                for v in &self.voices {
                    ui.selectable_value(
                        &mut self.prefs.windows,
                        Some(v.id.clone()),
                        display_name(v),
                    );
                }
            });
        if missing {
            ui.colored_label(ACCENT, "原音色未找到，暂用自动选择。");
        }
    }
}

fn install(engine: Engine, mut progress: impl FnMut(String)) -> Result<()> {
    let (script, installed): (&str, fn() -> bool) = match engine {
        Engine::Edge => (
            include_str!("../../scripts/install-edge-voices.ps1"),
            edge::installed,
        ),
        Engine::Qwen => (
            include_str!("../../scripts/install-voices.ps1"),
            qwen::installed,
        ),
        _ => anyhow::bail!("该音色无需安装"),
    };
    let mut child = voice::command(script.trim_start_matches('\u{feff}'), "")
        .spawn()
        .context("无法启动音色安装程序")?;
    let mut error = "音色安装失败，请检查网络和磁盘空间后重试。".to_owned();
    for line in BufReader::new(child.stdout.take().expect("piped stdout"))
        .lines()
        .map_while(Result::ok)
    {
        if line.starts_with("安装失败") {
            error.clone_from(&line);
        }
        progress(line.trim().into());
    }
    ensure!(child.wait()?.success() && installed(), "{error}");
    Ok(())
}

impl App {
    pub(super) fn finish_voice_pack(&mut self, result: Result<()>) {
        self.narrator.installing = false;
        self.narrator.installed = qwen::installed();
        self.narrator.edge_installed = edge::installed();
        self.notice = match result {
            Ok(()) => "音色组件已就绪，可在「设置 → 语音播报」中选择。".into(),
            Err(err) => err.to_string(),
        };
    }

    pub(super) fn voice_controls(&mut self, ui: &mut egui::Ui) {
        if ui.checkbox(&mut self.speech, "启用语音播报").changed() && !self.speech {
            self.stop_speech();
            self.narrator.resident = None;
        }
        let busy = self.busy();
        let n = &mut self.narrator;
        let before = n.prefs.clone();
        let was_ready = n.ready();
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(MUTED, "播报引擎");
            for (engine, name) in [
                (Engine::Edge, "微软"),
                (Engine::Qwen, "千问"),
                (Engine::Windows, "Windows"),
                (Engine::Doubao, "豆包"),
            ] {
                ui.selectable_value(&mut n.prefs.engine, engine, name);
            }
        });
        if n.prefs.engine != before.engine {
            n.consent = false;
        }
        let mut preview = false;
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(MUTED, "播报音色");
            match n.prefs.engine {
                Engine::Windows => n.windows_picker(ui, self.input.language),
                Engine::Edge | Engine::Qwen | Engine::Doubao => {
                    let (voices, selected) = match n.prefs.engine {
                        Engine::Edge => (edge::VOICES, &mut n.prefs.edge),
                        Engine::Qwen => (qwen::VOICES, &mut n.prefs.qwen),
                        _ => (doubao::VOICES, &mut n.prefs.doubao),
                    };
                    let name = voices
                        .iter()
                        .find(|v| v.0 == *selected)
                        .unwrap_or(&voices[0])
                        .1;
                    egui::ComboBox::from_id_salt("neural-voice")
                        .width(252.)
                        .truncate()
                        .selected_text(name)
                        .show_ui(ui, |ui| {
                            for &(id, label) in voices {
                                ui.selectable_value(selected, id.into(), label);
                            }
                        });
                }
            }
            let label = if n.previewing { "停止" } else { "试听" };
            preview = ui
                .add_enabled(
                    self.speech && !busy && n.can_preview(),
                    egui::Button::new(label),
                )
                .on_hover_text(n.sample(self.input.language))
                .clicked();
        });
        match n.prefs.engine {
            Engine::Doubao => {
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut n.key)
                            .password(true)
                            .desired_width(400.)
                            .hint_text("火山引擎语音 API Key（仅本次）"),
                    )
                    .changed()
                {
                    n.consent = false;
                }
                ui.colored_label(ACCENT, "朗读文字会发给火山引擎，试听也可能计费。");
                ui.add_enabled(
                    !n.key.trim().is_empty(),
                    egui::Checkbox::new(&mut n.consent, "本次允许使用豆包语音"),
                );
            }
            Engine::Edge if n.edge_installed => {
                ui.colored_label(MUTED, "无需密钥。试听只发送固定示例给微软。");
                ui.checkbox(&mut n.prefs.allow_edge, "允许向微软发送播报文字并记住选择");
            }
            Engine::Qwen if n.installed => {
                ui.horizontal(|ui| {
                    ui.colored_label(MUTED, "说话语气");
                    egui::ComboBox::from_id_salt("voice-style")
                        .width(252.)
                        .selected_text(qwen::STYLES[n.prefs.style].0)
                        .show_ui(ui, |ui| {
                            for (i, &(label, _)) in qwen::STYLES.iter().enumerate() {
                                ui.selectable_value(&mut n.prefs.style, i, label);
                            }
                        });
                });
                ui.colored_label(MUTED, "千问 1.7B  ·  本机流式合成，无需联网");
                ui.checkbox(&mut n.prefs.qwen_cpu_only, "低显存模式（使用 CPU 合成）")
                    .on_hover_text("仅影响千问语音。会占用更多内存和 CPU，合成可能变慢。");
                if n.prefs.qwen_cpu_only {
                    ui.colored_label(MUTED, "使用更多内存和 CPU，合成可能变慢。");
                }
                if let Some(resident) = &n.resident {
                    ui.colored_label(MUTED, resident.status()).on_hover_text(
                        "首次播报或试听时加载，空闲 30 秒后自动卸载。关闭播报或切换引擎、音色、合成方式也会卸载。",
                    );
                }
            }
            engine @ (Engine::Qwen | Engine::Edge) => {
                let (button, hint) = if engine == Engine::Qwen {
                    (
                        "下载千问离线音色  ·  约 1.5 GB",
                        "从 GitHub 和 Hugging Face 下载，推荐独立显卡。",
                    )
                } else {
                    (
                        "安装微软在线朗读组件  ·  约 12 MB",
                        "从 Python 官网和 PyPI 下载开源客户端，使用时需联网。",
                    )
                };
                if n.installing {
                    ui.horizontal_wrapped(|ui| {
                        ui.spinner();
                        ui.label(&n.progress);
                    });
                } else if ui.button(button).on_hover_text(hint).clicked() {
                    n.installing = true;
                    n.progress = "正在准备下载…".into();
                    let tx = self.tx.clone();
                    let context = ui.ctx().clone();
                    thread::spawn(move || {
                        let result = install(engine, |progress| {
                            let _ = tx.send(Event::VoiceProgress(progress));
                            context.request_repaint();
                        });
                        let _ = tx.send(Event::VoicePack(result));
                        context.request_repaint();
                    });
                }
            }
            Engine::Windows => {
                if let Some(err) = &n.scan_error {
                    ui.colored_label(ACCENT, err);
                }
            }
        }
        if !n.ready() {
            ui.colored_label(
                MUTED,
                if n.installed {
                    "启用前暂用千问离线音色。"
                } else {
                    "启用前暂用 Windows 音色播报。"
                },
            );
        }
        if n.prefs != before {
            if n.prefs.engine != before.engine {
                // An unconfigured engine may still fall back to Qwen on the
                // next utterance. Release the old selection immediately.
                n.resident = None;
            }
            if let Err(err) = n.prefs.save() {
                self.notice = format!("本次音色已更改，保存失败。{err}");
            }
            self.stop_speech();
        } else if was_ready != n.ready() || (preview && n.previewing) {
            self.stop_speech();
        } else if preview {
            self.start_speech(ui.ctx(), None, None);
        }
        self.narrator.prepare(ui.ctx(), self.speech);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qwen_backend_preference_is_backward_compatible_and_applies_to_each_utterance() -> Result<()>
    {
        let mut n = Narrator::new();
        n.installed = true;
        let mut legacy = serde_json::to_value(Preferences::restore(None, true, false))?;
        legacy["qwen"] = "vivian".into();
        legacy.as_object_mut().unwrap().remove("qwen_cpu_only");
        n.prefs = Preferences::restore(Some(&serde_json::to_vec(&legacy)?), true, false);
        assert!(!n.prefs.qwen_cpu_only);
        assert_eq!(n.prefs.qwen, "vivian");
        let ctx = egui::Context::default();
        n.prepare(&ctx, true);
        let original = Arc::downgrade(n.resident.as_ref().unwrap());
        n.prefs.qwen_cpu_only = true;
        n.prefs = Preferences::restore(Some(&serde_json::to_vec(&n.prefs)?), true, false);
        n.prepare(&ctx, true);
        assert!(original.upgrade().is_none());
        let current = Arc::downgrade(n.resident.as_ref().unwrap());
        for text in [None, Some("播报内容".into())] {
            let (speaker, _) = n.utterance("zh-CN", text);
            assert!(
                matches!(speaker, Speaker::Qwen(_, _, true, Some(r)) if r.matches("vivian", 0, true))
            );
        }
        n.prefs.engine = Engine::Doubao;
        assert!(matches!(
            n.utterance("zh-CN", Some("回退".into())).0,
            Speaker::Qwen(_, _, true, _)
        ));
        n.prepare(&ctx, false);
        assert!(current.upgrade().is_none());
        assert!(n.resident.is_none());
        Ok(())
    }

    #[test]
    fn online_preview_is_limited_to_the_sample_until_opt_in() -> Result<()> {
        let mut n = Narrator::new();
        n.prefs = Preferences::restore(None, true, true);
        assert!(n.prefs.engine == Engine::Qwen);
        n.prefs.engine = Engine::Edge;
        n.edge_installed = true;
        n.installed = true;
        n.prefs.edge = edge::VOICES[1].0.to_owned();
        let (preview, sample) = n.utterance("zh-CN", None);
        assert!(matches!(preview, Speaker::Edge(id) if id == edge::VOICES[1].0));
        assert_eq!(sample, SAMPLE);
        let answer = || Some("任务进度".to_string());
        assert!(matches!(
            n.utterance("zh-CN", answer()).0,
            Speaker::Qwen(..)
        ));
        n.prefs.allow_edge = true;
        n.key = "never-save-this".into();
        n.prefs.style = 2;
        let saved = serde_json::to_vec(&n.prefs)?;
        assert!(!String::from_utf8_lossy(&saved).contains(&n.key));
        n.prefs = Preferences::restore(Some(&saved), true, true);
        assert_eq!(n.prefs.style, 2);
        assert!(
            matches!(n.utterance("zh-CN", answer()).0, Speaker::Edge(id) if id == edge::VOICES[1].0)
        );
        n.prefs.engine = Engine::Doubao;
        assert!(matches!(
            n.utterance("zh-CN", answer()).0,
            Speaker::Qwen(..)
        ));
        n.consent = true;
        assert!(matches!(
            n.utterance("zh-CN", answer()).0,
            Speaker::Doubao { .. }
        ));
        n.prefs = Preferences::restore(Some(b"bad settings"), false, false);
        assert!(!n.prefs.allow_edge && n.prefs.engine == Engine::Windows);
        Ok(())
    }

    #[test]
    fn extra_edge_voices_keep_preferences_and_online_consent() -> Result<()> {
        let mut n = Narrator::new();
        n.edge_installed = true;
        n.installed = true;
        let mut ids = std::collections::HashSet::new();
        assert_eq!(edge::VOICES.len(), 8);
        assert_eq!(edge::VOICES[0].0, "zh-CN-XiaoxiaoNeural");
        assert_eq!(edge::VOICES[1].0, "zh-CN-XiaoyiNeural");
        for &(id, label) in edge::VOICES {
            assert!(ids.insert(id));
            assert!(!label.is_empty());
            n.prefs = Preferences::restore(None, true, true);
            n.prefs.engine = Engine::Edge;
            n.prefs.edge = id.to_owned();
            n.prefs = Preferences::restore(Some(&serde_json::to_vec(&n.prefs)?), true, true);
            assert_eq!(n.prefs.edge, id);
            assert!(!n.prefs.allow_edge);
            let (speaker, sample) = n.utterance("zh-CN", None);
            assert!(matches!(speaker, Speaker::Edge(voice) if voice == id));
            assert_eq!(sample, SAMPLE);
            assert!(matches!(
                n.utterance("zh-CN", Some("游戏任务".into())).0,
                Speaker::Qwen(..)
            ));
            n.prefs.allow_edge = true;
            assert!(
                matches!(n.utterance("zh-CN", Some("游戏任务".into())).0, Speaker::Edge(voice) if voice == id)
            );
        }
        n.prefs.edge = "unlisted-voice".into();
        n.prefs = Preferences::restore(Some(&serde_json::to_vec(&n.prefs)?), true, true);
        assert_eq!(n.prefs.edge, "zh-CN-XiaoxiaoNeural");
        Ok(())
    }

    #[test]
    fn spoken_lines_skip_visual_labels_and_keep_meaningful_pauses() {
        assert_eq!(
            spoken_text("看到  还差两只怪\n建议  先**回蓝**。"),
            "还差两只怪。先回蓝。"
        );
        assert_eq!(spoken_text("建议不要冲。"), "建议不要冲。");
        assert_eq!(spoken_text(&"云".repeat(400)).chars().count(), 350);
    }

    #[test]
    fn picker_is_in_view_and_shows_the_preferred_voice_on_small_windows() {
        let mut app = App::new();
        app.narrator.edge_installed = true;
        app.narrator.installed = true;
        app.narrator.prefs = Preferences::restore(None, true, true);
        let ctx = egui::Context::default();
        super::super::theme(&ctx);
        for size in [egui::vec2(490., 420.), egui::vec2(720., 520.)] {
            let mut labels = Vec::new();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            for _ in 0..3 {
                let out = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| app.voice_controls(ui));
                    },
                );
                labels = out
                    .shapes
                    .into_iter()
                    .filter_map(|s| {
                        if let egui::Shape::Text(t) = s.shape {
                            let text = t.galley.text().to_string();
                            if text.contains("苏瑶") || text == "试听" || text == "播报音色"
                            {
                                let bounds = t.galley.rect.translate(t.pos.to_vec2());
                                assert!(
                                    screen.contains_rect(bounds)
                                        && s.clip_rect.contains_rect(bounds)
                                );
                            }
                            Some(text)
                        } else {
                            None
                        }
                    })
                    .collect();
            }
            assert!(labels.iter().any(|s| s == "播报音色"));
            assert!(labels.iter().any(|s| s.contains("苏瑶")));
            assert!(labels.iter().any(|s| s == "试听"));
        }
    }
}
