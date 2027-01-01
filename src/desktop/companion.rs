//! The desktop is the authority for scope, lifetime and delivery. Pi receives
//! a frozen, read-only projection of one turn, never the caption list.
use super::{ACCENT, App, MUTED, Mood, Snapshot, egui, settings_path};
use anyhow::{Context, Result};
use azeroth_companion::{
    companion_state::{self, CompanionState, Moment},
    knowledge::{self, GameInfo},
    memory::{Insight, Memory, Notebook, Scope, Trace},
    model::{self, Recognition},
    pi::{SharedContext, TurnContext},
    session_state::FrameStamp,
    timeline::{Change, ReviewQuery, Timeline, TimelineView},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

mod initiative;
mod reflection;
use initiative::Initiative;
use reflection::Reflection;

/// Offline smoke test for the actual packaged executable, including an
/// out-of-process tool call and a new SQLite connection. No devices or keys.
pub(super) fn probe() -> Result<()> {
    let mut companion = Companion::new();
    let binding = companion.binding(model::GAME, "probe");
    companion.record(&binding, "我今晚想去赤脊山", "好。");
    let question = "还记得我今晚的计划吗？";
    let context = companion.context("probe", &binding, question, None, false, &[]);
    let mut turn = azeroth_companion::pi::Turn::begin(context, "qa", question, 0)?;
    anyhow::ensure!(turn.plan().supplement.contains("赤脊山"), "Pi 缺少玩家计划");
    turn.tools(&[
        json!({"id":"probe","name":"search_knowledge","arguments":{"query":"黑石勇士"}}),
    ])?;
    anyhow::ensure!(
        turn.plan().results[0]["text"]
            .as_str()
            .is_some_and(|s| s.contains("黑石勇士")),
        "游戏包查询失败"
    );
    anyhow::ensure!(turn.finish("已核对")? == "已核对", "Pi 无法完成问答");
    companion.record(
        &binding,
        "我喜欢探索，回头再聊暴风城监狱的故事。",
        "留到下次聊。",
    );
    for i in 0..7 {
        companion.record(&binding, &format!("另一件事{i}"), "好。");
    }
    let follow = "接着上次没聊完的说。";
    let context = companion.context("probe", &binding, follow, None, false, &[]);
    let turn = azeroth_companion::pi::Turn::begin(context, "qa", follow, 0)?;
    let prompt = &turn.plan().supplement;
    anyhow::ensure!(
        prompt.contains("instance:34")
            && prompt.contains("我喜欢探索")
            && prompt.contains("故事背景")
            && !prompt.contains("回头再聊暴风城监狱"),
        "Pi 未能续接旧话题"
    );
    turn.finish("聊聊监狱暴动。")?;
    reflection::probe()?;
    initiative::probe()
}

#[derive(Clone)]
pub(super) struct Binding {
    scope: Scope,
    identified: bool,
}

struct NoteView {
    scope: Scope,
    player: Vec<(String, String)>,
    guesses: Vec<Insight>,
    feedback: Vec<String>,
    traces: Vec<(Trace, u32)>,
    confirm_reset: bool,
}

fn trace_controls(ui: &mut egui::Ui, traces: &[(Trace, u32)], saved: bool) -> Option<Trace> {
    let mut remove = None;
    egui::CollapsingHeader::new(format!("Pi 话题线索 · {} 条", traces.len()))
        .id_salt("pi-trace-review")
        .show(ui, |ui| {
            let layers = if saved { "会话和跨局" } else { "会话" };
            ui.colored_label(
                MUTED,
                format!("近 90 天 · 移除只影响当前档案的{layers}线索，保留偏好、目标和反馈。"),
            );
            egui::ScrollArea::vertical()
                .id_salt("pi-traces")
                .max_height(235.)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for (i, (trace, days)) in traces.iter().enumerate() {
                        if i > 0 {
                            ui.separator();
                        }
                        let domain = if trace.daily { "日常" } else { "游戏" };
                        let age = if *days == 0 {
                            "近 24 小时".into()
                        } else {
                            format!("{days} 天前")
                        };
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(&trace.label);
                            ui.colored_label(MUTED, format!("{domain} · {age}"));
                        });
                        ui.horizontal_wrapped(|ui| {
                            if let Some(link) = &trace.link {
                                ui.label(format!("关联 · {link}"));
                            }
                            if let Some(anchor) = &trace.anchor
                                && Some(anchor) != trace.link.as_ref()
                            {
                                ui.label(format!("提及 · {anchor}"));
                            }
                            if ui.small_button("移除线索").clicked() {
                                remove = Some(trace.clone());
                            }
                        });
                    }
                });
        });
    remove
}

pub(super) struct Companion {
    pub state: CompanionState,
    pub(super) timeline: Timeline,
    session: Memory,
    reflection: Reflection,
    initiative: Initiative,
    saved: Option<Memory>,
    use_saved: bool,
    confirm_forget: bool,
    forget_scope: Option<Scope>,
    notes: Option<NoteView>,
    profile: String,
    search: String,
    show_spoilers: bool,
    spoiler_result: Option<knowledge::SearchReport>,
    games: Vec<GameInfo>,
    pub milestones: bool,
    tools: bool,
    pub live: Option<SharedContext>,
    pub live_question: Option<(String, Binding)>,
    pub event: Option<Moment>,
    queued: Option<(Instant, Moment)>,
    history_scope: Option<Scope>,
    anonymous_session: u64,
    error: Option<String>,
}

fn fingerprint(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Companion {
    pub fn new() -> Self {
        Self {
            state: CompanionState::default(),
            timeline: Timeline::default(),
            session: Memory::in_memory().expect("SQLite memory"),
            reflection: Reflection::default(),
            initiative: Initiative::default(),
            saved: None,
            use_saved: false,
            confirm_forget: false,
            forget_scope: None,
            notes: None,
            profile: String::new(),
            search: String::new(),
            show_spoilers: false,
            spoiler_result: None,
            games: knowledge::games(),
            milestones: true,
            tools: true,
            live: None,
            live_question: None,
            event: None,
            queued: None,
            history_scope: None,
            anonymous_session: 0,
            error: None,
        }
    }

    pub fn source(&self, game: &str) -> String {
        self.games
            .iter()
            .find(|g| g.game == game)
            .map(|g| format!("知识包声明 · {} / {} · {}", g.version, g.revision, g.source))
            .unwrap_or_default()
    }

    fn disk() -> Result<Memory> {
        let path = settings_path()
            .context("找不到本地资料目录")?
            .with_file_name("companion.sqlite3");
        Memory::open(&path)
    }

    pub fn binding(&self, game: &str, destination: &str) -> Binding {
        let player = self.state.character(Instant::now()).unwrap_or("");
        let profile = self.profile.trim();
        let identified = !player.is_empty() || !profile.is_empty();
        // Never move an unidentified player's history to a new capture or character.
        let identity = if identified {
            fingerprint(&json!([profile, player]).to_string())
        } else {
            format!("local-{}", self.anonymous_session)
        };
        Binding {
            scope: Scope::new(game, &identity, &fingerprint(destination)),
            identified,
        }
    }

    pub fn context(
        &self,
        model: &str,
        binding: &Binding,
        query: &str,
        recognition: Option<&Recognition>,
        voice: bool,
        history: &[super::Turn],
    ) -> TurnContext {
        if let Some(context) = self.dialogue_context(model, binding, query, voice) {
            return context;
        }
        let mut scene = Vec::new();
        let level = self
            .state
            .player(Instant::now())
            .map(|p| format!("{}级", p.level));
        if let Some(r) = recognition {
            if let Some(zone) = self.state.zone(Instant::now()) {
                scene.push(zone);
            }
            scene.extend(r.matches.iter().take(8).map(|e| e.name.as_str()));
            scene.extend(level.as_deref());
        }
        let mut book = self.notebook(binding);
        for turn in history.iter().rev().take(3) {
            book.omit_exchange(&turn.question, &turn.answer);
        }
        let memory = book.context(query, &scene);
        let observed = recognition
            .map(|r| {
                json!({
                    "当前实体":r.entities(),
                    "已确认大地图": self.state.zone(Instant::now()),
                    "已确认等级": self.state.player(Instant::now()).map(|p|p.level)
                })
            })
            .unwrap_or(Value::Null);
        TurnContext {
            game: binding.scope.game().into(),
            model: model.into(),
            observed,
            memory,
            voice,
            reply_locale: None,
            tools_enabled: self.tools,
            dialogue: None,
            decision: None,
        }
    }

    pub fn select_history(&mut self, binding: &Binding) -> bool {
        let different = self.history_scope.as_ref() != Some(&binding.scope);
        self.history_scope = Some(binding.scope.clone());
        different
    }

    pub fn record(&mut self, binding: &Binding, question: &str, answer: &str) {
        self.notes = None;
        let resumed = self.notebook(binding).resumed(question);
        for db in [
            Some(&self.session),
            self.saved.as_ref().filter(|_| binding.identified),
        ]
        .into_iter()
        .flatten()
        {
            if let Err(e) = db
                .record_turn(&binding.scope, question, answer)
                .and_then(|()| {
                    if let Some(label) = &resumed
                        && !answer.trim().is_empty()
                        && answer != "略"
                    {
                        db.resume(&binding.scope, label)?;
                    }
                    Ok(())
                })
            {
                self.error = Some(format!("写入记忆失败 · {e}"));
            }
        }
    }

    pub fn remember(&mut self, text: &str) {
        self.initiative.spoke(Instant::now(), text);
        self.state.remember(Instant::now(), text);
    }

    pub(super) fn abandon_chat_reply(&mut self) {
        self.initiative.abandon_reply();
    }

    pub fn revoke_model(&mut self) {
        self.initiative.disable();
        self.reflection.disable();
        self.notes = None;
        self.forget_scope = None;
        self.use_saved = false;
        self.history_scope = None;
        self.live_question = None;
        self.queued = None;
        if let Err(e) = self.session.clear() {
            self.error = Some(e.to_string());
        }
    }

    pub fn clear_session(&mut self) {
        self.timeline.reset();
        self.show_spoilers = false;
        self.spoiler_result = None;
        self.initiative.reset();
        self.discard_reflection();
        self.notes = None;
        self.forget_scope = None;
        self.use_saved = false;
        self.state = CompanionState::default();
        self.history_scope = None;
        self.queued = None;
        self.live_question = None;
        self.event = None;
        self.live = None;
        if let Err(e) = self.session.clear() {
            self.error = Some(e.to_string());
        }
    }

    pub fn reset_capture(&mut self) {
        self.timeline.reset();
        self.show_spoilers = false;
        self.spoiler_result = None;
        self.initiative.reset();
        self.discard_reflection();
        self.anonymous_session = self.anonymous_session.wrapping_add(1);
        self.state.reset_capture();
        self.queued = None;
        self.live_question = None;
        self.event = None;
    }

    fn readable_saved(&self, binding: &Binding) -> Option<&Memory> {
        self.saved
            .as_ref()
            .filter(|_| self.use_saved && binding.identified)
    }

    fn permitted_stores(&self, binding: &Binding) -> impl Iterator<Item = &Memory> {
        std::iter::once(&self.session).chain(self.readable_saved(binding))
    }

    fn recent(&self, binding: &Binding, topic: &str, seconds: u64) -> bool {
        self.permitted_stores(binding).any(|db| {
            db.has_recent_topic(&binding.scope, topic, seconds)
                .unwrap_or(false)
        })
    }

    pub(super) fn notebook(&self, binding: &Binding) -> Notebook {
        self.session
            .notebook(&binding.scope, self.readable_saved(binding))
            .unwrap_or_default()
    }

    fn show_notes(&mut self, binding: &Binding) {
        let book = self.notebook(binding);
        // This is a snapshot, never a per-frame database query. Do not
        // enumerate older goals, conversation turns or unapproved layers.
        let mut traces = self
            .session
            .review_traces(&binding.scope, self.readable_saved(binding))
            .unwrap_or_else(|error| {
                self.error = Some(format!("读取话题线索失败 · {error}"));
                Vec::new()
            });
        let names = [
            self.profile.trim(),
            self.state.character(Instant::now()).unwrap_or("").trim(),
        ];
        traces.retain(|(trace, _)| {
            std::iter::once(&trace.label)
                .chain(&trace.link)
                .chain(&trace.anchor)
                .all(|word| {
                    names
                        .iter()
                        .all(|name| name.is_empty() || !word.contains(name))
                })
        });
        self.notes = Some(NoteView {
            scope: binding.scope.clone(),
            player: book.player_notes(),
            guesses: book.insights(),
            feedback: book.feedback().summary(),
            traces,
            confirm_reset: false,
        });
    }

    fn remove_trace(&mut self, binding: &Binding, trace: &Trace) -> Result<()> {
        self.initiative.reset();
        let result = self
            .permitted_stores(binding)
            .try_for_each(|db| db.remove_trace(&binding.scope, trace));
        self.show_notes(binding);
        result
    }

    fn dismiss(&mut self, binding: &Binding, mut guess: Insight) -> Result<()> {
        self.initiative.reset();
        self.discard_reflection();
        guess.text.clear();
        guess.anchor.clear();
        let changes = [guess];
        self.session.apply_insights(&binding.scope, &changes)?;
        if let Some(db) = self.saved.as_ref().filter(|_| binding.identified) {
            db.apply_insights(&binding.scope, &changes)?;
        }
        self.show_notes(binding);
        Ok(())
    }

    #[cfg(test)]
    fn fact(&self, binding: &Binding, slot: &str) -> Option<String> {
        self.notebook(binding).fact(slot).map(str::to_owned)
    }

    fn allow(&self, binding: &Binding, text: &str) -> bool {
        if !self.state.allow_proactive(Instant::now(), text) {
            return false;
        }
        let notes = self.notebook(binding);
        if notes.blocks(text) {
            return false;
        }
        let labels = companion_state::topics(text);
        if labels.contains(&"询问计划") && notes.quiet() {
            return false;
        }
        if labels
            .iter()
            .any(|label| matches!(*label, "单拉练级" | "黑石勇士进度" | "狗头人进度"))
            && notes.fact("战斗建议") == Some("不主动提")
        {
            return false;
        }
        !labels.iter().any(|label| self.recent(binding, label, 600))
    }
}

impl App {
    pub(super) fn game_name(&self) -> &str {
        self.companion
            .games
            .iter()
            .find(|game| game.game == self.options.game)
            .map_or("未载入", |game| game.name.as_str())
    }

    fn current_timeline_sample(
        &self,
        now: Instant,
        limit: usize,
    ) -> (TimelineView, Option<FrameStamp>) {
        let Some(frame) = super::current_snapshot(self.session.as_ref(), self.snapshot.as_deref())
        else {
            return (TimelineView::default(), None);
        };
        let stamp = FrameStamp {
            capture_id: frame.capture_id,
            seq: frame.seq,
            observed_at: frame.time,
            size: frame.frame_size,
        };
        let view = self
            .companion
            .timeline
            .view_for(now, stamp, &self.options.game, limit);
        let stamp = view.game.is_some().then_some(stamp);
        (view, stamp)
    }

    fn current_timeline(&self, now: Instant, limit: usize) -> TimelineView {
        self.current_timeline_sample(now, limit).0
    }

    pub(super) fn one_turn_review_context(
        &self,
        model: String,
        voice: bool,
    ) -> (TurnContext, Option<FrameStamp>, String) {
        let now = Instant::now();
        let (view, stamp) = self.current_timeline_sample(now, 8);
        let quick = ReviewQuery::Overview.answer(&view, now);
        (
            TurnContext {
                game: self.options.game.clone(),
                model,
                observed: json!({"近期观测":view.model_evidence(now)}),
                voice,
                // No conversation, notebook or arbitrary tools. The host still
                // supplies its ordinary initial knowledge lookup as evidence.
                tools_enabled: false,
                ..TurnContext::default()
            },
            stamp,
            quick,
        )
    }

    pub(super) fn timeline_view(&self, ui: &mut egui::Ui) {
        let now = Instant::now();
        let view = self.current_timeline(now, 8);
        ui.colored_label(
            MUTED,
            "本机问答：最近观测复盘；模型分析：结合近期观测：具体问题（仅本轮摘要，不附图）。",
        );
        if view.game.is_none() {
            ui.colored_label(MUTED, "暂无跨帧确认记录。");
            return;
        }
        if !view.identified {
            ui.colored_label(MUTED, "角色未确认 · 仅显示当前观测区间的地点。");
        }
        let age = |at: Instant| now.saturating_duration_since(at).as_secs();
        if let Some(zone) = view.last_zone {
            ui.label(format!(
                "上次确认地点 · {}（{} 秒前）",
                zone.value,
                age(zone.stamp.observed_at)
            ));
        } else {
            ui.colored_label(MUTED, "地点 · 未确认");
        }
        if let Some(level) = view.last_level {
            ui.label(format!(
                "上次确认等级 · {}（{} 秒前）",
                level.value,
                age(level.stamp.observed_at)
            ));
        } else {
            ui.colored_label(MUTED, "等级 · 未确认");
        }
        if view.events.is_empty() {
            ui.colored_label(MUTED, "最近没有确认到地点或等级变化。");
        }
        for event in view.events {
            let summary = match event.change {
                Change::Map { from, to } => format!("地图：{from} → {to}"),
                Change::Level { from, to } => format!("等级读数：{from} → {to}"),
            };
            ui.label(format!("{} 秒前 · {summary}", age(event.after.observed_at)));
        }
        ui.colored_label(
            MUTED,
            "本机最近 120 秒 · 同一连续观测区间 · 不代表当前战斗结果",
        );
    }

    pub(super) fn knowledge_search(&mut self, ui: &mut egui::Ui) {
        let agent = &mut self.companion;
        if ui
            .checkbox(&mut agent.show_spoilers, "本次会话允许查看剧透（仅本机）")
            .changed()
            && !agent.show_spoilers
        {
            agent.spoiler_result = None;
        }
        ui.colored_label(MUTED, "默认不展示已标记剧透。开启后输入或说“剧透：名称”，结果仅在本面板显示，不交给模型或语音播报。");
        if agent.show_spoilers
            && let Some(report) = &agent.spoiler_result
        {
            ui.separator();
            ui.horizontal(|ui| {
                ui.colored_label(ACCENT, "本机剧透结果");
            });
            Self::render_knowledge_report(ui, report);
            ui.separator();
        }
        ui.add(
            egui::TextEdit::singleline(&mut agent.search)
                .margin(egui::Margin::symmetric(10, 9))
                .desired_width(f32::INFINITY)
                .char_limit(100)
                .hint_text(egui::RichText::new("搜索地点、任务、技能或配方").color(MUTED)),
        );
        let query = agent.search.trim();
        if !query.is_empty() {
            let scope = knowledge::scope(&self.options.game);
            let report = match knowledge::spoiler_query(query) {
                Some(_) if !agent.show_spoilers => {
                    ui.colored_label(MUTED, "请先开启本机剧透查看。");
                    return;
                }
                Some(query) => {
                    scope.search_local(query, 4, None, None, knowledge::Disclosure::SpoilersOnly)
                }
                None => scope.search(query, 4),
            };
            Self::render_knowledge_report(ui, &report);
        }
    }

    fn render_knowledge_report(ui: &mut egui::Ui, report: &knowledge::SearchReport) {
        match report.status {
            knowledge::SearchStatus::Ambiguous => {
                ui.colored_label(MUTED, "发现同名资料，请核对 ID 或任务详情。");
            }
            knowledge::SearchStatus::Matched => {}
            knowledge::SearchStatus::UnknownGame => {
                ui.colored_label(MUTED, "未载入此游戏的知识包。");
            }
            _ => {
                ui.colored_label(MUTED, "当前知识包里没有匹配的资料。");
            }
        }
        for item in &report.matches {
            ui.hyperlink_to(format!("{} · {}  ↗", item.name, item.id), &item.source);
            ui.label(&item.hint);
        }
        if let Some(info) = &report.pack {
            ui.label(
                egui::RichText::new(format!("知识包声明 · {} / {}", info.version, info.revision))
                    .color(MUTED)
                    .size(12.),
            );
        }
    }

    /// Explicit factual review consumes the very same bounded local view as
    /// the panel. A manually attached image remains on its regular route.
    pub(super) fn try_local_review_question(
        &mut self,
        context: &egui::Context,
        question: &str,
        attached: bool,
        voice_end: Option<Instant>,
    ) -> bool {
        if attached {
            return false;
        }
        let Some(query) = ReviewQuery::parse(question) else {
            return false;
        };
        self.cancel_agent_answer();
        self.interrupt_agent();
        self.stop_speech();
        self.pending_caption = None;
        self.first_audio = None;
        self.network.clear();
        let now = Instant::now();
        let answer = query.answer(&self.current_timeline(now, 32), now);
        self.caption("溪灯 · 近期观测", answer.clone());
        self.notice = "本机观测复盘，不发送问答模型、不加入记忆；播报遵循当前语音设置。".into();
        self.say_answer(context, answer, voice_end);
        true
    }

    /// Spoiler commands deliberately bypass dialogue, history, remote models,
    /// audio output, and automatic companion context.
    pub(super) fn try_local_spoiler_question(&mut self, question: &str, attached: bool) -> bool {
        let Some(query) = knowledge::spoiler_query(question) else {
            return false;
        };
        self.cancel_agent_answer();
        self.interrupt_agent();
        self.stop_speech();
        self.pending_caption = None;
        self.companion.spoiler_result = None;
        let outcome = if attached {
            "剧透查询只在本机进行，请去掉附图后重试。"
        } else if !self.companion.show_spoilers {
            "默认隐藏剧透。可在游戏资料面板开启本机剧透查看。"
        } else if query.is_empty() {
            "请使用“剧透：名称”指定要查看的故事。"
        } else {
            let report = knowledge::scope(&self.options.game).search_local(
                query,
                4,
                None,
                None,
                knowledge::Disclosure::SpoilersOnly,
            );
            self.companion.spoiler_result = Some(report);
            "请在游戏资料面板查看本机剧透查询结果。"
        };
        self.caption("溪灯 · 本机资料", outcome.into());
        self.notice = "本次查询未发送模型或语音服务，也不加入聊天记忆。".into();
        true
    }

    pub(super) fn agent_controls(&mut self, ui: &mut egui::Ui, stopped: bool) {
        use super::ui::section;

        let busy = self.busy() || self.watch.live.is_some();
        let can_reflect = self.has_model() || self.watch.live.is_some();
        let original = self.options.game.clone();
        let name = self.game_name().to_owned();
        let binding = self.comment_binding();
        let agent = &mut self.companion;
        let mut forget_current = false;
        let mut clear_feedback = false;
        let mut dismiss = None;
        let mut remove_trace = None;
        section(ui, "游戏资料", |ui| {
            ui.add_enabled_ui(stopped && !busy, |ui| {
                ui.horizontal_wrapped(|ui| {
                    egui::ComboBox::from_id_salt("knowledge-pack")
                        .selected_text(name)
                        .width(255.0)
                        .truncate()
                        .show_ui(ui, |ui| {
                            for game in &agent.games {
                                ui.selectable_value(
                                    &mut self.options.game,
                                    game.game.clone(),
                                    format!("{} · {}", game.name, game.version),
                                );
                            }
                        });
                    if ui.button("重新加载知识包").clicked() {
                        agent.show_spoilers = false;
                        agent.spoiler_result = None;
                        knowledge::reload();
                        agent.games = knowledge::games();
                        if !knowledge::supports(&self.options.game) {
                            self.options.game = model::GAME.into();
                        }
                    }
                });
            });
            if !stopped || busy {
                ui.colored_label(MUTED, "停止捕捉并等当前请求结束后，可切换游戏。");
            }
            let adapter = azeroth_companion::adapter::ReadOnlyAdapter::for_game(&self.options.game);
            let capability = match adapter.kind() {
                azeroth_companion::adapter::AdapterKind::WowForever => "永恒服布局及只读观测",
                azeroth_companion::adapter::AdapterKind::GenericPack => {
                    "通用知识包 · OCR 实体匹配（无永恒服 HUD 能力）"
                }
                _ => "未找到支持的游戏适配器",
            };
            ui.colored_label(
                MUTED,
                format!("只读适配器：{capability}。不自动识别客户端版本，不授权输入。"),
            );
            ui.colored_label(MUTED, r"知识包目录  %LOCALAPPDATA%\Xideng\knowledge");
            for error in knowledge::diagnostics() {
                ui.colored_label(ACCENT, error);
            }
            ui.add_enabled(
                !busy,
                egui::Checkbox::new(&mut agent.tools, "允许模型按需查询游戏资料和本轮上下文"),
            )
            .on_hover_text(
                "仅开放只读工具。关闭后，Pi 仍会按问题检索资料。工具调用可能增加一次模型请求。",
            );
        });
        section(ui, "陪玩偏好", |ui| {
            ui.checkbox(&mut agent.milestones, "升级庆祝和换图闲聊")
                .on_hover_text(
                    "本地观察使用简短提示。开启在线解说后用当前连接延续话题，可能产生额外请求。",
                );
            agent
                .initiative
                .controls(ui, can_reflect, agent.live.as_ref());
            agent.reflection.controls(ui, can_reflect);
            if !can_reflect {
                ui.colored_label(
                    MUTED,
                    "接入问答模型或开启在线解说后，可授权主动闲聊和后台归纳。",
                );
            }
        });
        section(ui, "跨局记忆", |ui| {
            if busy {
                ui.colored_label(MUTED, "结束当前请求或停止在线解说后，可管理记忆。");
            }
            ui.add_enabled_ui(!busy, |ui| {
                let mut persist = agent.saved.is_some();
                if ui
                    .checkbox(&mut persist, "在本机保存跨局记忆")
                    .on_hover_text("使用本机 SQLite 数据库，保存与读取分别授权。")
                    .changed()
                {
                    agent.initiative.reset();
                    agent.discard_reflection();
                    agent.use_saved = false;
                    agent.notes = None;
                    agent.saved = None;
                    if persist {
                        match Companion::disk() {
                            Ok(db) => {
                                agent.saved = Some(db);
                                agent.error = None;
                            }
                            Err(e) => agent.error = Some(format!("无法打开记忆库 · {e}")),
                        }
                    }
                }
                ui.colored_label(
                    MUTED,
                    "按角色和模型分别保存问答片段、目标、偏好、话题和闲聊反馈。关闭后仅使用会话记忆，已保存的数据仍会保留。",
                );
                if agent.saved.is_some() {
                    if ui
                        .checkbox(&mut agent.use_saved, "本次允许同一模型读取跨局记忆")
                        .changed()
                    {
                        agent.initiative.reset();
                        agent.discard_reflection();
                        agent.notes = None;
                    }
                    if ui
                        .add_enabled(
                            stopped,
                            egui::TextEdit::singleline(&mut agent.profile)
                                .desired_width(310.0)
                                .char_limit(48)
                                .hint_text("区服或档案名（可选，开捕捉前设置）"),
                        )
                        .changed()
                    {
                        agent.initiative.reset();
                        agent.discard_reflection();
                        agent.notes = None;
                    }
                    if agent.state.character(Instant::now()).is_none() && agent.profile.trim().is_empty() {
                        ui.colored_label(
                            ACCENT,
                            "尚未确认角色。填写档案名或确认角色前，只使用会话记忆。",
                        );
                    }
                }
                if ui.button("查看当前档案的记忆").clicked() {
                    agent.show_notes(&binding);
                }
                let reading_saved = agent.readable_saved(&binding).is_some();
                if let Some(NoteView {
                    scope,
                    player,
                    guesses,
                    feedback,
                    traces,
                    confirm_reset,
                }) = &mut agent.notes
                    && *scope == binding.scope
                {
                    ui.group(|ui| {
                        ui.strong("记忆小记");
                        if player.is_empty() && guesses.is_empty() && feedback.is_empty() && traces.is_empty() {
                            ui.colored_label(MUTED, "当前允许读取的记忆里，暂时没有可展示的内容。");
                        }
                        for (label, body) in player {
                            ui.label(format!("{label} · {body}"));
                        }
                        if !guesses.is_empty() {
                            ui.separator();
                            ui.colored_label(MUTED, "Pi 的推测可能有误，撤回后会保留你的原话。");
                            for guess in guesses {
                                let (label, body) = guess.note();
                                ui.horizontal_wrapped(|ui| {
                                    ui.colored_label(ACCENT, label);
                                    if ui.small_button("撤回推测").clicked() {
                                        dismiss = Some(guess.clone());
                                    }
                                });
                                ui.label(body);
                            }
                        }
                        if !traces.is_empty() {
                            ui.separator();
                            remove_trace = trace_controls(ui, traces, reading_saved);
                        }
                        if !feedback.is_empty() {
                            ui.separator();
                            ui.strong("闲聊反馈");
                            for item in feedback.iter() {
                                ui.label(item);
                            }
                            ui.colored_label(MUTED, "只影响主动闲聊。没有接话不会被当作讨厌这个话题。");
                            if *confirm_reset {
                                let prompt = if agent.saved.is_some() && binding.identified {
                                    "确认重置本档案的会话及跨局闲聊反馈"
                                } else {
                                    "确认重置本档案的会话闲聊反馈"
                                };
                                if ui.small_button(prompt).clicked() {
                                    clear_feedback = true;
                                }
                                if ui.small_button("取消重置").clicked() {
                                    *confirm_reset = false;
                                }
                            } else if ui.small_button("重置闲聊反馈…").clicked() {
                                *confirm_reset = true;
                            }
                        }
                        ui.colored_label(
                            MUTED,
                            "这里仅展示归纳结果。说“我改主意了”或“这个话题聊完了”可以更新记忆。",
                        );
                        if agent.forget_scope.as_ref() == Some(scope) {
                            let persistent = agent.saved.is_some() && binding.identified;
                            let prompt = if persistent {
                                "确认删除本档案的会话及跨局记忆"
                            } else {
                                "确认删除本档案的会话记忆"
                            };
                            if ui.small_button(prompt).clicked() {
                                forget_current = true;
                            }
                            if ui.small_button("保留").clicked() {
                                agent.forget_scope = None;
                            }
                        } else if ui.small_button("忘掉当前档案…").clicked() {
                            agent.forget_scope = Some(scope.clone());
                        }
                    });
                    if ui.small_button("收起小记").clicked() {
                        agent.notes = None;
                        agent.forget_scope = None;
                    }
                }
                if agent.confirm_forget {
                    ui.horizontal(|ui| {
                        if ui.small_button("确认删除全部跨局记忆").clicked() {
                            agent.initiative.reset();
                            agent.discard_reflection();
                            let result = match &agent.saved {
                                Some(db) => db.clear(),
                                None => Companion::disk().and_then(|db| db.clear()),
                            };
                            match result {
                                Ok(()) => {
                                    agent.use_saved = false;
                                    agent.error = None;
                                    agent.notes = None;
                                    self.notice = "已删除全部跨局记忆。".into();
                                }
                                Err(e) => agent.error = Some(e.to_string()),
                            }
                            agent.confirm_forget = false;
                        }
                        if ui.small_button("取消").clicked() {
                            agent.confirm_forget = false;
                        }
                    });
                } else if ui.small_button("删除跨局记忆…").clicked() {
                    agent.confirm_forget = true;
                }
            });
            if let Some(error) = &agent.error {
                ui.colored_label(ACCENT, error);
            }
        });
        if clear_feedback {
            match agent.clear_feedback(&binding) {
                Ok(()) => self.notice = "已重置本档案的闲聊反馈，保留对话和明确偏好。".into(),
                Err(e) => agent.error = Some(format!("未能完整重置闲聊反馈 · {e}")),
            }
        }
        if let Some(trace) = remove_trace {
            match agent.remove_trace(&binding, &trace) {
                Ok(()) => self.notice = format!("已移除「{}」的话题线索。", trace.label),
                Err(error) => agent.error = Some(format!("未能完整移除话题线索 · {error}")),
            }
        }
        if let Some(guess) = dismiss
            && let Err(error) = agent.dismiss(&binding, guess)
        {
            agent.error = Some(format!("未能完整撤回推测 · {error}"));
        }
        if forget_current {
            agent.initiative.reset();
            agent.discard_reflection();
            let result = agent.session.forget(&binding.scope).and_then(|()| {
                if let Some(db) = agent.saved.as_ref().filter(|_| binding.identified) {
                    db.forget(&binding.scope)?;
                }
                Ok(())
            });
            agent.notes = None;
            agent.forget_scope = None;
            match result {
                Ok(()) => {
                    // Do not reintroduce a deleted exchange through the direct
                    // model history, playback queue, or recent-caption fallback.
                    self.stop_speech();
                    self.history.clear();
                    self.captions.clear();
                    self.clear_transcript();
                    self.watch.last = None;
                    self.companion.state = Default::default();
                    self.companion.queued = None;
                    self.notice = "当前档案的记忆已清除。".into();
                }
                Err(e) => self.companion.error = Some(e.to_string()),
            }
        }
        if original != self.options.game {
            self.clear_companion_conversation();
            self.companion.profile.clear();
            self.companion.search.clear();
            self.companion.use_saved = false;
            self.disable_control("已切换游戏，操作已关闭。");
            self.stop_voice_input();
            self.notice = "已切换游戏知识包，请核对窗口和 OCR 区域。".into();
        }
    }

    pub(super) fn cancel_agent_answer(&mut self) {
        if self.pending_answer.take().is_none() {
            return;
        }
        self.request_id += 1;
        self.request_scope = Default::default();
        self.finish_question(false);
        self.stop_speech();
        self.end_request();
    }

    pub(super) fn interrupt_agent(&mut self) {
        self.companion.initiative.interrupt();
        if let Some(shared) = &self.companion.live {
            shared.set_automatic(false);
        }
        self.companion.queued = None;
        if self.watch.responding() && self.companion.event.is_none() {
            self.finish_question(false);
        }
        self.watch.interrupt();
        self.companion.live_question = None;
        self.companion.event = None;
        self.refresh_live_context();
    }

    pub(super) fn clear_companion_conversation(&mut self) {
        self.history.clear();
        self.companion.clear_session();
        self.first_audio = None;
        self.captions.clear();
        self.network.clear();
        self.pending_caption = None;
        self.clear_transcript();
        self.watch.last = None;
        self.gate = Default::default();
    }

    pub(super) fn live_context(&self, query: &str, voice: bool) -> (Binding, TurnContext) {
        self.live_context_for_sample(query, voice, false)
    }

    pub(super) fn live_context_for_sample(
        &self,
        query: &str,
        voice: bool,
        historical: bool,
    ) -> (Binding, TurnContext) {
        let (model, destination) = self.watch.route();
        let binding = self
            .companion
            .binding(&self.options.game, &self.memory_route(destination));
        // A speech-end historical sample is not necessarily the current OCR
        // scene, including the scene cues used by notebook retrieval.
        let observed = (!historical)
            .then(|| super::current_snapshot(self.session.as_ref(), self.snapshot.as_deref()))
            .flatten()
            .map(|f| &f.result);
        let mut context = self
            .companion
            .context(model, &binding, query, observed, voice, &[]);
        context.reply_locale = self.speech_locale();
        (binding, context)
    }

    pub(super) fn refresh_live_context(&self) {
        if let Some(shared) = &self.companion.live
            && self.companion.live_question.is_none()
            && self.companion.event.is_none()
        {
            shared.replace(self.live_context("", false).1);
        }
    }

    pub(super) fn comment_binding(&self) -> Binding {
        let destination = if self.watch.live.is_some() {
            self.watch.route().1.to_owned()
        } else if !self.has_model() {
            "offline-only".into()
        } else {
            let (name, url) = self.vision_destination();
            format!("{name}\n{url}")
        };
        self.companion
            .binding(&self.options.game, &self.memory_route(&destination))
    }

    pub(super) fn allow_comment(&self, text: &str) -> bool {
        self.can_narrate(Instant::now()) && self.companion.allow(&self.comment_binding(), text)
    }

    // UI accepted a final message. Never persist partial text, local-only
    // transcripts, draft vision answers, screen text or rejected actions.
    pub(super) fn remember_comment(&mut self, text: &str, marker: Option<&str>) {
        self.companion.remember(text);
        let binding = self.comment_binding();
        let mut labels = companion_state::topics(text);
        labels.extend(marker);
        for db in [
            Some(&self.companion.session),
            self.companion.saved.as_ref().filter(|_| binding.identified),
        ]
        .into_iter()
        .flatten()
        {
            if let Err(e) = db.delivered(&binding.scope, text) {
                self.companion.error = Some(e.to_string());
            }
            for tag in &labels {
                if let Err(e) = db.note_topic(&binding.scope, tag) {
                    self.companion.error = Some(e.to_string());
                }
            }
        }
        self.refresh_live_context();
    }

    pub(super) fn moment_line(&self, moment: &Moment) -> String {
        let binding = self.comment_binding();
        let book = self.companion.notebook(&binding);
        if let Moment::LevelUp { to, .. } = moment
            && let Some(line) = book.celebrate(*to)
        {
            return line;
        }
        if let Moment::MapChanged { to, .. } = moment {
            if let Some(line) = book.on_arrival(to) {
                if !self.companion.state.said_recently(Instant::now(), &line) {
                    return line;
                }
                return format!("到{to}了。");
            }
            if book.quiet()
                || self.companion.initiative.waiting()
                || self.companion.recent(&binding, "询问计划", 600)
            {
                return format!("到{to}了。");
            }
            if let Some(goal) = book.fact("计划").filter(|goal| !book.blocks(goal)) {
                if let Some(progress) = book.fact("当前进展") {
                    return format!(
                        "到{to}了。你刚说{}，这趟还接着做吗？",
                        progress.trim_start_matches('我')
                    );
                }
                return format!(
                    "到{to}了。你之前说{}，还按这个计划来吗？",
                    goal.trim_start_matches('我')
                );
            }
        }
        moment.fallback()
    }

    pub(super) fn observe_game(&mut self, ctx: &egui::Context, frame: &Snapshot) -> bool {
        let moment = self.companion.state.observe(
            frame.time,
            &frame.observation,
            &frame.result,
            frame.player.as_ref(),
        );
        if matches!(moment, Some(Moment::CharacterChanged)) {
            self.companion.timeline.reset();
            self.companion.initiative.reset();
            self.companion.discard_reflection();
            self.companion.anonymous_session = self.companion.anonymous_session.wrapping_add(1);
            self.stop_live();
            self.history.clear();
            self.gate = Default::default();
            self.watch.reset_picture();
            self.companion.live_question = None;
            self.companion.event = None;
            self.disable_control("角色已切换，操作授权已重置。");
            self.companion.queued = None;
            self.cancel_agent_answer();
            self.stop_speech();
            self.notice = "已切换角色，已重置本轮上下文和在线解说。".into();
            return true;
        }
        // Called only for a current, independently validated capture snapshot
        // in the production polling path. Do not use commentary cooldowns as
        // observation history; the timeline records verified field changes.
        self.companion.timeline.observe(
            Instant::now(),
            FrameStamp {
                capture_id: frame.capture_id,
                seq: frame.seq,
                observed_at: frame.time,
                size: frame.frame_size,
            },
            self.companion.anonymous_session,
            &self.companion.state,
            &frame.observation,
            &frame.result,
            frame.player.as_ref(),
        );
        self.observe_attention(frame);
        if !self.companion.milestones || self.companion.initiative.silent {
            self.companion.queued = None;
            return false;
        }
        if let Some(moment) = moment
            && !(matches!(self.companion.queued, Some((_, Moment::LevelUp { .. })))
                && matches!(moment, Moment::MapChanged { .. }))
        {
            self.companion.queued = Some((frame.time, moment));
        }
        let Some((since, moment)) = self.companion.queued.take() else {
            return false;
        };
        if frame.time.saturating_duration_since(since) > Duration::from_secs(45) {
            return false;
        }
        if frame.time > since {
            let still_relevant = match &moment {
                Moment::MapChanged { to, .. } => {
                    self.companion.state.zone(frame.time) == Some(to.as_str())
                }
                Moment::LevelUp { to, .. } => self
                    .companion
                    .state
                    .player(frame.time)
                    .is_some_and(|p| p.level == *to),
                Moment::CharacterChanged => false,
            };
            if !still_relevant {
                return false;
            }
        }
        if self.conversation_busy() || self.companion.initiative.focused(frame.time) {
            self.companion.queued = Some((since, moment));
            return true;
        }
        let key = moment.key();
        let binding = self.comment_binding();
        let (preference, cooldown) = match &moment {
            Moment::MapChanged { .. } => ("地点提醒", 90),
            Moment::LevelUp { .. } => ("等级提醒", 1800),
            Moment::CharacterChanged => return true,
        };
        let book = self.companion.notebook(&binding);
        if book.no_chatter()
            || self.companion.recent(&binding, &key, cooldown)
            || book.fact(preference) == Some("不主动提")
        {
            return true;
        }
        self.companion.initiative.cancel();
        let asked = self.companion.initiative.waiting()
            || self.companion.recent(&binding, "询问计划", 600)
            || book.quiet();
        // A change of zone isn't, by itself, an invitation to ask again.
        if let Moment::MapChanged { to, .. } = &moment
            && (book.blocks(to) || (asked && book.on_arrival(to).is_none()))
        {
            return true;
        }
        // Never treat a local observation as an explicit player question.
        if self.watch.live.is_some() {
            let prompt = match &moment {
                Moment::MapChanged { to, .. } if asked => format!(
                    "【溪灯事件】玩家刚到{to}。刚问过计划，别再追问。可以接着聊刚才的目标，没新内容就略过。"
                ),
                _ => format!("【溪灯事件】{}", moment.prompt()),
            };
            self.companion.event = Some(moment);
            self.ask_live(prompt, false, None, None);
        } else {
            let text = self.moment_line(&moment);
            self.remember_comment(&text, Some(&key));
            self.commentary(ctx, "溪灯  /  旅途", text, false);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Event, PendingAnswer, Turn};
    use super::*;
    use azeroth_companion::companion_state::PlayerReading;

    #[test]
    fn explicit_review_without_valid_capture_is_local_and_never_invents_history() {
        let mut app = App::new();
        let ui = egui::Context::default();
        app.speech = false;
        assert!(!app.try_local_review_question(&ui, "复盘：近期观测", true, None));
        assert!(!app.try_local_review_question(&ui, "刚才地图变化后怎么打", false, None));
        app.ask(&ui, "最近等级变化".into(), None);
        assert!(app.captions.last().unwrap().1.contains("无法确认"));
        assert!(app.history.is_empty() && app.pending_answer.is_none());
        assert_eq!(app.request_id, 0);
    }

    #[test]
    fn explicit_spoiler_queries_stay_local_and_clear_on_capture_reset() {
        let mut app = App::new();
        let ctx = egui::Context::default();
        app.options.game = model::GAME.into();
        assert!(!app.companion.show_spoilers);
        app.ask(&ctx, "剧透：洛克莫丹".into(), None);
        assert!(app.companion.spoiler_result.is_none());
        assert!(app.captions.last().unwrap().1.contains("默认隐藏剧透"));
        app.companion.show_spoilers = true;
        app.ask(&ctx, "剧透一下洛克莫丹".into(), None);
        let report = app.companion.spoiler_result.as_ref().unwrap();
        assert_eq!(report.matches[0].id, "story:loch-modan");
        assert!(report.matches[0].hint.contains("秘密会面的地方"));
        assert!(
            app.captions
                .iter()
                .all(|(_, text)| !text.contains("秘密会面的地方"))
        );
        assert!(
            app.pending_answer.is_none() && app.history.is_empty() && app.speaking_cancel.is_none()
        );
        assert_eq!(app.request_id, 0);
        let binding = app.comment_binding();
        let memory = app.companion.notebook(&binding).context("洛克莫丹", &[]);
        assert!(!memory.contains("秘密会面的地方"));
        app.companion.reset_capture();
        assert!(!app.companion.show_spoilers && app.companion.spoiler_result.is_none());
    }

    #[test]
    fn pi_worker_reads_sqlite_and_uses_the_selected_game_pack() -> Result<()> {
        probe()
    }

    #[test]
    fn trace_review_and_removal_apply_only_to_currently_permitted_stores() -> Result<()> {
        let mut c = Companion::new();
        c.saved = Some(Memory::in_memory()?);
        let trace = Trace {
            label: "雨声采样".into(),
            daily: true,
            link: Some("音乐".into()),
            anchor: Some("爵士".into()),
        };
        let unknown = c.binding(model::GAME, "model-A");
        c.saved
            .as_ref()
            .unwrap()
            .remember_trace(&unknown.scope, &trace)?;
        c.use_saved = true;
        c.show_notes(&unknown);
        assert!(c.notes.as_ref().unwrap().traces.is_empty());
        c.profile = "测试服".into();
        let current = c.binding(model::GAME, "model-A");
        c.use_saved = false;
        let only_on_disk = Trace {
            label: "老唱片".into(),
            ..trace.clone()
        };
        c.saved
            .as_ref()
            .unwrap()
            .remember_trace(&current.scope, &only_on_disk)?;
        c.saved
            .as_ref()
            .unwrap()
            .remember_trace(&current.scope, &trace)?;
        c.session.remember_trace(&current.scope, &trace)?;
        c.show_notes(&current);
        assert_eq!(c.notes.as_ref().unwrap().traces.len(), 1);
        c.remove_trace(&current, &trace)?;
        assert!(c.notes.as_ref().unwrap().traces.is_empty());
        c.use_saved = true;
        c.show_notes(&current);
        assert_eq!(c.notes.as_ref().unwrap().traces.len(), 2);
        c.session.remember_trace(&current.scope, &trace)?;
        c.show_notes(&current);
        assert_eq!(c.notes.as_ref().unwrap().traces.len(), 2);
        c.remove_trace(&current, &trace)?;
        let rows = &c.notes.as_ref().unwrap().traces;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0.label, only_on_disk.label);
        assert!(c.session.review_traces(&current.scope, None)?.is_empty());
        let other = c.binding(model::GAME, "model-B");
        c.show_notes(&other);
        assert!(c.notes.as_ref().unwrap().traces.is_empty());
        assert_eq!(
            c.saved
                .as_ref()
                .unwrap()
                .review_traces(&unknown.scope, None)?
                .len(),
            1
        );
        Ok(())
    }

    #[test]
    fn saving_and_recalling_are_separate_and_do_not_cross_profiles() -> Result<()> {
        let mut agent = Companion::new();
        agent.saved = Some(Memory::in_memory()?);
        let unknown = agent.binding(model::GAME, "model-A");
        agent.record(&unknown, "我想去北郡", "好。");
        assert!(
            agent
                .saved
                .as_ref()
                .unwrap()
                .context(&unknown.scope, "")?
                .is_empty()
        );
        agent.reset_capture();
        let fresh = agent.binding(model::GAME, "model-A");
        assert_ne!(fresh.scope, unknown.scope);
        assert!(agent.fact(&fresh, "计划").is_none());
        agent.profile = "测试服".into();
        let original = agent.binding(model::GAME, "model-A");
        agent.record(&original, "我准备去湖畔镇，别再讲拉怪。", "好。");
        assert!(!agent.allow(&original, "先单拉一只。"));
        agent.clear_session();
        assert_eq!(agent.fact(&original, "计划"), None);
        agent.use_saved = true;
        assert_eq!(
            agent.fact(&original, "计划").as_deref(),
            Some("我准备去湖畔镇")
        );
        assert_eq!(
            agent.fact(&agent.binding(model::GAME, "model-B"), "计划"),
            None
        );
        agent.profile = "另一个服".into();
        assert_eq!(
            agent.fact(&agent.binding(model::GAME, "model-A"), "计划"),
            None
        );
        agent.revoke_model();
        assert_eq!(agent.fact(&original, "计划"), None);
        Ok(())
    }

    fn frame(time: Instant, name: &str, level: u8, map: &str) -> Snapshot {
        let observation = model::Observation {
            game: model::GAME.into(),
            minimap: map.into(),
            tracker: String::new(),
            target: String::new(),
        };
        Snapshot {
            capture_id: azeroth_companion::session_state::FrameLedger::default().capture_id(),
            seq: 1,
            time,
            player: Some(PlayerReading {
                name: name.into(),
                level,
            }),
            result: model::recognize(&observation),
            observation,
            server: false,
            frame_size: (1, 1),
            dialog: None,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn explicit_model_review_sends_only_one_turn_derived_text_and_ignores_stale_delivery() {
        use super::super::{Session, Settings, providers::Models, question_images::Frozen};
        use axum::{Json, Router, routing::post};
        use std::sync::{Arc, mpsc};

        let (tx, rx) = mpsc::channel();
        let api = Router::new().route(
            "/v1/responses",
            post(move |Json(body): Json<Value>| async move {
                tx.send(body).unwrap();
                Json(json!({"output_text":"模型仅供讨论"}))
            }),
        );
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1/responses", socket.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(socket, api).await.unwrap() });

        let mut app = App::new();
        let ui = egui::Context::default();
        app.speech = false;
        app.companion.milestones = false;
        app.options.game = model::GAME.into();
        app.settings = Settings {
            endpoint,
            model: "test".into(),
            key: String::new(),
        };
        app.models = Models::new(true);
        app.session = Some(Session::synthetic_video(Duration::from_secs(3)));
        for i in 0..2 {
            if i == 1 {
                app.session
                    .as_ref()
                    .unwrap()
                    .publish_synthetic_image(image::RgbaImage::new(1, 1));
            }
            let sample = app
                .session
                .as_ref()
                .unwrap()
                .question_frame()
                .unwrap()
                .stamp();
            let mut frame = frame(sample.observed_at, "fixture-only", 10, "艾尔文森林");
            frame.capture_id = sample.capture_id;
            frame.seq = sample.seq;
            assert!(app.session.as_ref().unwrap().valid_snapshot(&frame));
            app.observe_game(&ui, &frame);
            app.snapshot = Some(Arc::new(frame));
        }
        let query = "结合近期观测：有什么后续建议？";
        assert!(app.game_request("结合近期观测：打开地图").is_none());
        let preview = app.session.as_ref().unwrap().question_frame().unwrap();
        let attachment = Frozen {
            stamp: preview.stamp(),
            video: preview.video,
            details: image::RgbaImage::new(1, 1),
        };
        app.ask(&ui, query.into(), Some(attachment));
        assert!(app.pending_answer.is_none() && rx.try_recv().is_err());
        app.history.push(Turn {
            question: "prior-private-history".into(),
            answer: "prior-private-answer".into(),
        });
        app.ask(&ui, query.into(), None);
        let pending = app.pending_answer.as_ref().unwrap();
        assert!(
            pending.transient_review && pending.review_stamp.is_some() && pending.binding.is_none()
        );
        let stamp = pending.review_stamp;
        assert!(app.captions.last().unwrap().1.contains("艾尔文森林"));
        let response = app.rx.recv_timeout(Duration::from_secs(12)).unwrap();
        assert!(matches!(&response, Event::Answer(_, _, Ok(_), _)));
        let payload = rx.try_recv().unwrap();
        let content = payload["input"][0]["content"].as_array().unwrap();
        assert_eq!(content.len(), 1);
        let text = content[0]["text"].as_str().unwrap();
        assert!(
            text.contains("近期观测") && text.contains("艾尔文森林") && text.contains("提问时")
        );
        assert!(!text.contains("fixture-only") && !text.contains("prior-private-history"));
        assert!(rx.try_recv().is_err());
        app.tx.send(response).unwrap();
        app.poll(&ui);
        assert!(
            app.captions
                .iter()
                .any(|(label, text)| label.contains("提问时证据") && text == "模型仅供讨论")
        );
        assert_eq!(app.history.len(), 1);

        // A new capture must not receive an old model response, even if the
        // response has already entered the desktop mailbox.
        let mut stale = PendingAnswer::new();
        stale.transient_review = true;
        stale.review_stamp = stamp;
        app.pending_answer = Some(stale);
        app.request_id += 1;
        app.session = Some(Session::synthetic_video(Duration::ZERO));
        app.tx
            .send(Event::Answer(
                app.request_id,
                Turn {
                    question: query.into(),
                    answer: String::new(),
                },
                Ok("stale-review".into()),
                vec![],
            ))
            .unwrap();
        app.poll(&ui);
        assert!(
            app.captions
                .iter()
                .all(|(_, text)| !text.contains("stale-review"))
        );
        assert!(app.pending_answer.is_none());
        let (unknown, stamp, _) = app.one_turn_review_context("test".into(), false);
        assert!(stamp.is_none());
        assert_eq!(unknown.observed["近期观测"]["状态"], "无可核对的连续观测");
        server.abort();
    }

    #[test]
    fn desktop_review_uses_current_capture_and_stops_after_window_change() {
        let mut app = App::new();
        let ui = egui::Context::default();
        app.speech = false;
        app.companion.milestones = false;
        app.options.game = model::GAME.into();
        app.session = Some(super::super::Session::synthetic_video(Duration::from_secs(
            3,
        )));
        for i in 0..2 {
            if i == 1 {
                app.session
                    .as_ref()
                    .unwrap()
                    .publish_synthetic_image(image::RgbaImage::new(1, 1));
            }
            let stamp = app
                .session
                .as_ref()
                .unwrap()
                .question_frame()
                .unwrap()
                .stamp();
            let mut sample = frame(stamp.observed_at, "fixture-only", 10, "艾尔文森林");
            sample.capture_id = stamp.capture_id;
            sample.seq = stamp.seq;
            assert!(app.session.as_ref().unwrap().valid_snapshot(&sample));
            app.observe_game(&ui, &sample);
            app.snapshot = Some(std::sync::Arc::new(sample));
        }
        app.ask(&ui, "最近观测复盘".into(), None);
        let answer = &app.captions.last().unwrap().1;
        assert!(answer.contains("上次确认地点：艾尔文森林") && answer.contains("上次确认等级：10"));
        assert!(!answer.contains("fixture-only"));
        assert!(app.history.is_empty() && app.pending_answer.is_none());
        app.session = Some(super::super::Session::synthetic_video(Duration::ZERO));
        app.ask(&ui, "最近观测复盘".into(), None);
        assert!(app.captions.last().unwrap().1.contains("无法确认"));
        assert!(app.history.is_empty() && app.request_id == 0);
    }

    #[test]
    fn desktop_records_confirmed_timeline_even_when_commentary_is_disabled() {
        let mut app = App::new();
        let ui = egui::Context::default();
        app.speech = false;
        app.companion.milestones = false;
        let ledger = azeroth_companion::session_state::FrameLedger::default();
        let base = Instant::now() - Duration::from_secs(5);
        for (index, (seconds, map, level)) in [
            (0, "艾尔文森林", 10),
            (2, "艾尔文森林", 10),
            (3, "西部荒野", 11),
            (5, "西部荒野", 11),
        ]
        .into_iter()
        .enumerate()
        {
            let mut sample = frame(
                base + Duration::from_secs(seconds),
                "fixture-only",
                level,
                map,
            );
            sample.capture_id = ledger.capture_id();
            sample.seq = index as u64 + 1;
            app.observe_game(&ui, &sample);
        }
        let view = app.companion.timeline.view(Instant::now(), 8);
        assert_eq!(view.events.len(), 2);
        assert!(matches!(
            view.events[0].change,
            Change::Level { from: 10, to: 11 }
        ));
        assert!(app.captions.is_empty());
        app.companion.reset_capture();
        assert!(
            app.companion
                .timeline
                .view(Instant::now(), 8)
                .events
                .is_empty()
        );
    }

    #[test]
    fn pressure_delays_a_level_up_and_silence_never_builds_a_backlog() {
        let mut app = App::new();
        app.speech = false;
        let ui = egui::Context::default();
        let start = Instant::now();
        for n in (0..=26).step_by(2) {
            let mut frame = frame(
                start + Duration::from_secs(n),
                "安宁",
                if n < 4 { 17 } else { 18 },
                "赤脊山",
            );
            if (4..=8).contains(&n) {
                frame.observation.target = "黑石勇士".into();
                frame.result = model::recognize(&frame.observation);
                assert!(
                    frame
                        .result
                        .matches
                        .iter()
                        .any(|entry| entry.kind == model::Kind::Monster)
                );
            }
            app.observe_game(&ui, &frame);
            if n < 26 {
                assert!(app.captions.is_empty(), "战斗期间不插话");
            }
        }
        assert_eq!(app.captions.len(), 1);
        assert!(app.captions[0].1.contains("18级"));
        app.companion.initiative.silent = true;
        for n in [28, 30] {
            app.observe_game(
                &ui,
                &frame(start + Duration::from_secs(n), "安宁", 19, "西部荒野"),
            );
        }
        app.companion.initiative.silent = false;
        app.observe_game(
            &ui,
            &frame(start + Duration::from_secs(32), "安宁", 19, "西部荒野"),
        );
        assert_eq!(app.captions.len(), 1, "恢复后不能补播过时事件");
    }

    #[test]
    fn another_map_does_not_repeat_an_unanswered_question() {
        let mut app = App::new();
        app.speech = false;
        let ui = egui::Context::default();
        let start = Instant::now();
        for (step, map) in ["艾尔文森林", "赤脊山", "西部荒野"].iter().enumerate() {
            for i in 0..=1 {
                let t = start + Duration::from_secs(step as u64 * 4 + i * 2);
                app.observe_game(&ui, &frame(t, "安宁", 18, map));
            }
        }
        assert_eq!(app.captions.len(), 1);
        assert!(app.captions[0].1.contains("接下来"));
        assert!(!app.allow_moment_text("这一站你又想做什么？"));
    }

    #[test]
    fn replay_waits_for_speech_then_celebrates_once_and_follows_the_plan() {
        let mut app = App::new();
        app.speech = false;
        let ui = egui::Context::default();
        let start = Instant::now() - Duration::from_secs(7);
        let see = |app: &mut App, t, level, map: &str| {
            app.observe_game(
                &ui,
                &frame(start + Duration::from_secs(t), "安宁", level, map),
            )
        };
        assert!(!see(&mut app, 0, 27, "艾尔文森林"));
        assert!(!see(&mut app, 2, 27, "艾尔文森林"));
        let binding = app.comment_binding();
        app.companion.record(&binding, "我想去赤脊山", "好。");
        app.mood = Mood::Speaking;
        assert!(!see(&mut app, 4, 28, "艾尔文森林"));
        assert!(see(&mut app, 6, 28, "艾尔文森林"));
        assert!(app.captions.is_empty());
        app.mood = Mood::Idle;
        assert!(see(&mut app, 7, 28, "艾尔文森林"));
        assert!(!see(&mut app, 8, 28, "艾尔文森林"));
        assert_eq!(app.captions.len(), 1);
        assert!(app.captions[0].1.contains("恭喜，升到28级"));
        assert!(!see(&mut app, 9, 28, "湖畔镇"));
        assert!(see(&mut app, 11, 28, "湖畔镇"));
        assert!(app.captions[1].1.contains("正好是你想来的地方"));
        assert!(!see(&mut app, 13, 28, "赤脊山"));
        assert_eq!(app.captions.len(), 2);
    }

    #[test]
    fn a_completed_continuation_reopens_the_parked_subject_once() {
        let mut companion = Companion::new();
        let b = companion.binding(model::GAME, "test");
        companion.record(&b, "下次聊哀嚎洞穴。", "好。");
        companion.record(&b, "暴风城监狱在哪？", "暴风城。");
        let resume = "接着上次没聊完的说。";
        assert_eq!(
            companion.notebook(&b).resumed(resume).as_deref(),
            Some("哀嚎洞穴")
        );
        assert_eq!(
            companion.notebook(&b).resumed("继续").as_deref(),
            Some("暴风城监狱")
        );
        companion.record(&b, resume, "聊聊洞穴里的故事。");
        assert_eq!(
            companion.notebook(&b).resumed("然后呢").as_deref(),
            Some("哀嚎洞穴")
        );
        companion.record(&b, "这个话题聊完了。", "好。");
        assert!(companion.notebook(&b).blocks("再聊聊哀嚎洞穴吧。"));
    }

    #[test]
    fn offline_notes_are_local_and_react_to_relevant_milestones() {
        let mut app = App::new();
        app.speech = false;
        app.settings.endpoint.clear();
        app.models = super::super::providers::Models::new(false);
        let ctx = egui::Context::default();
        app.ask(&ctx, "我这周想冲到40级，今晚想去湖畔镇。".into(), None);
        app.ask(&ctx, "我喜欢一个人练级，别总问我下一步。".into(), None);
        app.ask(&ctx, "还记得我今晚的计划吗？".into(), None);
        assert!(app.captions.last().unwrap().1.contains("湖畔镇"));
        let up = Moment::LevelUp { from: 39, to: 40 };
        assert!(app.moment_line(&up).contains("目标"));
        assert_eq!(
            app.moment_line(&Moment::LevelUp { from: 38, to: 39 }),
            "恭喜，升到39级啦！"
        );
        let here = Moment::MapChanged {
            from: "赤脊山".into(),
            to: "西部荒野".into(),
        };
        assert_eq!(app.moment_line(&here), "到西部荒野了。");
        let away = app.companion.binding(model::GAME, "different destination");
        assert!(app.companion.notebook(&away).notes().is_empty());
    }

    #[test]
    fn changing_character_invalidates_in_flight_answer_and_late_events() {
        let mut app = App::new();
        app.speech = false;
        let ui = egui::Context::default();
        let start = Instant::now() - Duration::from_secs(6);
        for t in [0, 2] {
            app.observe_game(
                &ui,
                &frame(start + Duration::from_secs(t), "甲", 13, "赤脊山"),
            );
        }
        let old = app.comment_binding();
        let mut pending = PendingAnswer::new();
        pending.binding = Some(old.clone());
        app.pending_answer = Some(pending);
        app.begin_request();
        let id = app.request_id;
        for t in [4, 6] {
            app.observe_game(
                &ui,
                &frame(start + Duration::from_secs(t), "乙", 14, "赤脊山"),
            );
        }
        assert_ne!(id, app.request_id);
        assert!(!app.busy());
        app.tx
            .send(Event::Answer(
                id,
                Turn {
                    question: "我想去赤脊山".into(),
                    answer: String::new(),
                },
                Ok("旧回答".into()),
                Vec::new(),
            ))
            .unwrap();
        app.poll(&ui);
        assert!(app.history.is_empty() && app.captions.is_empty());
        assert!(app.companion.fact(&old, "计划").is_none());
        assert_ne!(old.scope, app.comment_binding().scope);
    }
}
