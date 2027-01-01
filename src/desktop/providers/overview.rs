use super::{
    ACCENT, App, Capability, Check, MUTED, Provider, Source, assistant, cc_switch, egui, realtime,
};
use crate::desktop::TEXT;
use egui::{Align, Color32, Label, Layout, RichText, Ui, vec2};

const OK: Color32 = Color32::from_rgb(115, 211, 179);

struct RouteInfo<'a> {
    model: &'a str,
    state: &'static str,
    detail: String,
    ready: bool,
}

impl<'a> RouteInfo<'a> {
    fn new(model: &'a str, state: &'static str, detail: impl Into<String>) -> Self {
        Self {
            model: if model.trim().is_empty() {
                "—"
            } else {
                model
            },
            state,
            detail: detail.into(),
            ready: state == "已配置",
        }
    }
}

impl App {
    pub(in crate::desktop) fn voice_chat_model_status(&self) -> &'static str {
        if self.watch.live.is_some() {
            "在线解说中"
        } else {
            self.chat_info().state
        }
    }

    // Rendering the overview must never resolve a credential from CC Switch,
    // open a connection, or trigger a paid request.
    fn chat_info(&self) -> RouteInfo<'_> {
        if let Some(p) = self.models.bound.as_ref().filter(|_| self.cc_bound()) {
            let transport = if p.insecure {
                " · 仅本次允许明文 HTTP"
            } else {
                ""
            };
            return RouteInfo::new(
                &p.model,
                "已配置",
                format!(
                    "CC Switch · {}{transport}\n历史检测只对应此前使用的供应商，当前密钥由 CC Switch 提供。",
                    p.name
                ),
            );
        }
        if !self.manual_models() {
            return if self.models.source == Source::Switch && !self.models.profiles.is_empty() {
                RouteInfo::new("", "待接入", "在下方选择并接入 CC Switch 供应商")
            } else {
                RouteInfo::new("", "未配置", "在下方选择问答模型，四项功能可共用一个模型")
            };
        }
        let s = &self.settings;
        let p = self.models.chat_provider;
        if s.endpoint.trim().is_empty() || s.model.trim().is_empty() {
            return RouteInfo::new(&s.model, "待填写", "请填写问答模型名和接口地址");
        }
        let url = match assistant::endpoint(&s.endpoint) {
            Ok(url) => url,
            Err(e) => return RouteInfo::new(&s.model, "地址有误", e.to_string()),
        };
        if s.key.trim().is_empty() && (p.is_bailian() || !loopback(url.host_str())) {
            return RouteInfo::new(&s.model, "缺少密钥", "请填写问答 API Key");
        }
        if let Err(e) = p.validate_http(s) {
            return RouteInfo::new(&s.model, "配置有误", e.to_string());
        }
        let provider = if p == Provider::OpenAi {
            "OpenAI 兼容"
        } else {
            p.label()
        };
        RouteInfo::new(&s.model, "已配置", format!("{provider} · 共用问答配置"))
    }

    fn stream_info(&self) -> RouteInfo<'_> {
        if self.separate_stream() {
            let s = &self.watch.settings;
            let p = self.models.provider;
            if s.endpoint.trim().is_empty() || s.model.trim().is_empty() {
                return RouteInfo::new(&s.model, "待填写", "请填写独立实时模型和 WebSocket 地址");
            }
            if let Err(e) = realtime::validate(p, s) {
                let state = if s.key.trim().is_empty() {
                    "缺少密钥"
                } else {
                    "配置有误"
                };
                return RouteInfo::new(&s.model, state, e.to_string());
            }
            return RouteInfo::new(&s.model, "已配置", format!("{} · 独立实时配置", p.label()));
        }
        if !self.has_model() {
            return RouteInfo::new("", "未配置", "在下方展开全双工视频解说，选择实时服务商");
        }
        let mut info = self.chat_info();
        if !self.models.realtime_model.trim().is_empty() {
            info.model = &self.models.realtime_model;
        }
        if cc_switch::realtime_endpoint(self.vision_destination().1).is_none() {
            return RouteInfo::new(info.model, "不可复用", "当前问答地址无法用于实时推流");
        }
        if info.ready {
            info.detail = "OpenAI Realtime · 复用问答网关和密钥，需单独验证连续帧".into();
        }
        info
    }

    pub(in crate::desktop) fn model_overview(&mut self, ui: &mut Ui) {
        let available = !self.busy() && self.watch.live.is_none() && !self.control.uses_model();
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing = vec2(8., 3.);
            let model_width = (ui.available_width() - 100. - 78. - 96. - 54. - 32.).max(60.);
            let widths = [100., model_width, 78., 96.];
            ui.horizontal(|ui| {
                for (width, title) in widths.into_iter().zip(["用途", "模型", "配置", "测试结果"])
                {
                    cell(ui, width, title, MUTED);
                }
            });
            ui.separator();
            for which in Capability::ALL {
                let mut info = if which == Capability::Stream {
                    self.stream_info()
                } else {
                    self.chat_info()
                };
                let active = self.watch.live.is_some()
                    && (which == Capability::Stream && !self.watch.timed()
                        || which == Capability::Timed && self.watch.timed());
                if active {
                    info.model = self.watch.route().0;
                    info.state = if self.watch.timed() {
                        "运行中"
                    } else if self.watch.ready() {
                        "已连接"
                    } else {
                        "连接中"
                    };
                    info.detail = self.watch.status();
                } else if which == Capability::Decision && self.control.uses_model() {
                    info.state = "已授权";
                }
                let check = self.models.check(which);
                let (result, hint, color) = check.status();
                let enabled = available && info.ready && !check.running();
                let test = ui
                    .horizontal(|ui| {
                        cell(ui, widths[0], which.name(), TEXT);
                        cell(ui, widths[1], info.model, MUTED)
                            .on_hover_text(format!("{}\n{}", info.model, info.detail));
                        cell(
                            ui,
                            widths[2],
                            info.state,
                            if info.ready { OK } else { MUTED },
                        )
                        .on_hover_text(&info.detail);
                        cell(ui, widths[3], result, color).on_hover_text(hint);
                        test_button(
                            ui,
                            enabled,
                            if !available {
                                "请先结束当前问答、在线解说或模型操作"
                            } else if !info.ready {
                                &info.detail
                            } else {
                                test_hint(which)
                            },
                        )
                    })
                    .inner;
                if test {
                    *self.models.check_mut(which) = Check::Queued;
                }
            }
            ui.separator();
            let (model, config, result, can_test) = self.local_model_summary();
            let local = ui
                .horizontal(|ui| {
                    cell(ui, widths[0], "本地模型", TEXT);
                    cell(ui, widths[1], model, MUTED)
                        .on_hover_text(format!("LM Studio · {model}\n127.0.0.1:1234"));
                    let state = config.strip_prefix("LM Studio · ").unwrap_or(&config);
                    cell(
                        ui,
                        widths[2],
                        state,
                        if state == "在线" { OK } else { MUTED },
                    )
                    .on_hover_text(&config);
                    let (label, color) = match result.as_str() {
                        "看图已验证" => ("看图已验证", OK),
                        "未检测" | "检测中" | "检测并预热中" | "已停用" => {
                            (result.as_str(), MUTED)
                        }
                        _ => ("未通过", ACCENT),
                    };
                    cell(ui, widths[3], label, color).on_hover_text(&result);
                    test_button(
                        ui,
                        can_test && !self.busy(),
                        "仅连接本机 LM Studio，用合成图验证识别能力",
                    )
                })
                .inner;
            if local {
                self.test_local_model(ui.ctx());
            }
        });
        ui.colored_label(
            MUTED,
            "前四项共用问答配置。检测只发测试文字、合成图或静音，可能计费，不会操作游戏。",
        );
        self.saved_controls(ui);
    }
}

fn loopback(host: Option<&str>) -> bool {
    host.is_some_and(|h| {
        h == "localhost"
            || h.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    })
}

fn cell(ui: &mut Ui, width: f32, text: &str, color: Color32) -> egui::Response {
    ui.allocate_ui_with_layout(
        vec2(width, 24.),
        Layout::left_to_right(Align::Center),
        |ui| ui.add(Label::new(RichText::new(text).color(color)).truncate()),
    )
    .inner
}

fn test_button(ui: &mut Ui, enabled: bool, hint: &str) -> bool {
    ui.add_enabled(enabled, egui::Button::new("检测").min_size(vec2(52., 24.)))
        .on_hover_text(hint)
        .on_disabled_hover_text(hint)
        .clicked()
}

fn test_hint(which: Capability) -> &'static str {
    match which {
        Capability::Text => "发送一条测试文字，检查是否收到回复",
        Capability::Image => "检查能否识别单张合成图",
        Capability::Timed => "检查能否按顺序对比两张不同的合成图",
        Capability::Decision => "检查能否根据合成图返回指定的停止指令，不发送键鼠输入",
        Capability::Stream => "建立独立实时会话，验证连续合成画面，百炼同时发送合成静音",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::{Settings, watch::Connection};
    use azeroth_companion::vision::Vision;
    use egui::{Context, Event, Pos2, RawInput, Rect, Shape};

    fn render(app: &mut App, ctx: &Context, events: Vec<Event>) -> Vec<(String, Pos2)> {
        let frame = ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(545., 620.))),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.model_overview(ui));
            },
        );
        frame
            .shapes
            .into_iter()
            .filter_map(|s| {
                let Shape::Text(t) = s.shape else { return None };
                let text = t.galley.text().to_owned();
                assert!(!text.contains("test-secret"));
                let bounds = t.galley.rect.translate(t.pos.to_vec2());
                if text == "检测" {
                    assert!(s.clip_rect.contains_rect(bounds));
                }
                Some((text, bounds.center()))
            })
            .collect()
    }

    #[test]
    fn tests_target_the_selected_row_and_remain_visible_while_online() {
        let ctx = Context::default();
        crate::desktop::theme(&ctx);
        let mut app = App::new();
        app.models.source = Source::Manual;
        app.settings = Settings {
            model: "vision-model".into(),
            endpoint: "http://127.0.0.1:9999/v1".into(),
            key: "test-secret".into(),
        };
        app.models.provider = Provider::BailianPayAsYouGo;
        app.watch.settings = Settings {
            endpoint: "wss://example.invalid/api-ws/v1/realtime".into(),
            model: "qwen3.8-omni-flash-realtime".into(),
            key: "video-test-secret".into(),
        };
        app.models.text_check = Check::Verified;
        app.models.image_check = Check::Previous;
        app.models.stream_check = Check::ConnectedBefore;
        let labels = render(&mut app, &ctx, vec![]);
        let buttons: Vec<_> = labels.iter().filter(|(s, _)| s == "检测").collect();
        assert_eq!(buttons.len(), 6);
        let pos = buttons[3].1;
        for pressed in [true, false] {
            render(
                &mut app,
                &ctx,
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        assert!(matches!(app.models.decision_check, Check::Queued));
        assert!(matches!(app.models.timed_check, Check::Idle));
        app.models.decision_check = Check::Unknown("测试失败".into());
        // No frame source, so this live view cannot send any image.
        app.watch.live = Some(Connection::Timed(
            Vision::start(&app.settings, false, || None).unwrap(),
        ));
        let online = render(&mut app, &ctx, vec![]);
        for label in [
            "文本问答",
            "截图问答",
            "定时看图",
            "游戏操作决策",
            "实时视频模型",
            "本地模型",
            "已验证",
            "上次通过",
            "运行中",
            "未确认",
            "上次已连接",
            "未检测",
        ] {
            assert!(online.iter().any(|(s, _)| s == label), "missing {label}");
        }
        assert!(!app.control.enabled());
    }
}
