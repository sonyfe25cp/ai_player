//! Only successful routes are committed. An unfinished edit, a failed probe
//! or a successful test in a different slot cannot replace the last good one.
use super::{App, Capability, Check, Provider, Settings, Source, cc_switch, vault};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests;

// Settings deliberately skips keys when serialized. This private type is
// serialized only into a buffer passed directly to current-user DPAPI.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
enum Route {
    Manual {
        provider: Provider,
        endpoint: String,
        model: String,
        key: String,
    },
    Switch {
        app: String,
        id: String,
        name: String,
        endpoint: String,
        model: String,
    },
}

impl Route {
    fn manual(provider: Provider, settings: &Settings) -> Self {
        Self::Manual {
            provider,
            endpoint: settings.endpoint.clone(),
            model: settings.model.clone(),
            key: settings.key.clone(),
        }
    }

    fn settings(&self) -> Option<(Provider, Settings)> {
        match self {
            Self::Manual {
                provider,
                endpoint,
                model,
                key,
            } => Some((
                *provider,
                Settings {
                    endpoint: endpoint.clone(),
                    model: model.clone(),
                    key: key.clone(),
                },
            )),
            Self::Switch { .. } => None,
        }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
enum Stream {
    Independent(Route),
    Shared { chat: Route, override_model: String },
}

// Keep the strongest evidence for a given route. Reconnecting does not
// invalidate an earlier successful test of the very same configuration.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(in crate::desktop) enum Success {
    Connected,
    Reply,
    Tested,
}

impl Success {
    fn history(self) -> Check {
        match self {
            Self::Connected => Check::ConnectedBefore,
            Self::Reply => Check::RepliedBefore,
            Self::Tested => Check::Previous,
        }
    }
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
struct Saved {
    chat: Option<Route>,
    #[serde(default)]
    chat_suspended: bool,
    results: std::collections::BTreeMap<Capability, Success>,
    stream: Option<Stream>,
    prefs: Option<(bool, (bool, bool))>,
}

#[derive(Default)]
pub(super) struct Store {
    path: Option<PathBuf>,
    saved: Saved,
    error: Option<String>,
    blocked: bool,
    confirm_clear: bool,
}

impl Store {
    fn load(path: PathBuf) -> Self {
        let mut store = Self {
            path: Some(path.clone()),
            ..Self::default()
        };
        let loaded = (|| -> Result<Saved> {
            let Some(bytes) = vault::read(&path)? else {
                return Ok(Saved::default());
            };
            let (version, saved): (u8, Saved) =
                serde_json::from_slice(&bytes).context("本机模型配置格式异常")?;
            ensure!(version == 1, "本机模型配置版本不兼容");
            Ok(saved)
        })();
        match loaded {
            Ok(saved) => store.saved = saved,
            Err(e) => {
                store.blocked = true;
                store.error = Some(format!("{e}。已暂停自动保存，保留原文件。"));
            }
        }
        store
    }

    fn commit(&mut self, next: Saved) {
        let Some(path) = &self.path else { return };
        if self.blocked || (self.saved == next && self.error.is_none()) {
            return;
        }
        let result = serde_json::to_vec(&(1u8, &next))
            .context("无法编码本机模型配置")
            .and_then(|bytes| vault::write(path, &bytes));
        match result {
            Ok(()) => {
                self.saved = next;
                self.error = None;
                self.confirm_clear = false;
            }
            Err(e) => self.error = Some(format!("{e}。新配置尚未保存。")),
        }
    }

    fn clear(&mut self) -> Result<()> {
        let path = self.path.as_deref().context("找不到本机配置目录")?;
        vault::remove(path)?;
        self.saved = Saved::default();
        self.blocked = false;
        self.error = None;
        self.confirm_clear = false;
        Ok(())
    }
}

fn personal_path() -> Result<PathBuf> {
    let path = crate::desktop::settings_path()
        .context("找不到本机配置目录")?
        .with_file_name("models.dat");
    ensure!(path.is_absolute(), "本机配置目录必须是绝对路径");
    // Also catch a junction pointing back into the checkout. Never use the
    // working directory as a fallback for an unavailable user profile.
    let existing = path
        .parent()
        .and_then(|p| p.ancestors().find(|a| a.is_dir()))
        .context("本机配置目录不可用")?
        .canonicalize()?;
    if let Ok(root) = Path::new(env!("CARGO_MANIFEST_DIR")).canonicalize() {
        ensure!(
            !existing.starts_with(root),
            "本机模型配置不能保存在源码目录内"
        );
    }
    Ok(path)
}

impl App {
    fn chat_route(&self) -> Option<Route> {
        if self.manual_models() {
            return Some(Route::manual(self.models.chat_provider, &self.settings));
        }
        let p = self
            .models
            .bound
            .as_ref()
            .filter(|p| self.cc_bound() && !p.insecure)?;
        let (app, id) = p.memory_partition();
        Some(Route::Switch {
            app: app.into(),
            id: id.into(),
            name: p.name.clone(),
            endpoint: p.endpoint.clone(),
            model: p.model.clone(),
        })
    }

    fn stream_route(&self) -> Option<Stream> {
        if self.separate_stream() {
            Some(Stream::Independent(Route::manual(
                self.models.provider,
                &self.watch.settings,
            )))
        } else {
            Some(Stream::Shared {
                chat: self.chat_route()?,
                override_model: self.models.realtime_model.clone(),
            })
        }
    }

    pub(in crate::desktop) fn remember_model(&mut self, which: Capability, success: Success) {
        if self.models.personal.path.is_none() {
            return;
        }
        let mut next = self.models.personal.saved.clone();
        next.prefs = Some((self.auto_attach, self.local_model_preferences()));
        if which == Capability::Stream {
            let Some(route) = self.stream_route() else {
                return;
            };
            if matches!(route, Stream::Shared { .. }) {
                next.chat_suspended = false;
            }
            if next.stream.as_ref() != Some(&route) {
                next.results.remove(&which);
            }
            next.stream = Some(route);
        } else {
            let Some(route) = self.chat_route() else {
                return;
            };
            next.chat_suspended = false;
            if next.chat.as_ref() != Some(&route) {
                next.chat = Some(route);
                next.results.retain(|&c, _| c == Capability::Stream);
            }
        }
        next.results
            .entry(which)
            .and_modify(|prior| *prior = success.max(*prior))
            .or_insert(success);
        self.models.personal.commit(next);
    }

    // "仅本地" and an explicit disconnect revoke the active HTTP route.
    // Keep the last successful credentials as a draft, never as an active
    // network destination on the next launch.
    pub(super) fn suspend_saved_chat(&mut self) {
        let mut next = self.models.personal.saved.clone();
        next.chat_suspended = true;
        self.models.personal.commit(next);
    }

    pub(in crate::desktop) fn save_model_preferences(&mut self) {
        let mut next = self.models.personal.saved.clone();
        next.prefs = Some((self.auto_attach, self.local_model_preferences()));
        self.models.personal.commit(next);
    }

    pub(in crate::desktop) fn restore_personal_models(&mut self) {
        // A legacy settings.json only contains the address and model name.
        // It is safe to show as a draft. Do not probe it during startup.
        self.models.reset_http_checks();
        self.models.stream_check = Check::Idle;
        match personal_path() {
            Ok(path) => self.restore_from(path),
            Err(e) => {
                self.models.personal.error = Some(format!("{e}。无法在本机保存模型配置。"));
            }
        }
    }

    fn restore_from(&mut self, path: PathBuf) {
        self.models.personal = Store::load(path);
        let saved = self.models.personal.saved.clone();
        if let Some((attach, (enabled, parallel))) = saved.prefs {
            self.auto_attach = attach;
            self.restore_local_model_preferences(enabled, parallel);
        }
        if saved.chat.is_none()
            && saved.stream.is_none()
            && !saved.chat_suspended
            && !self.models.personal.blocked
        {
            return;
        }
        // Never run paid capability probes, capture, or arm input on reload.
        self.models.reset_http_checks();
        self.models.stream_check = Check::Idle;
        self.settings = Settings::default();
        self.models.source = Source::Local;
        self.models.bound = None;
        let shared = match &saved.stream {
            Some(Stream::Shared { chat, .. }) => Some(chat),
            _ => None,
        };
        if let Some(route) = saved.chat.as_ref().or(shared) {
            if let Some((provider, settings)) = route.settings() {
                self.settings = settings;
                self.models.chat_provider = provider;
                if !saved.chat_suspended {
                    self.models.source = Source::Manual;
                }
            } else if !saved.chat_suspended
                && let Route::Switch {
                    app,
                    id,
                    name,
                    endpoint,
                    model,
                } = route
            {
                self.models.source = Source::Switch;
                if let Some(index) = self.models.profiles.iter().position(|p| {
                    !p.insecure
                        && p.memory_partition() == (app.as_str(), id.as_str())
                        && p.name == *name
                        && p.endpoint == *endpoint
                        && p.model == *model
                }) {
                    self.models.selected = index;
                    self.models.bound = Some(self.models.profiles[index].clone());
                } else {
                    self.models.personal.error =
                        Some("已保存的 CC Switch 配置变更或不可用，请重新接入。".into());
                }
            }
            if self.has_model() {
                for (&which, &success) in &saved.results {
                    if which != Capability::Stream {
                        *self.models.check_mut(which) = success.history();
                    }
                }
            }
        }
        let Some(stream) = saved.stream else { return };
        let independent = match stream {
            Stream::Independent(route) => route.settings(),
            Stream::Shared { .. } if saved.chat_suspended => return,
            Stream::Shared {
                chat,
                override_model,
            } if self.chat_route().as_ref() == Some(&chat) => {
                self.models.realtime_model = override_model;
                None
            }
            // The user subsequently verified a different HTTP model. Keep
            // the original WebSocket credentials isolated from the new one.
            Stream::Shared {
                chat,
                override_model,
            } => {
                let Some((_, mut settings)) = chat.settings() else {
                    return;
                };
                let Some(url) = cc_switch::realtime_endpoint(&settings.endpoint) else {
                    return;
                };
                settings.endpoint = url;
                if !override_model.trim().is_empty() {
                    settings.model = override_model;
                }
                Some((Provider::OpenAi, settings))
            }
        };
        if let Some((provider, settings)) = independent {
            self.models.provider = provider;
            self.watch.settings = settings;
            self.models.custom_realtime = provider == Provider::OpenAi;
        }
        if let Some(status) = saved.results.get(&Capability::Stream) {
            self.models.stream_check = status.history();
        }
    }

    pub(super) fn saved_controls(&mut self, ui: &mut eframe::egui::Ui) {
        let enabled = self.watch.live.is_none()
            && !self.busy()
            && !Capability::ALL
                .into_iter()
                .any(|c| self.models.check(c).running());
        let store = &mut self.models.personal;
        if let Some(error) = &store.error {
            ui.colored_label(super::ACCENT, error);
        }
        let saved = match (store.saved.chat.is_some(), store.saved.stream.is_some()) {
            (true, true) => "已保存上次成功的问答和实时配置",
            (true, false) => "已保存上次成功的问答配置",
            (false, true) => "已保存上次成功的实时配置",
            (false, false) => "验证成功后自动保存",
        };
        if store.saved.chat_suspended && store.saved.chat.is_some() {
            ui.colored_label(super::MUTED, "已停用问答接入，重启后保持仅本地。");
        }
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(super::MUTED, format!("{saved} · Windows 当前用户加密"))
                .on_hover_text("配置位于 %LOCALAPPDATA%\\Xideng\\models.dat。只保留成功的配置，失败不会覆盖。启动时不会自动推流或授权操作。");
            if store.confirm_clear {
                if ui.add_enabled(enabled, eframe::egui::Button::new("确认清除")).clicked() {
                    if let Err(e) = store.clear() {
                        store.error = Some(e.to_string());
                    } else {
                        self.notice = "已清除本机加密记录。本次连接信息仍在内存，下次成功验证后会重新保存。".into();
                    }
                }
                if ui.small_button("取消").clicked() { store.confirm_clear = false; }
            } else if (store.saved != Saved::default() || store.blocked) &&
                ui.add_enabled(enabled, eframe::egui::Button::new("清除保存")).clicked() {
                store.confirm_clear = true;
            }
        });
    }
}
