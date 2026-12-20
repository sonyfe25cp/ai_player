use super::{ACCENT, App, Check, MUTED, Provider, Settings, connection_fields, egui, realtime};

// Chat and Realtime keep separate drafts. Switching a provider restores only
// its own endpoint and model, never the credential from either form.
#[derive(Default)]
pub(super) struct Drafts {
    openai: Settings,
    token_plan: Settings,
    pay_as_you_go: Settings,
}

impl Drafts {
    fn draft(&mut self, provider: Provider) -> &mut Settings {
        match provider {
            Provider::OpenAi => &mut self.openai,
            Provider::BailianTokenPlan => &mut self.token_plan,
            Provider::BailianPayAsYouGo => &mut self.pay_as_you_go,
        }
    }

    fn switch(&mut self, current: &mut Settings, from: Provider, to: Provider) {
        current.key.clear();
        *self.draft(from) = std::mem::take(current);
        *current = std::mem::take(self.draft(to));
    }

    pub(super) fn picker(
        &mut self,
        ui: &mut egui::Ui,
        stream: bool,
        provider: &mut Provider,
        current: &mut Settings,
    ) -> bool {
        let before = *provider;
        let label = |p: Provider| {
            if !stream && p == Provider::OpenAi {
                "OpenAI 兼容"
            } else {
                p.label()
            }
        };
        ui.label(if stream {
            "实时服务商"
        } else {
            "问答服务商"
        });
        egui::ComboBox::from_id_salt(("model-provider", stream))
            .width(ui.available_width().min(440.0))
            .selected_text(label(*provider))
            .show_ui(ui, |ui| {
                for p in [
                    Provider::OpenAi,
                    Provider::BailianTokenPlan,
                    Provider::BailianPayAsYouGo,
                ] {
                    ui.selectable_value(provider, p, label(p));
                }
            });
        if before == *provider {
            return false;
        }
        self.switch(current, before, *provider);
        true
    }
}

pub(super) fn hints(ui: &mut egui::Ui, provider: Provider, stream: bool) {
    let endpoint = match (provider, stream) {
        (Provider::OpenAi, _) => return,
        (_, true) => provider.endpoint_hint(),
        (Provider::BailianTokenPlan, false) => {
            "https://token-plan.cn-beijing.maas.aliyuncs.com/compatible-mode/v1"
        }
        (Provider::BailianPayAsYouGo, false) => "https://dashscope.aliyuncs.com/compatible-mode/v1",
    };
    ui.colored_label(MUTED, "地址示例");
    ui.add(egui::Label::new(endpoint).selectable(true).wrap());
    match (provider, stream) {
        (Provider::BailianTokenPlan, true) => {
            ui.colored_label(ACCENT, "套餐可用模型以控制台为准，当前清单未列 Omni 实时模型。仅限套餐允许的交互用途，不自动切换计费。");
        }
        (Provider::BailianTokenPlan, false) => {
            ui.colored_label(
                MUTED,
                "请使用套餐专属密钥。套餐限编程及智能体工具内交互使用，不用于无人值守任务。不会自动转按量。",
            );
        }
        (Provider::BailianPayAsYouGo, true) => {
            ui.colored_label(MUTED, "请使用业务空间专属地址和同地域密钥。");
        }
        (Provider::BailianPayAsYouGo, false) => {
            ui.colored_label(
                MUTED,
                "也可填业务空间专属地址。请使用同地域的按量计费密钥。",
            );
        }
        _ => (),
    }
}

impl App {
    pub(super) fn bailian_controls(&mut self, ui: &mut egui::Ui) -> bool {
        let provider = self.models.provider;
        hints(ui, provider, true);
        ui.label(format!("实时模型示例  {}", realtime::BAILIAN_MODEL));
        let config = &mut self.watch.settings;
        let (changed, _) = connection_fields(ui, config, true);
        if changed {
            self.models.stream_check = Check::Idle;
        }
        let ready = !config.endpoint.trim().is_empty()
            && !config.model.trim().is_empty()
            && !config.key.trim().is_empty();
        let valid = ready
            && match realtime::validate(provider, config) {
                Ok(()) => true,
                Err(error) => {
                    ui.colored_label(ACCENT, error.to_string());
                    false
                }
            };
        ui.colored_label(
            MUTED,
            "测试通过或实时连接成功后在本机加密保存。检测只发合成图、静音和测试指令，可能计费。",
        );
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    valid && !self.models.stream_check.running(),
                    egui::Button::new("检测百炼视频流"),
                )
                .clicked()
            {
                self.models.stream_check = Check::Queued;
            }
            self.models
                .stream_check
                .show(ui, "视频流", provider.label());
        });
        if let Check::Unknown(reason) | Check::Unsupported(reason) = &self.models.stream_check {
            ui.colored_label(ACCENT, reason);
        }
        ui.label("溪灯用本机合成静音和窗口画面主动触发解说，不向百炼传麦克风录音。视频历史可能重复计费。");
        ui.colored_label(
            MUTED,
            "后台缓冲两帧后按需补图，约每 8 帧更换会话。推流期间暂停纯文字闲聊及后台归纳。",
        );
        valid && !self.models.stream_check.running()
    }
}
