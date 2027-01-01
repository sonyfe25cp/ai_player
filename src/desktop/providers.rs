use super::{ACCENT, App, MUTED, Settings, assistant, egui};
use anyhow::{Context, Result, ensure};
use azeroth_companion::cc_switch::{self, Profile};
use azeroth_companion::realtime::{self, Provider};
use std::path::PathBuf;

mod bailian;
mod capabilities;
mod overview;
mod personal;
mod vault;
use bailian::Drafts;
pub(super) use capabilities::Capability;
use capabilities::Check;
pub(super) use personal::Success;

pub(super) fn probe() -> Result<()> {
    let profiles = cc_switch::discover()?;
    println!(
        "CC Switch: {} compatible profile(s), offline",
        profiles.len()
    );
    for p in &profiles {
        println!(
            "{} | {} | {} | {} | {}",
            p.source(),
            p.protocol(),
            p.model,
            if p.current { "current" } else { "alternative" },
            if p.insecure {
                "remote HTTP: approval required"
            } else {
                "HTTPS or loopback"
            }
        );
    }
    ensure!(!profiles.is_empty(), "没有带 API Key 的兼容配置");
    Ok(())
}

#[derive(PartialEq, Copy, Clone)]
enum Source {
    Local,
    Switch,
    Manual,
}

pub(super) struct Models {
    source: Source,
    directory: Option<PathBuf>,
    profiles: Vec<Profile>,
    selected: usize,
    error: Option<String>,
    // A binding is an immutable snapshot of the approved route, with no key.
    bound: Option<Profile>,
    confirm_http: bool,
    realtime_model: String,
    custom_realtime: bool,
    chat_provider: Provider,
    chat_drafts: Drafts,
    pub(super) provider: Provider,
    stream_drafts: Drafts,
    personal: personal::Store,
    text_check: Check,
    image_check: Check,
    timed_check: Check,
    decision_check: Check,
    stream_check: Check,
}

impl Models {
    pub fn new(manual: bool) -> Self {
        let mut models = Self {
            source: Source::Local,
            directory: cc_switch::directory().ok(),
            profiles: Vec::new(),
            selected: 0,
            error: None,
            bound: None,
            confirm_http: false,
            realtime_model: String::new(),
            custom_realtime: false,
            chat_provider: Provider::OpenAi,
            chat_drafts: Drafts::default(),
            provider: Provider::OpenAi,
            stream_drafts: Drafts::default(),
            personal: personal::Store::default(),
            text_check: Check::Idle,
            image_check: Check::Idle,
            timed_check: Check::Idle,
            decision_check: Check::Idle,
            stream_check: Check::Idle,
        };
        if cfg!(test) {
            models.directory = None;
        } else {
            models.refresh();
        }
        models.source = if manual {
            // A saved manual endpoint may be a keyless local model. Recheck
            // it once on use, just as for a freshly completed configuration.
            models.image_check = Check::Editing;
            Source::Manual
        } else if models.profiles.is_empty() {
            Source::Local
        } else {
            Source::Switch
        };
        models
    }

    fn reset(&mut self) {
        self.bound = None;
        self.confirm_http = false;
        self.realtime_model.clear();
        self.reset_http_checks();
        if !self.provider.is_bailian() && !self.custom_realtime {
            self.stream_check = Check::Idle;
        }
    }

    fn reset_http_checks(&mut self) {
        self.text_check = Check::Idle;
        self.image_check = Check::Idle;
        self.timed_check = Check::Idle;
        self.decision_check = Check::Idle;
    }

    fn independent_probe(&self) -> bool {
        self.provider.is_bailian()
            || self.custom_realtime
            || (self.source == Source::Manual && self.chat_provider.is_bailian())
    }

    fn queue_checks(&mut self) {
        self.image_check = Check::Queued;
        // The independent Bailian probe costs money and is always opt-in.
        if !self.independent_probe() {
            self.stream_check = Check::Queued;
        }
    }

    fn refresh(&mut self) {
        self.reset();
        self.selected = 0;
        self.profiles.clear();
        self.error = None;
        let Some(dir) = self.directory.as_deref() else {
            self.error = Some("找不到 CC Switch 目录".into());
            return;
        };
        match cc_switch::discover_in(dir) {
            Ok(profiles) => self.profiles = profiles,
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    fn resolve(&self, profile: &Profile) -> Result<Settings> {
        let dir = self.directory.as_deref().context("找不到 CC Switch 目录")?;
        cc_switch::resolve_in(dir, profile, self.confirm_http)
    }
}

impl App {
    pub(super) fn model_status(&self) -> String {
        if self.watch.live.is_some() {
            self.watch.status()
        } else if let Some(p) = &self.models.bound {
            let transport = if p.insecure { " · 明文 HTTP" } else { "" };
            format!("{} / {}{transport}", p.name, p.model)
        } else if self.has_model() {
            if self.settings.model.trim().is_empty() {
                "未填写模型名".into()
            } else {
                self.settings.model.clone()
            }
        } else if self.hybrid.ready() {
            "本机 · Qwen3-VL".into()
        } else {
            "仅本地".into()
        }
    }

    pub(super) fn manual_models(&self) -> bool {
        self.models.source == Source::Manual
    }

    pub(super) fn cc_bound(&self) -> bool {
        self.models.source == Source::Switch && self.models.bound.is_some()
    }

    pub(super) fn has_model(&self) -> bool {
        self.cc_bound()
            || (self.models.source == Source::Manual && !self.settings.endpoint.trim().is_empty())
    }

    // Two CC Switch profiles can share a URL and a model but use different accounts.
    pub(super) fn memory_route(&self, route: &str) -> String {
        let profile = self.models.bound.as_ref().map(Profile::memory_partition);
        serde_json::json!([route, profile]).to_string()
    }

    pub(super) fn vision_destination(&self) -> (&str, &str) {
        match &self.models.bound {
            Some(p) => (&p.model, &p.endpoint),
            None => (&self.settings.model, &self.settings.endpoint),
        }
    }

    // Do not copy CC Switch keys into editable text boxes or persisted settings.
    pub(super) fn model_settings(&self) -> Result<(Settings, bool)> {
        if self.models.source == Source::Manual {
            self.models.chat_provider.validate_http(&self.settings)?;
            return Ok((self.settings.clone(), false));
        }
        let profile = self
            .models
            .bound
            .as_ref()
            .filter(|_| self.cc_bound())
            .context("请先选择并接入模型")?;
        Ok((self.models.resolve(profile)?, profile.insecure))
    }

    // Capture just the approved route. Reopening CC Switch can block on a
    // database lock, so resolve the credential on the reflection thread.
    pub(super) fn reflection_settings(
        &self,
        realtime: bool,
    ) -> impl FnOnce() -> Result<(Settings, bool)> + Send + 'static + use<> {
        let manual = (self.manual_models() || (realtime && self.separate_stream())).then(|| {
            if realtime {
                self.stream_settings().map(|s| (s, false))
            } else {
                self.model_settings()
            }
        });
        let profile = self.models.bound.clone().filter(|_| self.cc_bound());
        let directory = self.models.directory.clone();
        let allow_http = self.models.confirm_http;
        let stream_model = self.models.realtime_model.clone();
        move || {
            if let Some(result) = manual {
                return result;
            }
            let p = profile.context("当前模型未接入")?;
            let dir = directory.context("找不到 CC Switch 目录")?;
            let mut settings = cc_switch::resolve_in(&dir, &p, allow_http)?;
            if realtime {
                settings.endpoint = p.realtime_endpoint().context("实时接入不可用")?;
                if !stream_model.trim().is_empty() {
                    settings.model = stream_model;
                }
            }
            Ok((settings, !realtime && p.insecure))
        }
    }

    fn discard_model_context(&mut self) {
        self.companion.revoke_model();
        self.disable_control("模型接入已变化，请重新授权游戏操作。");
        self.stop_voice_input();
        self.history.clear();
        self.frozen = None;
        self.texture = None;
        self.models.reset();
    }

    pub(super) fn model_controls(&mut self, ui: &mut egui::Ui) {
        ui.add_enabled_ui(!self.busy(), |ui| {
            let source = self.models.source;
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.models.source, Source::Switch, "CC Switch");
                ui.selectable_value(&mut self.models.source, Source::Manual, "手动填写");
                ui.selectable_value(&mut self.models.source, Source::Local, "仅本地");
            });
            if source != self.models.source {
                self.discard_model_context();
                if self.models.source == Source::Local {
                    self.suspend_saved_chat();
                }
                if self.manual_models() {
                    self.models.image_check = Check::Editing;
                }
                self.notice = "已切换问答来源，不会向新模型转发之前的对话。".into();
            }
            match self.models.source {
                Source::Local => {
                    ui.colored_label(MUTED, "仅查询本机识别和游戏词表。自由聊天请选「手动填写」或接入 CC Switch。");
                }
                Source::Switch => self.switch_controls(ui),
                Source::Manual => self.manual_controls(ui),
            }
            self.hybrid_controls(ui);
            if !self.has_model() {
                self.realtime_controls(ui);
                return;
            }
            ui.horizontal_wrapped(|ui| {
                self.models
                    .image_check
                    .show(ui, "图片", self.vision_destination().0);
                let stream_model = if self.separate_stream() {
                    &self.watch.settings.model
                } else if self.models.realtime_model.is_empty() {
                    self.vision_destination().0
                } else {
                    &self.models.realtime_model
                };
                self.models.stream_check.show(
                    ui,
                    if self.models.provider.is_bailian() { "百炼视频流" } else { "视频流" },
                    &format!("{} · {stream_model} · 连续帧", self.models.provider.label()),
                );
            });
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(!self.models.text_check.running(), egui::Button::new("测试文字连接"))
                    .on_hover_text("只发送一条测试文本，可能产生少量费用。")
                    .clicked()
                {
                    self.models.text_check = Check::Queued;
                }
                let independent = self.models.independent_probe();
                let running = self.models.image_check.running()
                    || (!independent && self.models.stream_check.running());
                if ui
                    .add_enabled(!running, egui::Button::new(if independent { "重新检测图片" } else { "重新检测" }))
                    .on_hover_text(if independent {
                        "向问答模型发送合成测试图，可能产生费用。实时视频流需单独检测。"
                    } else {
                        "分别检测图片和 Realtime 连续帧。只发送合成测试图，可能产生费用。"
                    })
                    .clicked()
                {
                    self.models.queue_checks();
                }
            });
            let can_start = self.watch.has_picture() && !self.busy();
            ui.collapsing("定时看图  /  普通视觉模型", |ui| {
                ui.label("需支持图片输入。有新变化且方便说话时才自动对比，每小时最多 12 次。提问和升级换图另计。");
                ui.colored_label(
                    ACCENT,
                    "自动观察先在本机去重，按需发送 1–2 张完整窗口图。画面可能含聊天和角色名，可能持续计费。",
                );
                if !can_start {
                    ui.colored_label(MUTED, "先开始捕捉并核对预览。");
                }
                if ui
                    .add_enabled(can_start, egui::Button::new("同意并开始定时看图"))
                    .clicked()
                {
                    match self.model_settings() {
                        Ok((settings, http)) => self.start_online(settings, true, http),
                        Err(error) => self.notice = error.to_string(),
                    }
                }
            });
            if self.models.bound.as_ref().is_some_and(|p| p.insecure) {
                ui.colored_label(MUTED, "远程 HTTP 网关仅可附图问答，不能复用到实时推流。");
            }
            self.realtime_controls(ui);
        });
    }

    fn switch_controls(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("读取本机供应商");
            if ui.button("刷新配置").clicked() {
                self.discard_model_context();
                self.models.refresh();
                self.notice = "已重新读取 CC Switch。核对供应商后再接入。".into();
            }
        });
        let Some(selected) = self.models.profiles.get(self.models.selected) else {
            if let Some(error) = &self.models.error {
                ui.colored_label(ACCENT, error);
            }
            ui.colored_label(MUTED, "请在 CC Switch 中添加带 API Key、模型名和接口地址的 Codex 配置，再刷新。账号登录不能直接使用。");
            return;
        };
        let label = |p: &Profile| {
            format!(
                "{}  ·  {}{}",
                p.name,
                p.source(),
                if p.current { "  ·  当前" } else { "" }
            )
        };
        let before = self.models.selected;
        egui::ComboBox::from_id_salt("cc-provider")
            .width(ui.available_width().min(440.0))
            .truncate()
            .selected_text(label(selected))
            .show_ui(ui, |ui| {
                for (index, profile) in self.models.profiles.iter().enumerate() {
                    ui.selectable_value(&mut self.models.selected, index, label(profile));
                }
            });
        if self.models.selected != before {
            self.discard_model_context();
            self.notice = "已切换候选供应商。请核对地址并接入。".into();
        }
        let p = &self.models.profiles[self.models.selected];
        ui.colored_label(ACCENT, format!("{}  ·  {}", p.model, p.protocol()));
        ui.label(&p.endpoint);
        if self.models.bound.is_some() {
            let insecure = p.insecure;
            ui.horizontal(|ui| {
                ui.colored_label(
                    ACCENT,
                    if insecure {
                        "已接入 · 明文 HTTP"
                    } else {
                        "已接入 · 验证后记住此供应商"
                    },
                );
                if ui.button("解除接入").clicked() {
                    self.discard_model_context();
                    self.suspend_saved_chat();
                    self.notice = "已解除 CC Switch 接入，当前仅本地观察。".into();
                }
            });
            return;
        }
        if !p.current {
            ui.colored_label(MUTED, "可单独使用此配置，不会切换 CC Switch 当前供应商。");
        }
        if p.insecure {
            ui.colored_label(
                egui::Color32::from_rgb(255, 176, 123),
                "远程 HTTP 无加密。密钥、问题和发送的图片可能被截获。建议改用 HTTPS。",
            );
            ui.checkbox(
                &mut self.models.confirm_http,
                "仅本次允许向上方地址明文发送",
            );
        }
        ui.colored_label(
            MUTED,
            if self.models.provider.is_bailian() {
                "接入后用合成图自动检测图片问答，可能计费。百炼视频流需单独检测。"
            } else {
                "接入后用合成图自动检测图片和视频流，可能计费。提问时是否附图由上方开关控制。"
            },
        );
        if ui
            .add_enabled(
                !p.insecure || self.models.confirm_http,
                egui::Button::new("一键接入"),
            )
            .clicked()
        {
            match self.models.resolve(p) {
                Ok(_) => {
                    self.history.clear();
                    self.companion.revoke_model();
                    self.models.bound = Some(p.clone());
                    self.notice = format!(
                        "已接入 {} · {}。图片和视频流检测结果见「模型接入」。",
                        p.name, p.model
                    );
                    self.models.queue_checks();
                    self.stop_voice_input();
                    self.disable_control("模型接入已变化，请重新授权游戏操作。");
                }
                Err(error) => self.notice = error.to_string(),
            }
        }
    }

    fn finish_manual_edit(&mut self, focused: bool) {
        if matches!(self.models.image_check, Check::Editing) {
            // A voice-only model needs neither an image nor a video probe.
            // Explicit capability tests and independent stream edits still work.
            if self.models.chat_provider.is_bailian() || !self.auto_attach {
                self.models.image_check = Check::Idle;
                return;
            }
            let ready = !self.settings.model.trim().is_empty()
                && assistant::endpoint(&self.settings.endpoint).is_ok();
            if self.models.image_check.finish_edit(focused, ready)
                && !self.models.custom_realtime
                && !self.models.provider.is_bailian()
            {
                self.models.stream_check = Check::Queued;
            }
        }
    }

    // Closing the settings page also ends editing. Restored routes are not edits.
    pub(super) fn finish_hidden_model_edits(&mut self) {
        if !self.manual_models() || self.busy() || self.watch.live.is_some() {
            return;
        }
        self.finish_manual_edit(false);
        let config = &self.watch.settings;
        let ready = !self.separate_stream()
            || (!config.endpoint.trim().is_empty() && !config.model.trim().is_empty());
        self.models.stream_check.finish_edit(false, ready);
    }

    fn manual_controls(&mut self, ui: &mut egui::Ui) {
        let switched = self.models.chat_drafts.picker(
            ui,
            false,
            &mut self.models.chat_provider,
            &mut self.settings,
        );
        let provider = self.models.chat_provider;
        if provider.is_bailian() {
            bailian::hints(ui, provider, false);
            ui.colored_label(
                MUTED,
                "问答测试通过后自动加密保存。实时解说需另选服务商并填写密钥。",
            );
        } else {
            ui.colored_label(
                MUTED,
                "Chat Completions 可填基础地址，Responses 请填完整的 /responses 路径。",
            );
            ui.colored_label(MUTED, if self.auto_attach {
                "结束编辑后用合成图自动检测，可能计费。只需语音或文字问答时，可先关闭上方自动附图。"
            } else {
                "自动附图已关。填写后点「测试文字连接」，不会自动检测图片或视频。"
            });
        }
        let (changed, focused) = ui
            .push_id(("chat", provider.label()), |ui| {
                connection_fields(ui, &mut self.settings, false)
            })
            .inner;
        if provider.is_bailian()
            && !self.settings.endpoint.trim().is_empty()
            && !self.settings.model.trim().is_empty()
            && !self.settings.key.trim().is_empty()
            && let Err(error) = provider.validate_http(&self.settings)
        {
            ui.colored_label(ACCENT, error.to_string());
        }
        if switched || changed {
            self.stop_voice_input();
            self.companion.revoke_model();
            self.disable_control("模型设置已变化，请重新授权游戏操作。");
            self.history.clear();
            self.frozen = None;
            self.texture = None;
            self.models.reset_http_checks();
            self.models.image_check = if switched || provider.is_bailian() {
                Check::Idle
            } else {
                Check::Editing
            };
            if !self.models.provider.is_bailian() && !self.models.custom_realtime {
                self.models.stream_check = Check::Idle;
            }
        }
        self.finish_manual_edit(focused);
    }

    fn realtime_controls(&mut self, ui: &mut egui::Ui) {
        let insecure = self.models.bound.as_ref().is_some_and(|p| p.insecure);
        let heading = if insecure {
            "独立实时解说  /  Realtime"
        } else {
            "全双工视频解说  /  Realtime"
        };
        ui.collapsing(heading, |ui| {
            if self.models.stream_drafts.picker(ui, true, &mut self.models.provider, &mut self.watch.settings) {
                self.models.stream_check = Check::Idle;
            }
            let provider = self.models.provider;
            let ready = if provider.is_bailian() {
                ui.push_id(("realtime", provider.label()), |ui| self.bailian_controls(ui)).inner
            } else if self.manual_models() || self.models.custom_realtime || (self.cc_bound() && !insecure) {
                self.openai_controls(ui);
                !self.models.stream_check.running()
            } else {
                ui.colored_label(MUTED, "OpenAI 实时连接请先接入安全网关或选「手动填写」。也可在上方选择百炼，单独使用实时解说。");
                return;
            };
            ui.colored_label(
                ACCENT,
                "后台每秒最多采样 1 次，跳过相似画面。提问时可额外刷新。完整窗口可能含聊天、角色名，可能持续计费。",
            );
            if !self.watch.has_picture() {
                ui.colored_label(MUTED, "先开始捕捉，核对预览后再连接。");
            }
            if ui
                .add_enabled(
                    ready && self.watch.has_picture(),
                    egui::Button::new("同意并开始实时推流"),
                )
                .clicked()
            {
                match self.stream_settings() {
                    Ok(config) => self.start_online(config, false, false),
                    Err(error) => self.notice = error.to_string(),
                }
            }
        });
    }

    fn openai_controls(&mut self, ui: &mut egui::Ui) {
        if self.has_model()
            && !(self.manual_models() && self.models.chat_provider.is_bailian())
            && !self.models.bound.as_ref().is_some_and(|p| p.insecure)
            && ui
                .checkbox(&mut self.models.custom_realtime, "单独填写实时地址和密钥")
                .changed()
        {
            self.models.stream_check = Check::Idle;
        }
        if self.separate_stream() {
            ui.label("独立的实时连接。结束编辑后用合成图检测，可能计费。");
            let config = &mut self.watch.settings;
            let (changed, focused) = connection_fields(ui, config, true);
            if changed {
                self.models.stream_check = Check::Editing;
            }
            self.models.stream_check.finish_edit(
                focused,
                !config.endpoint.trim().is_empty() && !config.model.trim().is_empty(),
            );
            if !self.has_model() || self.models.independent_probe() {
                self.models
                    .stream_check
                    .show(ui, "视频流", "Realtime 连续帧");
                if ui
                    .add_enabled(
                        !self.models.stream_check.running(),
                        egui::Button::new("检测视频流"),
                    )
                    .clicked()
                {
                    self.models.stream_check = Check::Queued;
                }
            }
        } else {
            ui.label("使用同一网关和密钥，实时模型留空时沿用问答模型。");
            if let Some(endpoint) = cc_switch::realtime_endpoint(self.vision_destination().1) {
                ui.colored_label(ACCENT, endpoint);
            }
            let hint = self.vision_destination().0.to_owned();
            let model = ui.add(
                egui::TextEdit::singleline(&mut self.models.realtime_model)
                    .desired_width(265.0)
                    .hint_text(hint),
            );
            if model.changed() {
                self.models.stream_check = Check::Editing;
            }
            self.models
                .stream_check
                .finish_edit(model.has_focus(), true);
        }
    }
}

// Commit edits only when leaving the group. Never probe a partially typed key.
fn connection_fields(ui: &mut egui::Ui, config: &mut Settings, realtime: bool) -> (bool, bool) {
    let endpoint = ui.add(
        egui::TextEdit::singleline(&mut config.endpoint)
            .desired_width(f32::INFINITY)
            .margin(egui::Margin::symmetric(10, 8))
            .hint_text(if realtime {
                "endpoint · wss://主机/实时路径"
            } else {
                "endpoint · https://主机/接口路径"
            }),
    );
    if endpoint.changed() {
        config.key.clear();
    }
    let model = ui.add(
        egui::TextEdit::singleline(&mut config.model)
            .desired_width(f32::INFINITY)
            .margin(egui::Margin::symmetric(10, 8))
            .hint_text(if realtime {
                "model_name · 实时模型名"
            } else {
                "model_name · 问答模型名"
            }),
    );
    let key = ui.add(
        egui::TextEdit::singleline(&mut config.key)
            .password(true)
            .desired_width(f32::INFINITY)
            .margin(egui::Margin::symmetric(10, 8))
            .hint_text("api_key · 验证后在本机加密保存"),
    );
    (
        endpoint.changed() || model.changed() || key.changed(),
        endpoint.has_focus() || model.has_focus() || key.has_focus(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Context, Pos2, RawInput, Rect, epaint::Shape, vec2};
    use std::collections::HashMap;
    use std::sync::Arc;

    // Drive the actual model picker, without starting WGC or an external app.
    fn draw(app: &mut App, ctx: &Context, events: Vec<egui::Event>) -> HashMap<String, Pos2> {
        let output = ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(332., 1600.))),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.model_controls(ui));
            },
        );
        output
            .shapes
            .into_iter()
            .filter_map(|shape| {
                if let Shape::Text(t) = shape.shape {
                    let text = t.galley.text().to_owned();
                    assert!(!text.contains("hidden-test-key"));
                    Some((text, t.pos + t.galley.size() * 0.5))
                } else {
                    None
                }
            })
            .collect()
    }

    fn click(app: &mut App, ctx: &Context, label: &str) {
        let pos = draw(app, ctx, vec![])[label];
        for pressed in [true, false] {
            draw(
                app,
                ctx,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
    }

    #[test]
    fn standalone_bailian_picker_separates_billing_routes_and_never_auto_probes() -> Result<()> {
        let mut app = App::new();
        app.models = Models::new(false);
        let ctx = Context::default();
        ctx.style_mut(|style| style.animation_time = 0.0);
        click(&mut app, &ctx, "全双工视频解说  /  Realtime");
        assert!(!app.has_model());
        assert_eq!(app.models.provider, Provider::OpenAi);
        click(&mut app, &ctx, "OpenAI Realtime");
        click(&mut app, &ctx, "百炼 Token Plan");
        assert_eq!(app.models.provider, Provider::BailianTokenPlan);
        assert!(app.watch.settings.endpoint.is_empty() && app.watch.settings.key.is_empty());
        assert!(app.watch.settings.model.is_empty() && app.stream_settings().is_err());
        app.watch.settings = Settings {
            endpoint: Provider::BailianTokenPlan.endpoint_hint().into(),
            model: "custom-realtime".into(),
            key: "sk-sp-hidden-test-key".into(),
        };
        let labels = draw(&mut app, &ctx, vec![]);
        assert!(labels.contains_key("检测百炼视频流"));
        app.finish_hidden_model_edits();
        assert!(matches!(app.models.stream_check, Check::Idle));
        assert_eq!(app.stream_settings()?.model, "custom-realtime");
        click(&mut app, &ctx, "检测百炼视频流");
        assert!(matches!(app.models.stream_check, Check::Queued));
        // Never poll the queue. A provider change must invalidate it.
        click(&mut app, &ctx, "百炼 Token Plan");
        click(&mut app, &ctx, "百炼按量计费");
        assert_eq!(app.models.provider, Provider::BailianPayAsYouGo);
        assert!(matches!(app.models.stream_check, Check::Idle));
        assert!(app.watch.settings.endpoint.is_empty() && app.watch.settings.key.is_empty());
        assert!(app.watch.settings.model.is_empty());
        app.watch.settings.endpoint = "wss://example.invalid/realtime".into();
        app.watch.settings.key = "sk-hidden-test-key".into();
        app.watch.settings.model = "another-model".into();
        assert_eq!(app.stream_settings()?.model, "another-model");
        click(&mut app, &ctx, "百炼按量计费");
        click(&mut app, &ctx, "百炼 Token Plan");
        assert_eq!(app.watch.settings.model, "custom-realtime");
        assert!(app.watch.settings.key.is_empty());
        assert!(app.watch.live.is_none() && !app.watch.bailian());
        Ok(())
    }

    #[test]
    fn manual_bailian_chat_never_supplies_a_realtime_key() -> Result<()> {
        let mut app = App::new();
        app.models = Models::new(true);
        app.settings = Settings {
            endpoint: "https://example.invalid/v1".into(),
            model: "chat".into(),
            key: "hidden-test-key".into(),
        };
        let ctx = Context::default();
        ctx.style_mut(|style| style.animation_time = 0.0);
        click(&mut app, &ctx, "OpenAI 兼容");
        click(&mut app, &ctx, "百炼按量计费");
        assert!(app.settings.endpoint.is_empty() && app.settings.key.is_empty());
        app.settings = Settings {
            endpoint: "https://dashscope.aliyuncs.com/compatible-mode/v1".into(),
            model: "qwen3.8-plus".into(),
            key: "sk-hidden-test-key".into(),
        };
        app.finish_hidden_model_edits();
        let labels = draw(&mut app, &ctx, vec![]);
        assert!(labels.contains_key("重新检测图片") && !labels.contains_key("保存地址和模型"));
        assert!(!app.models.image_check.running() && !app.models.stream_check.running());
        assert_eq!(app.model_settings()?.0.key, "sk-hidden-test-key");
        assert!(app.stream_settings()?.key.is_empty());
        assert_eq!(
            app.stream_settings()?.endpoint,
            "wss://api.openai.com/v1/realtime"
        );
        app.settings.key = "sk-sp-hidden-test-key".into();
        assert!(app.model_settings().is_err());
        click(&mut app, &ctx, "百炼按量计费");
        click(&mut app, &ctx, "OpenAI 兼容");
        assert_eq!(app.settings.model, "chat");
        assert!(app.settings.key.is_empty());
        assert!(!app.models.image_check.running() && !app.models.stream_check.running());
        Ok(())
    }

    #[test]
    fn plaintext_consent_is_local_to_the_selected_profile_and_session() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("xideng-picker-{}", std::process::id()));
        std::fs::create_dir(&dir)?;
        let file = dir.join("cc-switch.db");
        let db = rusqlite::Connection::open(&file)?;
        db.execute_batch(
            "CREATE TABLE providers (app_type, id, name, settings_config, meta, is_current);",
        )?;
        let config = serde_json::json!({
            "auth": {"OPENAI_API_KEY":"hidden-test-key"},
            "config": "model='example-model'\nmodel_provider='bridge'\n[model_providers.bridge]\nbase_url='http://example.invalid:8000/openai/v1'\nwire_api='responses'"
        });
        db.execute(
            "INSERT INTO providers VALUES ('codex','demo','Fixture',?1,'{}',0)",
            [config.to_string()],
        )?;
        drop(db);
        let mut app = App::new();
        app.settings = Settings::default();
        app.models.directory = Some(dir.clone());
        app.models.source = Source::Switch;
        app.models.refresh();
        let ctx = Context::default();
        super::super::theme(&ctx);
        let labels = draw(&mut app, &ctx, vec![]);
        assert!(labels.contains_key("example-model  ·  Responses"));
        assert!(labels.contains_key("http://example.invalid:8000/openai/v1/responses"));
        click(&mut app, &ctx, "一键接入");
        assert!(!app.has_model());
        assert!(!app.models.image_check.running() && !app.models.stream_check.running());
        let consent = "仅本次允许向上方地址明文发送";
        click(&mut app, &ctx, consent);
        assert!(app.models.confirm_http && !app.has_model());
        click(&mut app, &ctx, "一键接入");
        assert!(app.cc_bound());
        assert!(app.models.image_check.running() && app.models.stream_check.running());
        let (chosen, approved) = app.model_settings()?;
        assert!(approved);
        assert_eq!(chosen.key, "hidden-test-key");
        assert!(app.settings.key.is_empty() && app.settings.endpoint.is_empty());
        assert!(app.watch.live.is_none());
        let labels = draw(&mut app, &ctx, vec![]);
        assert!(labels.contains_key("测试文字连接"));
        assert!(!labels.contains_key("全双工视频解说  /  Realtime"));
        // No request to the simulated remote HTTP gateway. Exercise the
        // transport restriction separately from the queued image probe.
        app.models.image_check = Check::Idle;
        app.poll_capabilities(&ctx);
        assert!(matches!(app.models.stream_check, Check::Unavailable));
        assert!(!app.image_unsupported());
        click(&mut app, &ctx, "解除接入");
        assert!(!app.has_model() && !app.models.confirm_http);
        assert!(matches!(app.models.stream_check, Check::Idle));
        click(&mut app, &ctx, consent);
        click(&mut app, &ctx, "刷新配置");
        assert!(!app.has_model() && !app.models.confirm_http);
        click(&mut app, &ctx, consent);
        click(&mut app, &ctx, "一键接入");
        assert!(app.cc_bound());
        app.models.provider = Provider::BailianPayAsYouGo;
        app.watch.settings = Settings {
            endpoint: "wss://example.invalid/independent".into(),
            model: "independent-realtime".into(),
            key: "sk-hidden-test-key".into(),
        };
        app.models.stream_check = Check::Idle;
        app.models.queue_checks();
        assert!(app.models.image_check.running() && !app.models.stream_check.running());
        assert_eq!(app.stream_settings()?.key, "sk-hidden-test-key");
        assert_eq!(app.model_settings()?.0.key, "hidden-test-key");
        click(&mut app, &ctx, "仅本地");
        assert!(!app.has_model() && !app.models.confirm_http && app.models.bound.is_none());
        std::fs::remove_file(file)?;
        std::fs::remove_dir(dir)?;
        Ok(())
    }

    #[test]
    fn voice_only_manual_model_does_not_queue_automatic_media_probes() {
        let mut app = App::new();
        app.models = Models::new(true);
        app.auto_attach = false;
        app.settings.endpoint = "http://127.0.0.1:1234/v1".into();
        app.settings.model = "local-chat".into();
        app.finish_hidden_model_edits();
        assert_eq!(app.voice_chat_model_status(), "已配置");
        assert!(matches!(app.models.image_check, Check::Idle));
        assert!(matches!(app.models.stream_check, Check::Idle));
        assert!(matches!(app.models.text_check, Check::Idle));
        app.models.queue_checks();
        assert!(matches!(app.models.image_check, Check::Queued));
        assert!(matches!(app.models.stream_check, Check::Queued));
    }

    #[test]
    fn saved_model_is_checked_once_even_if_settings_are_not_opened() {
        let mut app = App::new();
        app.models = Models::new(true);
        app.settings = Settings {
            endpoint: "https://example.invalid/v1".into(),
            model: "demo".into(),
            key: String::new(),
        };
        let ctx = Context::default();
        let _ = ctx.run(RawInput::default(), |ctx| app.render(ctx));
        assert!(matches!(app.models.image_check, Check::Queued));
        assert!(matches!(app.models.stream_check, Check::Queued));
        app.models.image_check = Check::Verified;
        app.models.stream_check = Check::Verified;
        let _ = ctx.run(RawInput::default(), |ctx| app.render(ctx));
        assert!(matches!(app.models.image_check, Check::Verified));
        assert!(matches!(app.models.stream_check, Check::Verified));
    }

    #[test]
    fn manual_realtime_uses_current_model_or_its_own_credentials() -> Result<()> {
        let mut app = App::new();
        app.models = Models::new(true);
        app.settings = Settings {
            endpoint: "https://example.invalid/gateway/v1/responses".into(),
            model: "chat-model".into(),
            key: "hidden-test-key".into(),
        };
        let ctx = Context::default();
        draw(&mut app, &ctx, vec![]);
        assert!(app.models.image_check.running() && app.models.stream_check.running());
        let shared = app.stream_settings()?;
        assert_eq!(shared.endpoint, "wss://example.invalid/gateway/v1/realtime");
        assert_eq!(shared.model, "chat-model");
        assert_eq!(shared.key, app.settings.key);
        app.models.realtime_model = "other-model".into();
        assert_eq!(app.stream_settings()?.model, "other-model");
        app.models.custom_realtime = true;
        app.watch.settings.endpoint = "wss://alternate.invalid/v1/realtime".into();
        assert!(app.stream_settings()?.key.is_empty());
        app.watch.settings.key = "separate".into();
        assert_eq!(app.stream_settings()?.key, "separate");
        assert_eq!(app.model_settings()?.0.key, "hidden-test-key");
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn detection_is_once_per_connection_and_does_not_block_questions() {
        use axum::{
            Json, Router,
            http::StatusCode,
            routing::{get, post},
        };
        use serde_json::{Value, json};
        use std::{
            sync::mpsc,
            time::{Duration, Instant},
        };
        let (tx, rx) = mpsc::channel();
        let stream = tx.clone();
        let api = Router::new()
            .route(
                "/v1/responses",
                post(move |Json(body): Json<Value>| async move {
                    assert_eq!(body["model"], "current");
                    assert_eq!(body["input"].as_array().unwrap().len(), 1);
                    assert_eq!(body["input"][0]["content"][1]["type"], "input_image");
                    assert!(!body.to_string().contains("私密消息"));
                    tx.send("image").unwrap();
                    (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error":{"code":"unsupported_image_input"}})),
                    )
                }),
            )
            .route(
                "/v1/realtime",
                get(move || async move {
                    stream.send("stream").unwrap();
                    StatusCode::UNAUTHORIZED
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut app = App::new();
        app.models = Models::new(true);
        app.settings = Settings {
            endpoint: format!("http://{}/v1/responses", listener.local_addr().unwrap()),
            model: "current".into(),
            key: String::new(),
        };
        app.history.push(super::super::Turn {
            question: "私密消息".into(),
            answer: "历史".into(),
        });
        let server = tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
        let ctx = Context::default();
        for pass in 0..2 {
            if pass == 1 {
                click(&mut app, &ctx, "重新检测");
            }
            let start = Instant::now();
            loop {
                draw(&mut app, &ctx, vec![]);
                app.poll_capabilities(&ctx);
                assert!(!app.busy() && app.watch.live.is_none() && app.captions.is_empty());
                if !app.models.image_check.running() && !app.models.stream_check.running() {
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(5));
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(app.image_unsupported());
            assert!(matches!(app.models.stream_check, Check::Unknown(_)));
            let mut calls = rx.try_iter().collect::<Vec<_>>();
            calls.sort();
            assert_eq!(calls, ["image", "stream"]);
        }
        let (late, old) = mpsc::channel();
        let active = Arc::new(());
        let scope = Arc::downgrade(&active);
        app.models.image_check = Check::Running {
            rx: old,
            _active: active,
        };
        app.discard_model_context();
        assert!(scope.upgrade().is_none());
        assert!(late.send(Ok(())).is_err());
        assert!(matches!(app.models.image_check, Check::Idle));
        server.abort();
    }
}
