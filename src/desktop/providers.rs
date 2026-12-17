use super::{ACCENT, App, Event, MUTED, Mood, Settings, assistant, egui, save_settings};
use anyhow::{Context, Result, ensure};
use azeroth_companion::cc_switch::{self, Profile};
use std::{path::PathBuf, thread};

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
        };
        if cfg!(test) {
            models.directory = None;
        } else {
            models.refresh();
        }
        models.source = if manual {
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
        self.realtime_model = "gpt-realtime".into();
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
    pub(super) fn model_status(&self, ui: &mut egui::Ui) {
        if let Some(p) = &self.models.bound {
            let transport = if p.insecure { "  ·  明文 HTTP" } else { "" };
            ui.colored_label(
                ACCENT,
                format!("问答  ·  {}  /  {}{transport}", p.name, p.model),
            );
        } else if self.has_model() {
            ui.colored_label(ACCENT, format!("问答  ·  {}", self.settings.model));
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

    // Do not copy CC Switch keys into editable text boxes or persisted settings.
    pub(super) fn model_settings(&self) -> Result<(Settings, bool)> {
        if self.models.source == Source::Manual {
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

    fn discard_model_context(&mut self) {
        self.history.clear();
        self.frozen = None;
        self.texture = None;
        self.models.reset();
    }

    fn test_model(&mut self, context: egui::Context) {
        let (settings, allow_http) = match self.model_settings() {
            Ok(config) => config,
            Err(error) => {
                self.notice = error.to_string();
                return;
            }
        };
        self.stop_speech();
        self.request_id += 1;
        let id = self.request_id;
        self.mood = Mood::Thinking;
        self.notice = "正在测试文字问答。测试不含画面和对话历史。".into();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = assistant::ask_with_transport(
                &settings,
                "连接测试，请只回复“收到”。",
                None,
                &[],
                None,
                allow_http,
            )
            .map(|_| ());
            let _ = tx.send(Event::Tested(id, result));
            context.request_repaint();
        });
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
                self.notice = "已切换问答来源，不会向新模型转发之前的对话。".into();
            }
            match self.models.source {
                Source::Local => {
                    ui.colored_label(MUTED, "使用本机识别和游戏词表。");
                }
                Source::Switch => self.switch_controls(ui),
                Source::Manual => self.manual_controls(ui),
            }
            if !self.has_model() {
                return;
            }
            if ui
                .button("测试文字连接")
                .on_hover_text("只发送一条测试文本，可能产生少量费用。")
                .clicked()
            {
                self.test_model(ui.ctx().clone());
            }
            let can_start = self.watch.has_picture() && !self.busy();
            ui.collapsing("定时看图  /  普通视觉模型", |ui| {
                ui.label("需支持图片输入。画面有变化时约每 10 秒对比一次，提问时立即看图。");
                ui.colored_label(
                    ACCENT,
                    "每次最多发送两张完整窗口图，可能含聊天和角色名，可能持续计费。",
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
            if let Some(profile) = self.models.bound.as_ref() {
                if let Some(endpoint) = profile.realtime_endpoint() {
                    ui.collapsing("全双工视频解说  /  Realtime", |ui| {
                        ui.label("仅当该网关提供 Realtime 图像输入时可用。沿用同一供应商密钥。");
                        ui.colored_label(ACCENT, &endpoint);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.models.realtime_model)
                                .desired_width(265.0)
                                .hint_text("实时模型名称"),
                        );
                        ui.colored_label(
                            ACCENT,
                            "将持续发送完整窗口，含聊天和角色名，最多约每秒 1 帧，可能持续计费。",
                        );
                        if !can_start {
                            ui.colored_label(MUTED, "先开始捕捉并核对预览。");
                        }
                        if ui
                            .add_enabled(can_start, egui::Button::new("同意并开始实时推流"))
                            .clicked()
                        {
                            match self.model_settings() {
                                Ok((mut config, _)) => {
                                    config.endpoint = endpoint;
                                    config.model = self.models.realtime_model.clone();
                                    self.start_online(config, false, false);
                                }
                                Err(error) => self.notice = error.to_string(),
                            }
                        }
                    });
                } else {
                    ui.colored_label(
                        MUTED,
                        "远程 HTTP 仅支持问答和定时看图。全双工需要安全的 Realtime 地址。",
                    );
                }
            }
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
            .width(278.0)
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
                        "已接入 · 仅本次"
                    },
                );
                if ui.button("解除接入").clicked() {
                    self.discard_model_context();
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
                    self.models.bound = Some(p.clone());
                    self.notice = format!(
                        "已接入 {} · {}。尚未联网，可测试文字连接或开始看图。",
                        p.name, p.model
                    );
                }
                Err(error) => self.notice = error.to_string(),
            }
        }
    }

    fn manual_controls(&mut self, ui: &mut egui::Ui) {
        ui.colored_label(
            MUTED,
            "Chat Completions 可填基础地址，Responses 请填完整的 /responses 路径。",
        );
        if ui
            .add(
                egui::TextEdit::singleline(&mut self.settings.endpoint)
                    .desired_width(275.0)
                    .hint_text("接口地址，例如 https://host/v1"),
            )
            .changed()
        {
            self.settings.key.clear();
            self.discard_model_context();
        }
        if ui
            .add(
                egui::TextEdit::singleline(&mut self.settings.model)
                    .desired_width(275.0)
                    .hint_text("模型名称"),
            )
            .changed()
        {
            self.history.clear();
        }
        if ui
            .add(
                egui::TextEdit::singleline(&mut self.settings.key)
                    .password(true)
                    .desired_width(275.0)
                    .hint_text("API Key（仅本次运行）"),
            )
            .changed()
        {
            self.history.clear();
        }
        if ui.button("保存地址和模型").clicked() {
            self.notice = match save_settings(&self.settings) {
                Ok(()) => "地址和模型已保存，密钥不落盘。".into(),
                Err(error) => error.to_string(),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Context, Pos2, RawInput, Rect, epaint::Shape, vec2};
    use std::collections::HashMap;

    // Drive the actual model picker, without starting WGC or an external app.
    fn draw(app: &mut App, ctx: &Context, events: Vec<egui::Event>) -> HashMap<String, Pos2> {
        let output = ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(332., 800.))),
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
        let consent = "仅本次允许向上方地址明文发送";
        click(&mut app, &ctx, consent);
        assert!(app.models.confirm_http && !app.has_model());
        click(&mut app, &ctx, "一键接入");
        assert!(app.cc_bound());
        let (chosen, approved) = app.model_settings()?;
        assert!(approved);
        assert_eq!(chosen.key, "hidden-test-key");
        assert!(app.settings.key.is_empty() && app.settings.endpoint.is_empty());
        assert!(app.watch.live.is_none());
        let labels = draw(&mut app, &ctx, vec![]);
        assert!(labels.contains_key("测试文字连接"));
        assert!(!labels.contains_key("全双工视频解说  /  Realtime"));
        click(&mut app, &ctx, "解除接入");
        assert!(!app.has_model() && !app.models.confirm_http);
        click(&mut app, &ctx, consent);
        click(&mut app, &ctx, "刷新配置");
        assert!(!app.has_model() && !app.models.confirm_http);
        click(&mut app, &ctx, consent);
        click(&mut app, &ctx, "一键接入");
        assert!(app.cc_bound());
        click(&mut app, &ctx, "仅本地");
        assert!(!app.has_model() && !app.models.confirm_http && app.models.bound.is_none());
        std::fs::remove_file(file)?;
        std::fs::remove_dir(dir)?;
        Ok(())
    }
}
