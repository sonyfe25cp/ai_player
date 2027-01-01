//! Page navigation and the shared desktop style. Capture, speech and model
//! workers are polled by App::update regardless of which page is on screen.
mod chat;
mod scene;
mod settings;
mod skills;
pub(super) use skills::SkillPage;

use super::{ACCENT, App, MUTED, Mood, TEXT, avatar, egui};
use egui::{Align, Button, Color32, FontId, Frame, Layout, Margin, RichText, Stroke, Ui, vec2};
pub(super) use settings::SettingsTab;
use std::{path::PathBuf, sync::Arc, time::Duration};

const BACKGROUND: Color32 = Color32::from_rgb(16, 22, 27);
const SIDEBAR: Color32 = Color32::from_rgb(22, 30, 36);
const SURFACE: Color32 = Color32::from_rgb(28, 38, 45);
const LINE: Color32 = Color32::from_rgb(45, 58, 66);
const MINT: Color32 = Color32::from_rgb(115, 211, 179);
const ALERT: Color32 = Color32::from_rgb(255, 158, 134);

// Only the GPU copy is bounded by the widget's physical pixel size. Retain
// the original in capture for OCR, questions and explicit attachment consent.
pub(super) fn display_image(source: &image::RgbaImage, bounds: egui::Vec2) -> egui::ColorImage {
    let (w, h) = (source.width() as usize, source.height() as usize);
    let size = vec2(w as f32, h as f32);
    let scale = (bounds / size).min_elem().min(1.);
    if scale >= 1. || w == 0 || h == 0 {
        return egui::ColorImage::from_rgba_unmultiplied([w, h], source.as_raw());
    }
    let width = (size.x * scale).round().max(1.) as usize;
    let height = (size.y * scale).round().max(1.) as usize;
    // Sample the four quadrant centers of each output pixel directly into
    // egui's buffer. Cost depends on the widget size, with no RGBA scratch image.
    let samples = |i: usize, from: usize, to: usize| {
        ((4 * i + 1) * from / (4 * to), (4 * i + 3) * from / (4 * to))
    };
    let columns: Vec<_> = (0..width).map(|x| samples(x, w, width)).collect();
    let rgba = source.as_raw().as_chunks::<4>().0;
    let row = |y| &rgba[y * w..(y + 1) * w];
    let mut pixels = Vec::with_capacity(width * height);
    for y in 0..height {
        let (a, b) = samples(y, h, height);
        let (top, bottom) = (row(a), row(b));
        pixels.extend(columns.iter().map(|&(x, z)| {
            let (tl, tr, bl, br) = (top[x], top[z], bottom[x], bottom[z]);
            let mean = |c: usize| {
                ((tl[c] as u16 + tr[c] as u16 + bl[c] as u16 + br[c] as u16 + 2) / 4) as u8
            };
            Color32::from_rgba_unmultiplied(mean(0), mean(1), mean(2), mean(3))
        }));
    }
    egui::ColorImage::new([width, height], pixels)
}

#[test]
fn display_sampling_preserves_aspect_ratio_and_never_upscales() {
    let source = image::RgbaImage::from_fn(4, 2, |x, y| {
        image::Rgba([(x * 20) as u8, (y * 30) as u8, 100, 255])
    });
    let image = display_image(&source, vec2(2., 10.));
    assert_eq!(image.size, [2, 1]);
    assert_eq!(
        image.pixels,
        [
            Color32::from_rgb(10, 15, 100),
            Color32::from_rgb(50, 15, 100)
        ]
    );
    assert_eq!(display_image(&source, vec2(120., 120.)).size, [4, 2]);
    assert_eq!(display_image(&source, vec2(0., 0.)).size, [1, 1]);
}

pub(super) fn theme(context: &egui::Context) {
    let font_dir =
        PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into()))
            .join("Fonts");
    let mut fonts = egui::FontDefinitions::default();
    for (name, file, index) in [
        ("icons", "segmdl2.ttf", 1),
        ("yahei", "msyh.ttc", 2),
        ("korean", "malgun.ttf", 3),
        ("thai", "tahoma.ttf", 4),
    ] {
        if let Ok(font) = std::fs::read(font_dir.join(file)) {
            fonts
                .font_data
                .insert(name.into(), Arc::new(egui::FontData::from_owned(font)));
            for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                // Prefer CJK punctuation to the emoji fallbacks. Keep the icon
                // font ahead of YaHei's private-use glyphs.
                let entries = fonts.families.entry(family).or_default();
                entries.insert(index.min(entries.len()), name.into());
            }
        }
    }
    context.set_fonts(fonts);
    context.set_theme(egui::Theme::Dark);
    let mut style = (*context.style_of(egui::Theme::Dark)).clone();
    let v = &mut style.visuals;
    *v = egui::Visuals::dark();
    v.panel_fill = BACKGROUND;
    v.window_fill = SIDEBAR;
    v.extreme_bg_color = Color32::from_rgb(15, 21, 26);
    v.widgets.noninteractive.fg_stroke.color = TEXT;
    v.weak_text_color = Some(MUTED);
    v.hyperlink_color = MINT;
    v.selection.bg_fill = Color32::from_rgb(73, 61, 42);
    v.selection.stroke = Stroke::new(1.5, ACCENT);
    v.window_stroke = Stroke::new(1.0, LINE);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
    for (state, fill, edge) in [
        (
            &mut v.widgets.inactive,
            Color32::from_rgb(36, 48, 56),
            Color32::from_rgb(52, 67, 76),
        ),
        (
            &mut v.widgets.hovered,
            Color32::from_rgb(47, 62, 71),
            Color32::from_rgb(81, 101, 109),
        ),
        (&mut v.widgets.active, Color32::from_rgb(54, 71, 78), ACCENT),
        (&mut v.widgets.open, Color32::from_rgb(45, 58, 65), ACCENT),
    ] {
        state.weak_bg_fill = fill;
        state.bg_fill = fill;
        state.bg_stroke = Stroke::new(1.0, edge);
        state.fg_stroke = Stroke::new(1.5, TEXT);
        state.corner_radius = 7.into();
        state.expansion = 0.0;
    }
    for (role, size) in [
        (egui::TextStyle::Small, 12.),
        (egui::TextStyle::Body, 14.),
        (egui::TextStyle::Button, 14.),
        (egui::TextStyle::Heading, 19.),
    ] {
        style.text_styles.insert(role, FontId::proportional(size));
    }
    style.spacing.item_spacing = vec2(8., 9.);
    style.spacing.button_padding = vec2(10., 7.);
    style.spacing.interact_size.y = 30.;
    style.spacing.icon_spacing = 7.;
    style.spacing.icon_width = 16.;
    style.spacing.menu_margin = Margin::same(6);
    context.set_style_of(egui::Theme::Dark, style);
}

// Windows' built-in Segoe MDL2 Assets. Use separate atoms so labels remain
// searchable and the button text is available independently of the glyph.
fn icon(glyph: &'static str, color: Color32) -> RichText {
    RichText::new(glyph).size(15.).color(color)
}

fn primary(glyph: &'static str, label: &'static str, width: f32) -> impl egui::Widget {
    move |ui: &mut Ui| {
        let ink = if ui.is_enabled() {
            Color32::from_rgb(38, 31, 23)
        } else {
            TEXT
        };
        let button = Button::new((icon(glyph, ink), RichText::new(label).strong().color(ink)))
            .min_size(vec2(width, 36.))
            .corner_radius(9);
        ui.add(if ui.is_enabled() {
            button.fill(ACCENT).stroke(Stroke::NONE)
        } else {
            button
        })
    }
}

fn heading(ui: &mut Ui, glyph: &'static str, name: &str) {
    ui.label(icon(glyph, ACCENT).size(17.));
    ui.label(RichText::new(name).size(17.).strong());
}

fn status(ui: &mut Ui, label: &str, color: Color32) {
    // Status indicators sit on the trailing side of both headers (RTL layout).
    ui.label(RichText::new(label).color(color).size(13.));
    let (r, _) = ui.allocate_exact_size(vec2(8., 12.), egui::Sense::hover());
    ui.painter().circle_filled(r.center(), 3.3, color);
}

pub(super) fn section(ui: &mut Ui, title: &str, body: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1., LINE))
        .corner_radius(12)
        .inner_margin(18)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 10.;
            ui.label(RichText::new(title).size(16.).strong());
            ui.add_space(2.);
            body(ui);
        });
}

impl App {
    pub(super) fn render(&mut self, context: &egui::Context) {
        if self.session.is_some() {
            context.request_repaint_after(Duration::from_millis(if self.watch.live.is_some() {
                60
            } else {
                150
            }));
        }
        if self.settings_open
            && !egui::Popup::is_any_open(context)
            && context.input(|i| i.key_pressed(egui::Key::Escape))
        {
            self.settings_open = false;
        }
        self.header(context);
        if self.settings_open {
            self.watch.hide_preview();
            self.settings_page(context);
        } else {
            self.chat_page(context);
        }
        if !self.settings_open || self.settings_tab != SettingsTab::Models {
            self.finish_hidden_model_edits();
        }
        if self.overlay {
            self.show_overlay(context);
        }
    }

    fn header(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("app-header")
            .frame(
                Frame::new()
                    .fill(SIDEBAR)
                    .inner_margin(Margin::symmetric(20, 8)),
            )
            .exact_height(66.)
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    avatar::draw(ui, 48., self.skin, self.mood);
                    ui.label(RichText::new("溪灯").size(23.).strong());
                    ui.label(
                        RichText::new("XIDENG")
                            .size(12.)
                            .extra_letter_spacing(1.8)
                            .color(ACCENT),
                    );
                    ui.add_space(8.);
                    let (divider, _) = ui.allocate_exact_size(vec2(1., 22.), egui::Sense::hover());
                    ui.painter().rect_filled(divider, 0, LINE);
                    ui.add_space(8.);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (glyph, label) = if self.settings_open {
                            ("\u{e72b}", "返回对话")
                        } else {
                            ("\u{e713}", "设置")
                        };
                        if ui
                            .add(Button::new((icon(glyph, TEXT), label)).min_size(vec2(86., 34.)))
                            .clicked()
                        {
                            self.settings_open = !self.settings_open;
                        }
                        self.control_switch(ui);
                        if self.control.enabled()
                            && ui
                                .add(Button::new(RichText::new("立即停止").color(ALERT)))
                                .on_hover_text("关闭游戏操作  ·  Ctrl+Alt+F9 或 F12")
                                .clicked()
                        {
                            self.disable_control("已急停，游戏操作已关闭。");
                        }
                        if self.watch.live.is_some()
                            && ui
                                .button("停止在线解说")
                                .on_hover_text(self.watch.route().1)
                                .clicked()
                        {
                            self.stop_live();
                        }
                        ui.add_space(10.);
                        match self.mood {
                            Mood::Idle if !self.voice_active() => {}
                            Mood::Idle | Mood::Listening => status(ui, self.input.status(), MINT),
                            Mood::Thinking => status(ui, "正在思考", ACCENT),
                            Mood::Speaking if self.narrator.previewing => {
                                status(ui, "正在试听", ACCENT)
                            }
                            Mood::Speaking => {
                                if ui
                                    .add(Button::new((icon("\u{e71a}", ACCENT), "停止播报")))
                                    .clicked()
                                {
                                    self.suspend_chat_feedback();
                                    self.stop_speech();
                                }
                            }
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(
                                egui::Label::new(RichText::new(self.game_name()).color(MUTED))
                                    .truncate(),
                            );
                        });
                    });
                });
            });
    }

    fn control_switch(&mut self, ui: &mut Ui) {
        let supported = self.options.game == azeroth_companion::model::GAME;
        let ready = supported && self.session.is_some() && self.watch.has_picture();
        let enabled = self.control.enabled();
        ui.add_enabled(enabled || ready, |ui: &mut Ui| {
            let (id, rect) = ui.allocate_space(vec2(110., 34.));
            // A stop or capture loss between press and release must never re-arm.
            let mut response = ui.interact(rect, id.with(enabled), egui::Sense::click());
            if response.clicked() {
                self.toggle_control();
            }
            let on = self.control.enabled();
            if on != enabled {
                response.mark_changed();
            }
            response.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::WidgetType::Checkbox,
                    ui.is_enabled(),
                    on,
                    "授权操作",
                )
            });
            let painter = ui.painter();
            if response.hovered() || response.has_focus() {
                let visuals = ui.style().interact(&response);
                painter.rect(
                    rect,
                    7,
                    visuals.bg_fill,
                    visuals.bg_stroke,
                    egui::StrokeKind::Inside,
                );
            }
            painter.text(
                rect.left_center() + vec2(6., 0.),
                egui::Align2::LEFT_CENTER,
                "授权操作",
                FontId::proportional(14.),
                if on { MINT } else { TEXT },
            );
            let center = rect.right_center() - vec2(23., 0.);
            let track = egui::Rect::from_center_size(center, vec2(34., 18.));
            painter.rect_filled(
                track,
                9,
                if on {
                    MINT
                } else {
                    Color32::from_rgb(76, 94, 104)
                },
            );
            painter.circle_filled(
                center + vec2(if on { 8. } else { -8. }, 0.),
                6.5,
                if on { BACKGROUND } else { TEXT },
            );
            response
        })
        .on_disabled_hover_text(if supported {
            "请先开始捕捉，等待游戏画面出现。"
        } else {
            "当前游戏仅支持观察和问答。"
        })
        .on_hover_text(self.control.switch_hint())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    }

    fn notice_line(&self, ui: &mut Ui) {
        if self.notice.is_empty() {
            return;
        }
        // Keep the last result available without leaving a stale banner in the
        // conversation. The settings page always shows the most recent result.
        let now = ui.input(|i| i.time);
        let recent = ui.ctx().data_mut(|data| {
            let state = data.get_temp_mut_or_default::<(String, f64)>(egui::Id::new("last-notice"));
            if state.0 != self.notice {
                state.0.clone_from(&self.notice);
                state.1 = now;
            }
            now - state.1 < 10.
        });
        if recent || self.settings_open {
            ui.add(egui::Label::new(RichText::new(&self.notice).color(MUTED).size(13.)).truncate());
        }
    }
}
