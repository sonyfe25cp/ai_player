use super::*;
use crate::desktop::{Options, Skin, versioned, voice};

#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub(in crate::desktop) enum SettingsTab {
    #[default]
    Models,
    Input,
    Voice,
    Capture,
    Control,
    Skills,
    Knowledge,
    Appearance,
}

impl SettingsTab {
    const ALL: [Self; 8] = [
        Self::Models,
        Self::Input,
        Self::Voice,
        Self::Capture,
        Self::Control,
        Self::Skills,
        Self::Knowledge,
        Self::Appearance,
    ];

    fn label(self) -> (&'static str, &'static str) {
        match self {
            Self::Models => ("\u{e968}", "模型接入"),
            Self::Input => ("\u{e720}", "语音输入"),
            Self::Voice => ("\u{e767}", "语音播报"),
            Self::Capture => ("\u{e7f4}", "游戏画面"),
            Self::Control => ("\u{e765}", "游戏操作"),
            Self::Skills => ("\u{e8a5}", "Skill 管理"),
            Self::Knowledge => ("\u{e8f1}", "知识与记忆"),
            Self::Appearance => ("\u{e790}", "外观与浮窗"),
        }
    }
}

impl App {
    pub(super) fn settings_page(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("settings-nav")
            .exact_width((ctx.content_rect().width() * 0.23).clamp(194., 254.))
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(SIDEBAR)
                    .inner_margin(Margin::symmetric(16, 22)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add_space(10.);
                    ui.label(RichText::new("设置").size(22.).strong());
                });
                ui.add_space(10.);
                ui.spacing_mut().item_spacing.y = 5.;
                for tab in SettingsTab::ALL {
                    let selected = self.settings_tab == tab;
                    let (glyph, name) = tab.label();
                    let color = if selected { ACCENT } else { MUTED };
                    let btn = Button::selectable(
                        selected,
                        (
                            icon(glyph, color),
                            RichText::new(name).color(if selected { ACCENT } else { TEXT }),
                            egui::Atom::grow(),
                        ),
                    )
                    .min_size(vec2(ui.available_width(), 40.))
                    .corner_radius(9);
                    if ui.add(btn).clicked() {
                        self.settings_tab = tab;
                    }
                }
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    ui.label(
                        RichText::new(versioned("溪灯 · 预览版"))
                            .color(MUTED)
                            .size(12.),
                    );
                });
            });
        let pad = ((ctx.available_rect().width() - 800.) / 2.).clamp(22., 120.) as i8;
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(BACKGROUND)
                    .inner_margin(Margin::symmetric(pad, 22)),
            )
            .show(ctx, |ui| {
                let tab = self.settings_tab;
                ui.horizontal(|ui| {
                    ui.label(RichText::new(tab.label().1).size(22.).strong());
                    if self.session.is_some() {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("停止捕捉").clicked() {
                                self.stop_capture();
                            }
                            ui.colored_label(MINT, "正在捕捉");
                        });
                    }
                });
                if tab != SettingsTab::Skills {
                    self.notice_line(ui);
                }
                ui.add_space(6.);
                ui.spacing_mut().item_spacing.y = 14.;
                egui::ScrollArea::vertical()
                    .id_salt(("preferences", tab))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.push_id(tab, |ui| self.tab_content(ui));
                    });
            });
    }

    fn tab_content(&mut self, ui: &mut Ui) {
        let stopped = self.session.is_none();
        match self.settings_tab {
            SettingsTab::Models => {
                let before = (self.auto_attach, self.local_model_preferences());
                section(ui, "模型状态", |ui| {
                    self.model_overview(ui);
                    ui.separator();
                    ui.add_enabled(
                        self.watch.live.is_none(),
                        egui::Checkbox::new(&mut self.auto_attach, "提问时自动附带当前画面"),
                    );
                    ui.colored_label(
                        MUTED,
                        if self.watch.live.is_some() {
                            "在线解说期间沿用正在发送的画面。停止后恢复此设置。"
                        } else if self.auto_attach {
                            "使用支持图片的模型提问时，会附上游戏全景和局部；语音优先使用说完附近的有效帧。可能包含聊天和角色名。"
                        } else {
                            "提问不会自动附图。你仍可在对话页预览画面，确认后随本次问题发送。"
                        },
                    );
                });
                section(
                    ui,
                    if self.watch.live.is_some() {
                        "当前在线解说"
                    } else {
                        "模型配置"
                    },
                    |ui| self.model_preferences(ui),
                );
                if self.auto_attach != before.0 {
                    self.discard_voice_anchor();
                }
                if (self.auto_attach, self.local_model_preferences()) != before {
                    self.save_model_preferences();
                }
                if !self.network.is_empty() || self.first_audio.is_some() {
                    section(ui, "连接详情", |ui| {
                        if let Some(elapsed) = self.first_audio {
                            ui.colored_label(ACCENT, format!("说完到首音 {:.2} 秒", elapsed.as_secs_f32()))
                                .on_hover_text("从最后一个有声片段结束到播放设备开始消耗首段有效语音，包含停顿检测、转写、推理和合成。");
                        }
                        for line in &self.network {
                            ui.label(line);
                        }
                    });
                }
            }
            SettingsTab::Input => {
                section(ui, "麦克风与转写", |ui| self.input_controls(ui));
                section(ui, "语音延迟（近 96 次 · 本机统计）", |ui| {
                    for (name, summary) in [
                        ("说完到最终转写", self.voice_timing.transcript.summary()),
                        ("说完到实际首音", self.voice_timing.first_audio.summary()),
                    ] {
                        match (summary.p50_ms, summary.p95_ms) {
                            (Some(p50), Some(p95)) => ui.label(format!(
                                "{name} · {} 次 / P50 {p50} ms / P95 {p95} ms",
                                summary.samples
                            )),
                            _ => ui.label(format!("{name} · 暂无样本")),
                        };
                    }
                    ui.colored_label(MUTED, "转写含停顿检测与 UI 接收；首音仅记录真实播放回调，不把文字草稿当成音频。只统计耗时，不保存录音。");
                });
                section(ui, "快捷键", |ui| self.hotkey_controls(ui));
            }
            SettingsTab::Voice => {
                section(ui, "声音与试听", |ui| self.voice_controls(ui));
                section(ui, "主动播报", |ui| self.read_aloud_preference(ui));
            }
            SettingsTab::Capture => self.capture_settings(ui, stopped),
            SettingsTab::Control => {
                if self.options.game == azeroth_companion::model::GAME {
                    section(ui, "操作授权", |ui| self.game_controls(ui));
                    self.key_controls(ui);
                } else {
                    ui.colored_label(MUTED, "当前游戏仅支持观察和问答。");
                }
            }
            SettingsTab::Skills => self.skill_controls(ui),
            SettingsTab::Knowledge => self.agent_controls(ui, stopped),
            SettingsTab::Appearance => {
                section(ui, "旅伴形象", |ui| {
                    ui.horizontal(|ui| {
                        avatar::draw(ui, 72., self.skin, self.mood);
                        for skin in [Skin::Lantern, Skin::Glacier] {
                            ui.selectable_value(&mut self.skin, skin, skin.name());
                        }
                    });
                });
                section(ui, "桌面浮窗", |ui| {
                    ui.checkbox(&mut self.overlay, "显示桌面浮窗（鼠标穿透）");
                    if self.overlay {
                        ui.horizontal(|ui| {
                            ui.label("浮窗位置");
                            for (value, prefix) in
                                self.overlay_position.iter_mut().zip(["X ", "Y "])
                            {
                                ui.add(egui::DragValue::new(value).speed(5).prefix(prefix));
                            }
                        });
                    }
                });
            }
        }
    }

    fn capture_settings(&mut self, ui: &mut Ui, stopped: bool) {
        section(ui, "本地观察", |ui| {
            self.capture_preferences(ui);
            ui.checkbox(&mut self.proactive, "主动聊地点故事（不播战斗指令）");
        });
        section(ui, "识别与布局", |ui| {
            if !stopped {
                ui.colored_label(MUTED, "停止捕捉后可调整识别语言和画面区域。");
            }
            ui.add_enabled_ui(stopped, |ui| {
                ui.horizontal(|ui| {
                    ui.label("目标框位置");
                    for (label, preset) in [
                        ("右下方", Options::game_layout()),
                        ("左上方", Options::default()),
                    ] {
                        if ui
                            .selectable_label(self.options.target == preset.target, label)
                            .clicked()
                        {
                            self.set_regions(preset);
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("游戏语言");
                    ui.selectable_value(&mut self.options.language, "zh-Hans", "简体中文");
                    ui.selectable_value(&mut self.options.language, "en-US", "English");
                });
                ui.checkbox(
                    &mut self.options.server,
                    "使用本机识别服务（发送 OCR 文本）",
                );
                ui.collapsing("采集语言与区域校准", |ui| {
                    ui.colored_label(MUTED, "位置和尺寸均为相对于游戏窗口的比例。");
                    egui::Grid::new("regions")
                        .spacing(vec2(12., 8.))
                        .show(ui, |ui| {
                            for title in ["画面区域", "X", "Y", "宽", "高"] {
                                ui.colored_label(MUTED, title);
                            }
                            ui.end_row();
                            for (label, region) in [
                                ("玩家头像与姓名", &mut self.options.player),
                                ("底部技能栏", &mut self.options.action_bar),
                                ("小地图", &mut self.options.minimap),
                                ("任务追踪", &mut self.options.tracker),
                                ("地图任务日志", &mut self.options.journal),
                                ("目标", &mut self.options.target),
                            ] {
                                ui.label(label);
                                for value in region {
                                    ui.add(
                                        egui::DragValue::new(value)
                                            .range(0.0..=1.0)
                                            .speed(0.001)
                                            .max_decimals(3),
                                    );
                                }
                                ui.end_row();
                            }
                        });
                    if ui.button("恢复右下方布局").clicked() {
                        self.set_regions(Options::game_layout());
                    }
                });
            });
        });
        if let Some(frame_info) = self.watch.frame_info() {
            section(ui, "识别详情", |ui| {
                ui.colored_label(MUTED, frame_info);
                if let Some(session) = &self.session {
                    let (stats, age) = session.capture_metrics();
                    ui.label(format!(
                        "本次捕捉：发布 {} 帧 · 拒绝 {} · 尺寸变更 {} · 会话失效 {}",
                        stats.published,
                        stats.rejected,
                        stats.geometry_changes,
                        stats.invalidations
                    ));
                    if let (Some(p50), Some(p95)) =
                        (stats.recognition_p50_ms, stats.recognition_p95_ms)
                    {
                        ui.colored_label(
                            MUTED,
                            format!(
                                "采集→识别：P50 {p50} ms / P95 {p95} ms（最近 {} 次）",
                                stats.recognition_samples
                            ),
                        );
                    }
                    if let Some(age) = age {
                        ui.colored_label(MUTED, format!("最新帧年龄：{} ms", age.as_millis()));
                    }
                }
                if let Some(snapshot) =
                    super::super::current_snapshot(self.session.as_ref(), self.snapshot.as_deref())
                {
                    ui.label(if snapshot.server {
                        "识别服务（本机复核）"
                    } else {
                        "本地识别"
                    });
                    ui.collapsing("检查本机 OCR 文本", |ui| {
                        for (label, text) in [
                            ("小地图", &snapshot.observation.minimap),
                            ("任务追踪", &snapshot.observation.tracker),
                            ("目标", &snapshot.observation.target),
                        ] {
                            ui.colored_label(ACCENT, label);
                            ui.label(if text.is_empty() {
                                "未读到文字"
                            } else {
                                text
                            });
                        }
                    });
                }
            });
        }
    }

    fn set_regions(&mut self, preset: Options) {
        self.options = Options {
            game: self.options.game.clone(),
            language: self.options.language,
            server: self.options.server,
            ..preset
        };
    }

    fn hotkey_controls(&mut self, ui: &mut Ui) {
        let mut enabled = self.hotkey.is_some();
        if ui
            .checkbox(&mut enabled, "全局语音唤起   Ctrl+Alt+F8")
            .changed()
        {
            if enabled {
                self.hotkey = match voice::Hotkey::start(self.hot_tx.clone(), ui.ctx().clone()) {
                    Ok(hotkey) => Some(hotkey),
                    Err(_) => {
                        self.notice = "无法注册快捷键，可能被其他程序占用。".into();
                        None
                    }
                };
            } else {
                self.hotkey = None;
                let _ = self.hot_rx.try_recv();
            }
        }
    }
}
