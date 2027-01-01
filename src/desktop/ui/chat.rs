use super::*;
use crate::desktop::{Session, question_images};
use azeroth_companion::model::Kind;
use egui::{Label, ScrollArea, TextEdit};
use std::time::Instant;

impl App {
    pub(super) fn chat_page(&mut self, ctx: &egui::Context) {
        let width = ctx.content_rect().width();
        let pad = if width < 940. { 16 } else { 22 };
        egui::SidePanel::left("game-view")
            .resizable(false)
            .exact_width((width * 0.315).clamp(264., 392.))
            .frame(
                Frame::new()
                    .inner_margin(Margin::symmetric(pad, 18))
                    .fill(SIDEBAR),
            )
            .show(ctx, |ui| {
                ScrollArea::vertical()
                    .id_salt("game-scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.game_view(ui));
            });

        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(BACKGROUND)
                    .inner_margin(Margin::symmetric(pad, 18)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    heading(ui, "\u{e8f2}", "对话");
                    ui.add_space(3.);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.menu_button(icon("\u{e712}", MUTED), |ui| {
                            if !self.notice.is_empty() {
                                ui.set_max_width(350.);
                                ui.add(Label::new(RichText::new(&self.notice).color(MUTED)).wrap());
                                ui.separator();
                            }
                            if ui
                                .add_enabled(
                                    !self.busy() && self.watch.live.is_none(),
                                    Button::new("清空对话"),
                                )
                                .clicked()
                            {
                                self.clear_companion_conversation();
                                self.notice.clear();
                                ui.close();
                            }
                        })
                        .response
                        .on_hover_text("对话选项");
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            let label = RichText::new(self.model_status()).size(13.).color(MUTED);
                            if ui
                                .add(Label::new(label).truncate().sense(egui::Sense::click()))
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text("打开模型接入设置")
                                .clicked()
                            {
                                self.settings_tab = SettingsTab::Models;
                                self.settings_open = true;
                            }
                        });
                    });
                });
                egui::TopBottomPanel::bottom("composer")
                    .frame(Frame::new().inner_margin(Margin {
                        top: 12,
                        ..Default::default()
                    }))
                    .show_separator_line(false)
                    .show_inside(ui, |ui| self.composer(ui));
                ui.separator();
                ScrollArea::vertical()
                    .id_salt("messages")
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.messages(ui));
            });
    }

    fn game_view(&mut self, ui: &mut Ui) {
        let stopped = self.session.is_none();
        ui.horizontal(|ui| {
            heading(ui, "\u{e7f4}", "游戏实况");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (label, color) = if self.capture_error.is_some() {
                    ("捕捉异常", ALERT)
                } else if stopped {
                    ("未捕捉", MUTED)
                } else if self.watch.has_picture() {
                    ("捕捉中", MINT)
                } else {
                    ("连接中", ACCENT)
                };
                status(ui, label, color);
            });
        });
        ui.add_space(3.);
        scene::preview(ui, &mut self.watch);
        ui.add_space(2.);
        if stopped {
            ui.horizontal(|ui| {
                let width = ui.available_width() - 38. - ui.spacing().item_spacing.x;
                ui.allocate_ui(vec2(width, 32.), |ui| {
                    ui.set_width(width);
                    let name = self
                        .selection
                        .as_ref()
                        .map_or("选择游戏窗口", |c| c.title.as_str());
                    egui::ComboBox::from_id_salt("target-window")
                        .truncate()
                        .width(width)
                        .selected_text(name)
                        .show_ui(ui, |ui| {
                            ui.set_max_width(420.);
                            if self.windows.is_empty() {
                                ui.colored_label(MUTED, "没有可用窗口，请打开游戏后刷新。");
                            }
                            for choice in &self.windows {
                                ui.selectable_value(
                                    &mut self.selection,
                                    Some(choice.clone()),
                                    &choice.title,
                                );
                            }
                        });
                });
                if ui
                    .add(Button::new(icon("\u{e72c}", TEXT)).min_size(vec2(38., 32.)))
                    .on_hover_text("刷新窗口")
                    .clicked()
                {
                    self.refresh();
                }
            });
            if ui
                .add_enabled(
                    self.selection.is_some(),
                    primary("\u{e768}", "开始捕捉", ui.available_width()),
                )
                .on_disabled_hover_text("请先选择游戏窗口")
                .clicked()
            {
                self.start_capture();
            }
        } else {
            if let Some(choice) = &self.selection {
                ui.add(Label::new(RichText::new(&choice.title).color(MUTED)).truncate());
            }
            if ui
                .add(
                    Button::new((icon("\u{e71a}", ALERT), "停止捕捉"))
                        .min_size(vec2(ui.available_width(), 36.)),
                )
                .clicked()
            {
                self.stop_capture();
            }
        }
        if let Some(error) = &self.capture_error {
            ui.colored_label(ALERT, error);
        }
        if stopped {
            divider(ui);
            self.voice_chat_setup(ui);
        }
        if self.control.enabled() {
            ui.colored_label(
                ACCENT,
                if self.control.uses_model() {
                    "看图与按键 · Ctrl+Alt+F9 急停"
                } else {
                    "本机键鼠 · Ctrl+Alt+F9 急停"
                },
            );
            ui.label(self.control.status_text());
        }
        if let Some(status) = self.watch.vitals_status() {
            ui.colored_label(MINT, status);
        }
        if let Some(snapshot) =
            super::super::current_snapshot(self.session.as_ref(), self.snapshot.as_deref())
            && !snapshot.result.matches.is_empty()
        {
            divider(ui);
            ui.horizontal(|ui| heading(ui, "\u{e81d}", "画面线索"));
            for item in &snapshot.result.matches {
                let kind = match item.kind {
                    Kind::Zone => "地点",
                    Kind::Quest => "任务",
                    Kind::Npc => "人物",
                    Kind::Monster => "怪物",
                    Kind::Instance => "副本",
                    Kind::Topic => "知识",
                };
                ui.hyperlink_to(format!("{kind}  ·  {}", item.name), &item.source)
                    .on_hover_text(&item.hint);
            }
            ui.label(
                RichText::new(self.companion.source(&self.options.game))
                    .color(MUTED)
                    .size(12.),
            );
        }
        divider(ui);
        ui.horizontal(|ui| heading(ui, "\u{e81d}", "近期观测"));
        self.timeline_view(ui);
        divider(ui);
        ui.horizontal(|ui| heading(ui, "\u{e8f1}", "游戏资料"));
        self.knowledge_search(ui);
    }

    fn voice_chat_setup(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| heading(ui, "\u{e720}", "语音对话"));
        ui.colored_label(
            MUTED,
            "无需捕捉画面。接入问答模型后，按一下说话或开启连续语音。",
        );
        for (tab, label, status) in [
            (
                SettingsTab::Models,
                "问答模型",
                self.voice_chat_model_status(),
            ),
            (SettingsTab::Input, "麦克风", self.input.mic_status()),
            (
                SettingsTab::Voice,
                "播报音色",
                if self.speech {
                    self.narrator.playback_status()
                } else {
                    "已关闭"
                },
            ),
        ] {
            if ui
                .add_sized(
                    [ui.available_width(), 30.],
                    Button::new(format!("{label}  ·  {status}")).truncate(),
                )
                .clicked()
            {
                self.settings_tab = tab;
                self.settings_open = true;
            }
        }
    }

    fn start_capture(&mut self) {
        let Some(choice) = &self.selection else {
            return;
        };
        match Session::start(choice, self.options.clone()) {
            Ok(session) => {
                self.capture_error = None;
                self.capture_started = Some(Instant::now());
                self.session = Some(session);
                self.notice = if self.auto_attach
                    && (self.hybrid.ready() || (self.has_model() && !self.image_unsupported()))
                {
                    "已开始捕捉，提问时将附上当前游戏画面。"
                } else {
                    "已开始捕捉，正在本机识别画面。"
                }
                .into();
            }
            Err(error) => self.capture_error = Some(error.to_string()),
        }
    }

    fn messages(&mut self, ui: &mut Ui) {
        if self.captions.is_empty()
            && self.watch.partial.is_empty()
            && self.pending_answer.is_none()
        {
            self.welcome(ui);
            return;
        }
        ui.spacing_mut().item_spacing.y = 14.;
        for (who, text) in &self.captions {
            bubble(ui, who, text);
        }
        if let Some(pending) = &self.pending_answer {
            if let Some((elapsed, text)) = &pending.preliminary {
                bubble(
                    ui,
                    &format!("本机初答 · {:.2} 秒 · 待复核", elapsed.as_secs_f32()),
                    text,
                );
            }
            if let Some(text) = &pending.local {
                bubble(ui, "本机预读", text);
            }
            if !pending.partial.is_empty() {
                bubble(
                    ui,
                    if pending.preliminary.is_some() {
                        "溪灯 · 正在复核"
                    } else {
                        "溪灯 · 正在回答"
                    },
                    &pending.partial,
                );
            } else {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.colored_label(
                        MUTED,
                        if pending.preliminary.is_some() {
                            "正在复核…"
                        } else {
                            "正在思考…"
                        },
                    );
                });
            }
        }
        if !self.watch.partial.is_empty() {
            bubble(ui, "溪灯 · 实时生成", &self.watch.partial);
        }
    }

    fn welcome(&mut self, ui: &mut Ui) {
        let height = ui.available_height();
        if height < 156. || self.frozen.is_some() {
            return;
        }
        ui.add_space(((height - 204.) * 0.43).max(0.));
        ui.vertical_centered(|ui| {
            if height > 227. {
                avatar::draw(ui, 98., self.skin, self.mood);
            }
            ui.label(RichText::new("今天想聊点什么？").size(22.).strong());
            let hint = if self.watch.has_picture() {
                "打开任务日志或选中目标，问我下一步怎么做。"
            } else if self.has_model() {
                "可以直接说话或打字，想让我看画面时再开始捕捉。"
            } else {
                "已开放本机资料问答。想自由聊天，请先在左侧接入问答模型。"
            };
            ui.colored_label(MUTED, hint);
            ui.add_space(7.);
            let prompts = if self.watch.has_picture() {
                ["我现在在哪里？", "接下来先做什么？"]
            } else if self.options.game == azeroth_companion::model::GAME {
                ["赤脊山的飞行点在哪？", "死亡矿井怎么走？"]
            } else {
                ["刚才发生了什么？", "接下来先做什么？"]
            };
            ui.allocate_ui_with_layout(
                vec2(302., 34.),
                Layout::left_to_right(Align::Center),
                |ui| {
                    for question in prompts {
                        if ui
                            .add_enabled(
                                self.draft.is_empty(),
                                Button::new(RichText::new(question).size(13.).color(TEXT))
                                    .corner_radius(16),
                            )
                            .clicked()
                        {
                            self.draft = question.into();
                            ui.memory_mut(|m| m.request_focus(egui::Id::new("chat-draft")));
                        }
                    }
                },
            );
        });
    }

    fn composer(&mut self, ui: &mut Ui) {
        let live = self.watch.live.is_some();
        self.notice_line(ui);
        self.transcript_preview(ui);
        if self.texture.is_some() {
            self.attachment_preview(ui);
        }
        let focused = ui.memory(|m| m.has_focus(egui::Id::new("chat-draft")));
        Frame::new()
            .fill(SURFACE)
            .stroke(Stroke::new(1., if focused { ACCENT } else { LINE }))
            .corner_radius(14)
            .inner_margin(Margin::symmetric(13, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let hint = if self.control.enabled() {
                    "输入游戏指令或提问…"
                } else if live {
                    "随时插话，问问当前游戏画面…"
                } else if self.session.is_none() {
                    "输入问题，或按一下说话…"
                } else {
                    "问问溪灯，关于任务、怪物、副本或配装…"
                };
                let input = ui.add_enabled(
                    !self.busy() || (self.control.enabled() && !self.manual_input_active()),
                    TextEdit::singleline(&mut self.draft)
                        .id(egui::Id::new("chat-draft"))
                        .desired_width(f32::INFINITY)
                        .font(FontId::proportional(16.))
                        .margin(Margin::symmetric(3, 4))
                        .frame(false)
                        .char_limit(500)
                        .hint_text(RichText::new(hint).color(MUTED)),
                );
                let enter = input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.add_space(4.);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.;
                    self.voice_actions(ui);
                    if live {
                        if ui.button("打断解说").clicked() {
                            self.interrupt_agent();
                            self.stop_speech();
                            self.notice = "已打断，仍在观察游戏画面。".into();
                        }
                    } else if self.frozen.is_none()
                        && ui
                            .add_enabled(
                                self.watch.has_picture() && !self.busy(),
                                Button::new((icon("\u{e8b9}", MUTED), "预览附图"))
                                    .frame_when_inactive(false),
                            )
                            .on_disabled_hover_text("捕捉画面后可预览附图")
                            .on_hover_text("冻结当前画面，确认后仅随本次提问发送")
                            .clicked()
                    {
                        self.freeze_picture(ui.ctx());
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.send_action(ui, enter) {
                            input.request_focus();
                        }
                    });
                });
            });
    }

    fn send_action(&mut self, ui: &mut Ui, enter: bool) -> bool {
        let request =
            if self.control.enabled() && !self.manual_input_active() && !self.draft.is_empty() {
                self.game_request(&self.draft)
            } else {
                None
            };
        if self.pending_answer.is_some() && request.is_none() {
            if ui.button("打断回答").clicked() {
                self.cancel_agent_answer();
                self.notice = "已打断本轮回答，未写入记忆。".into();
            }
            return false;
        }
        // Only the explicit consent button may send a frozen attachment.
        if self.frozen.is_some() {
            return false;
        }
        let live = self.watch.live.is_some();
        let local = self.hybrid.ready() && self.options.game == azeroth_companion::model::GAME;
        let attached = live
            || (self.auto_attach
                && self.watch.has_picture()
                && (local || (self.has_model() && !self.image_unsupported())));
        let send = if request == Some(azeroth_companion::orders::GameRequest::Status) {
            "查看权限"
        } else if request.is_some() {
            "发送指令"
        } else if attached {
            "看图提问"
        } else {
            "发送文字"
        };
        let typed = !self.draft.trim().is_empty() && (!self.busy() || request.is_some());
        let hint = if request.is_some() {
            "优先处理游戏指令。单步按键和点名点击友方 NPC 在本机执行，复杂目标使用已接入的看图模型。"
        } else if live {
            "在线解说正在持续发送游戏画面。"
        } else if attached {
            "提问将附游戏全景和局部，可能含聊天和角色名。可在「设置 → 模型接入」关闭。"
        } else {
            "按 Enter 发送文字"
        };
        let send_button = ui
            .add_enabled(typed, primary("\u{e724}", send, 110.))
            .on_hover_text(hint)
            .on_disabled_hover_text(hint);
        if typed && (send_button.clicked() || enter) {
            let question = std::mem::take(&mut self.draft);
            self.ask(ui.ctx(), question, None);
            return true;
        }
        false
    }

    fn voice_actions(&mut self, ui: &mut Ui) {
        if self.manual_input_active() {
            self.finish_button(ui);
            if ui.button("取消聆听").clicked() {
                self.cancel_input();
                self.notice = "已取消聆听，未发送问题。".into();
            }
        } else {
            let busy = self.mood == Mood::Thinking || self.pending_answer.is_some();
            let label = if busy && self.control.enabled() {
                "说指令"
            } else if busy {
                "本机转写"
            } else {
                "按一下说话"
            };
            if ui
                .add_enabled(
                    self.input.can_transcribe(),
                    Button::new((icon("\u{e720}", TEXT), label)),
                )
                .on_disabled_hover_text("请在「设置 → 语音输入」检查本地转写")
                .on_hover_text(if busy && self.control.enabled() {
                    "优先处理游戏指令，普通问答仅在本机转写"
                } else if busy {
                    "模型忙时仅在本机转写"
                } else {
                    "录制并发送一次语音提问"
                })
                .clicked()
            {
                self.start_input(ui.ctx(), false);
            }
            self.listening_action(ui);
        }
    }

    fn freeze_picture(&mut self, context: &egui::Context) {
        let Some(frame) = self
            .session
            .as_ref()
            .and_then(Session::question_frame)
            .filter(|frame| frame.video.time.elapsed() < crate::desktop::FRAME_MAX_AGE)
        else {
            self.notice = "没有新画面，请还原游戏窗口再预览。".into();
            return;
        };
        let frozen = question_images::Frozen::new(frame, &self.options);
        let bounds = vec2(context.content_rect().width(), 152.) * context.pixels_per_point();
        let load = |name, rgba: &image::RgbaImage| {
            context.load_texture(
                name,
                display_image(rgba, bounds),
                egui::TextureOptions::LINEAR,
            )
        };
        self.texture = Some([
            load("frozen-game-preview", &frozen.video.preview),
            load("frozen-game-details", &frozen.details),
        ]);
        self.frozen = Some(frozen);
    }

    fn attachment_preview(&mut self, ui: &mut Ui) {
        let Some(textures) = &self.texture else {
            return;
        };
        ui.horizontal(|ui| {
            let ratios = textures.each_ref().map(|tex| tex.aspect_ratio());
            let height = ((ui.available_width() - ui.spacing().item_spacing.x)
                / (ratios[0] + ratios[1]))
                .min((ui.ctx().content_rect().height() * 0.19).min(152.));
            for (texture, ratio) in textures.iter().zip(ratios) {
                ui.image((texture.id(), vec2(height * ratio, height)));
            }
        });
        ui.colored_label(
            MUTED,
            "仅本次发送上方冻结画面的全景和局部，可能含聊天和角色名。",
        );
        ui.horizontal(|ui| {
            let can_attach = !self.draft.trim().is_empty() && !self.busy() && self.has_model();
            if ui
                .add_enabled(can_attach, Button::new("同意并发送此画面"))
                .on_disabled_hover_text("发送前请在设置中接入问答模型，并输入问题。")
                .clicked()
            {
                let question = std::mem::take(&mut self.draft);
                let attachment = self.frozen.take();
                self.texture = None;
                self.ask(ui.ctx(), question, attachment);
            }
            if ui.button("丢弃画面").clicked() {
                self.frozen = None;
                self.texture = None;
            }
        });
    }
}

fn divider(ui: &mut Ui) {
    ui.add_space(8.);
    ui.separator();
    ui.add_space(6.);
}

fn bubble(ui: &mut Ui, who: &str, text: &str) {
    let mine = who.starts_with('你');
    let align = if mine { Align::Max } else { Align::Min };
    let max = ui.available_width() * 0.84;
    ui.with_layout(Layout::top_down(align), |ui| {
        ui.spacing_mut().item_spacing.y = 5.;
        ui.add(
            Label::new(
                RichText::new(who)
                    .size(12.5)
                    .color(if mine { MUTED } else { ACCENT }),
            )
            .wrap(),
        );
        Frame::new()
            .fill(if mine {
                Color32::from_rgb(33, 63, 65)
            } else {
                SURFACE
            })
            .inner_margin(Margin::symmetric(14, 10))
            .corner_radius(12)
            .show(ui, |ui| {
                ui.set_max_width(max);
                if who == crate::desktop::SOURCE_CAPTION {
                    // This caption is constructed by the Rust retrieval host,
                    // never from model text. Only actual pack source lines
                    // become links; opening them is a deliberate player click.
                    for (index, line) in text.lines().enumerate() {
                        if index % 3 == 2
                            && (line.starts_with("https://") || line.starts_with("http://"))
                        {
                            ui.hyperlink_to("查看来源 ↗", line).on_hover_text(line);
                        } else {
                            ui.add(Label::new(RichText::new(line).size(13.)).wrap());
                        }
                    }
                } else {
                    ui.add(
                        Label::new(RichText::new(text).size(15.))
                            .halign(Align::Min)
                            .wrap(),
                    );
                }
            });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_setup_links_work_without_opening_a_capture_or_microphone() {
        for size in [vec2(820., 600.), vec2(1060., 760.)] {
            let ctx = egui::Context::default();
            theme(&ctx);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let draw = |app: &mut App, events| {
                ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        events,
                        ..Default::default()
                    },
                    |ctx| app.render(ctx),
                )
            };
            for (label, tab) in [
                ("问答模型  ·", SettingsTab::Models),
                ("麦克风  ·", SettingsTab::Input),
                ("播报音色  ·", SettingsTab::Voice),
            ] {
                let mut app = App::new();
                let _ = draw(&mut app, vec![]);
                let pos = draw(&mut app, vec![])
                    .shapes
                    .into_iter()
                    .find_map(|shape| {
                        let egui::Shape::Text(t) = shape.shape else {
                            return None;
                        };
                        let bounds = t.galley.rect.translate(t.pos.to_vec2());
                        (t.galley.text().starts_with(label)
                            && screen.contains_rect(bounds)
                            && shape.clip_rect.contains_rect(bounds))
                        .then_some(bounds.center())
                    })
                    .unwrap_or_else(|| panic!("找不到 {label} @ {size:?}"));
                for pressed in [true, false] {
                    let _ = draw(
                        &mut app,
                        vec![
                            egui::Event::PointerMoved(pos),
                            egui::Event::PointerButton {
                                pos,
                                pressed,
                                button: egui::PointerButton::Primary,
                                modifiers: egui::Modifiers::NONE,
                            },
                        ],
                    );
                }
                assert!(app.settings_open && app.settings_tab == tab);
                assert!(app.session.is_none() && !app.voice_active() && !app.input.continuous());
            }
        }
    }
}
