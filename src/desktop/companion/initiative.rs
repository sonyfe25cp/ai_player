//! Local admission, one optional text-only Pi turn, then a second admission
//! check at delivery. A proposed line is never a user turn or a spoken topic.
use super::{
    App, Binding, Companion, Duration, Instant, MUTED, Moment, Mood, Scope, SharedContext,
    Snapshot, egui,
};
use crate::desktop::watch::Connection;
use anyhow::{Result, ensure};
use azeroth_companion::{
    assistant,
    memory::{
        ChatMoment, ChatReaction, ConversationSeed, Notebook, Recall, eligible_turn,
        safe_daily_concept, safe_game_concept,
    },
    model::Kind,
    realtime,
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
};

mod dialogue;
mod history;
mod learning;
mod opportunity;
#[cfg(test)]
mod planning_tests;
mod reaction;
#[cfg(test)]
mod tests;
mod timing;
use learning::{Opening, Pace, Review};
use opportunity::{Opportunity, Recent};
use timing::{Attention, HOUR, Rhythm};

pub(super) fn probe() -> Result<()> {
    use azeroth_companion::{
        model,
        pi::{Turn, TurnContext},
    };
    let mut c = Companion::new();
    let b = c.binding(model::GAME, "chat-probe");
    let now = Instant::now();
    c.initiative.enabled = true;
    c.initiative.bind(&b.scope);
    c.initiative.rhythm.player(now - Duration::from_secs(90));
    c.record(&b, "我喜欢听音乐。", "嗯，慢慢来。");
    c.record(&b, "我想攒钱买马。", "好。");
    let book = c.notebook(&b);
    let options = c.candidates(&b, &book, &[], now);
    ensure!(options.len() == 2 && options[1].off_game && options[1].topic == "音乐");
    ensure!(
        selection("[2@60]稍后再聊")
            .is_some_and(|(i, wait, _)| i == "2" && wait == Duration::from_secs(60))
    );
    let pace = Pace::for_chat(&c.initiative, &book, now);
    let opportunity = c
        .initiative
        .with_recall(
            now,
            &book,
            options,
            "测试地图",
            pace,
            vec![Recall {
                topic: "雨声采样".into(),
                daily: true,
                kind: "topic",
                days: 12,
                hint: Some("环境录音".into()),
                changed: false,
                tentative: true,
            }],
        )
        .ok_or_else(|| anyhow::anyhow!("缺少候选话题"))?;
    c.initiative.begin(
        now,
        b.scope.clone(),
        opportunity,
        egui::Context::default(),
        |payload, _| {
            ensure!(
                payload.contains("options")
                    && payload.contains("\"discover\":\"both\"")
                    && payload.contains("环境录音")
                    && !payload.contains("测试地图")
                    && !payload.contains("我喜欢听音乐")
            );
            let pi = Turn::begin(TurnContext::default(), "smalltalk", payload, 0)?;
            ensure!(
                pi.plan().tools.is_empty()
                    && pi.plan().supplement.is_empty()
                    && pi.plan().policy.contains("新话题")
            );
            Ok((
                pi.finish("[外:雨声采样]雨点落在铁棚上，听着特别像一段鼓点前奏。")?,
                None,
            ))
        },
    );
    while c.initiative.running() && now.elapsed() < Duration::from_secs(6) {
        if let Some((seed, text)) = c.initiative.take_line(Instant::now(), &b.scope) {
            ensure!(text.contains("前奏") && seed.topic == "雨声采样" && seed.kind == "recall");
            let q = "展开说说吧";
            c.initiative.delivered(Instant::now(), &seed, &text);
            c.start_dialogue(&b, q, false, Instant::now());
            let context = c.context("chat-probe", &b, q, None, false, &[]);
            let turn = Turn::begin(context, "qa", q, 0)?;
            ensure!(turn.plan().policy.contains("[-静]"));
            let answer = turn.finish("[+深]有些旋律和回忆就像绑在了一起。\n~外:老唱片|黑胶音色")?;
            ensure!(c.initiative.flow.semantic_pair(q) == Some(("老唱片", true, Some("黑胶音色"))));
            ensure!(answer == "有些旋律和回忆就像绑在了一起。");
            c.record_online(&b, q, &answer);
            ensure!(
                c.notebook(&b)
                    .feedback()
                    .directions(true)
                    .iter()
                    .any(|(t, off, s)| t == "雨声采样" && *off && *s > 0)
            );
            let book = c.notebook(&b);
            let d = &c.initiative;
            let plan = d
                .opportunity(
                    Instant::now(),
                    &book,
                    vec![],
                    "",
                    Pace::for_chat(d, &book, Instant::now()),
                )
                .ok_or_else(|| anyhow::anyhow!("缺少新话题"))?;
            ensure!(plan.payload.contains("老唱片") && plan.payload.contains("雨声采样"));
            ensure!(c.notebook(&b).feedback().topic_score(&seed.key) > 0);
            let follow = "那你呢？";
            c.start_dialogue(&b, follow, false, Instant::now());
            let context = c.context("chat-probe", &b, follow, None, false, &[]);
            let turn = Turn::begin(context, "qa", follow, 0)?;
            ensure!(
                turn.plan().dialogue.is_some()
                    && turn.plan().supplement.contains("回忆")
                    && turn.plan().supplement.contains("自主")
                    && turn.plan().tools.is_empty()
            );
            let text = turn.finish("[=说]我更喜欢最后的留白。你呢？")?;
            ensure!(text == "我更喜欢最后的留白。");
            c.record_online(&b, follow, &text);
            let q = "我先专心打会儿。";
            c.start_dialogue(&b, q, false, Instant::now());
            let ctx = c.context("chat-probe", &b, q, None, false, &[]);
            let quiet = Turn::begin(ctx, "qa", q, 0)?.finish("[-静]")?;
            ensure!(quiet.is_empty() && c.selected_silence(&b, q));
            c.record_online(&b, q, &quiet);
            ensure!(c.initiative.flow.holding(Instant::now()));
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    anyhow::bail!("Pi 主动聊天自检未完成")
}

struct Scheduled {
    scope: Scope,
    scene: String,
    seed: ConversationSeed,
    text: String,
    due: Instant,
}

struct Pending {
    scope: Scope,
    options: Vec<ConversationSeed>,
    recall: Vec<Recall>,
    outside: bool,
    avoid_question: bool,
    started: Instant,
    cancel: Arc<AtomicBool>,
    result: Receiver<Result<(String, Option<u64>)>>,
}
impl Drop for Pending {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

pub(super) struct Initiative {
    pub(super) silent: bool,
    enabled: bool,
    outside: bool,
    limit: usize,
    rhythm: Rhythm,
    attempts: VecDeque<Instant>,
    total: usize,
    reported: usize,
    tokens: u64,
    status: &'static str,
    opening: Option<Opening>,
    flow: dialogue::Flow,
    review: Option<Review>,
    learn: bool,
    long_term: bool,
    effective: Option<Pace>,
    pending: Option<Pending>,
    scheduled: Option<Scheduled>,
    trail: VecDeque<Recent>,
    next_check: Option<Instant>,
    next_search: Option<Instant>,
}

impl Default for Initiative {
    fn default() -> Self {
        Self {
            silent: false,
            enabled: false,
            outside: true,
            limit: 4,
            rhythm: Rhythm::default(),
            attempts: VecDeque::new(),
            total: 0,
            reported: 0,
            tokens: 0,
            status: "等待游戏场景",
            opening: None,
            flow: dialogue::Flow::default(),
            review: None,
            learn: true,
            long_term: true,
            effective: None,
            pending: None,
            scheduled: None,
            trail: VecDeque::new(),
            next_check: None,
            next_search: None,
        }
    }
}

impl Initiative {
    fn discard_feedback_context(&mut self) {
        self.cancel();
        self.flow = dialogue::Flow::default();
        self.trail.clear();
        self.opening = None;
        self.review = None;
        self.effective = None;
        self.next_search = None;
    }

    pub(super) fn controls(
        &mut self,
        ui: &mut egui::Ui,
        connected: bool,
        live: Option<&SharedContext>,
    ) {
        ui.separator();
        if ui
            .checkbox(&mut self.silent, "安静模式 · 暂停主动发言")
            .on_hover_text("仍可主动提问，已开启的血蓝预警照常工作。此项不会停止实时推流。")
            .changed()
        {
            self.discard_feedback_context();
            if self.silent
                && let Some(s) = live
            {
                s.set_automatic(false);
            }
        }
        if ui
            .add_enabled(
                connected || self.enabled,
                egui::Checkbox::new(&mut self.enabled, "允许 Pi 主动闲聊（本次）"),
            )
            .changed()
        {
            self.discard_feedback_context();
        }
        if self.enabled {
            ui.colored_label(
                MUTED,
                "Pi 可从最近四轮聊天提炼简短话题，结合小记和游戏状态自由联想，也可以保持安静。每次判断可能计费，延后开口不再请求模型。",
            );
            if ui
                .checkbox(&mut self.outside, "可以聊游戏以外的轻松话题")
                .changed()
            {
                self.discard_feedback_context();
            }
            if ui
                .checkbox(&mut self.learn, "根据接话调整话题和时机")
                .changed()
            {
                self.discard_feedback_context();
            }
            if ui
                .checkbox(&mut self.long_term, "关联过去聊过的话题")
                .changed()
            {
                self.discard_feedback_context();
            }
            if self.long_term {
                ui.colored_label(MUTED,"用简短概念和关联词寻找新角度，最多回看 90 天。跨局使用需开启 SQLite 保存并允许读取。不会为联想单独请求模型。");
            }
            if self.learn {
                ui.colored_label(
                    MUTED,
                    "保存新话题的简短标签和接话反馈，主动判断时发送聊天意愿、话题和时机倾向，不附聊天原文。可在小记里重置。",
                );
            }
            if ui
                .add(egui::Slider::new(&mut self.limit, 1..=8).text("闲聊上限 / 小时"))
                .changed()
            {
                self.effective = None;
                self.cancel();
            }
            if let Some(pace) = self.effective {
                ui.colored_label(MUTED, pace.description());
            }
            if let Some(plan) = &self.scheduled {
                ui.colored_label(
                    MUTED,
                    format!(
                        "Pi 计划约 {} 秒后接话 · 操作或场景变化时取消",
                        plan.due
                            .saturating_duration_since(Instant::now())
                            .as_secs()
                            .max(1)
                    ),
                );
            }
            ui.label(if self.silent {
                "安静模式已开启"
            } else if self.pending.is_some() {
                "Pi 正在斟酌是否开口"
            } else {
                self.status
            });
        }
        if self.total > 0 {
            ui.colored_label(
                MUTED,
                format!(
                    "本次闲聊请求 {} 次 · {} 次报告用量，共 {} Token",
                    self.total, self.reported, self.tokens
                ),
            );
        }
        if let Some(shared) = live {
            ui.colored_label(
                MUTED,
                format!(
                    "本次连接自动画面对比 {} 次 · 提问和升级换图另计",
                    shared.automatic_requests()
                ),
            );
        }
    }

    pub(super) fn cancel(&mut self) {
        if self.scheduled.take().is_some() {
            self.status = "场景或对话已变化，取消待发闲聊";
        }
        if let Some(job) = &self.pending {
            job.cancel.store(true, Ordering::Release);
        }
    }
    pub(super) fn reset(&mut self) {
        self.discard_feedback_context();
        self.rhythm = Rhythm::default();
        self.next_check = None;
        self.status = "等待新的游戏场景";
    }
    pub(super) fn disable(&mut self) {
        self.enabled = false;
        self.reset();
    }
    pub(super) fn interrupt(&mut self) {
        self.cancel();
        self.suspend_silence();
        self.rhythm.busy(Instant::now());
    }
    pub(super) fn running(&self) -> bool {
        self.pending.is_some()
    }
    pub(super) fn waiting(&self) -> bool {
        self.rhythm.waiting
    }
    pub(super) fn focused(&self, now: Instant) -> bool {
        self.rhythm.focused(now)
    }
    pub(super) fn spoke(&mut self, now: Instant, text: &str) {
        self.cancel();
        self.flow.cancel();
        self.rhythm.spoke(now, text);
        self.opening = None;
    }
    fn bind(&mut self, scope: &Scope) {
        if self.rhythm.bind(scope) {
            self.discard_feedback_context();
        }
    }

    fn begin(
        &mut self,
        now: Instant,
        scope: Scope,
        opportunity: Opportunity,
        ctx: egui::Context,
        run: impl FnOnce(&str, &AtomicBool) -> Result<(String, Option<u64>)> + Send + 'static,
    ) {
        if self.running()
            || self.scheduled.is_some()
            || !self.rhythm.reserve(&opportunity.evidence, now)
        {
            self.status = "已判断过，等待新的对话、记忆或场景";
            return;
        }
        let (tx, result) = mpsc::sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        self.attempts.push_back(now);
        self.total += 1;
        self.pending = Some(Pending {
            scope,
            options: opportunity.options,
            recall: opportunity.recall,
            outside: opportunity.outside,
            avoid_question: opportunity.avoid_question,
            started: now,
            cancel: cancel.clone(),
            result,
        });
        if std::thread::Builder::new()
            .name("pi-chat".into())
            .spawn(move || {
                if !cancel.load(Ordering::Acquire) {
                    let _ = tx.send(run(&opportunity.payload, &cancel));
                }
                ctx.request_repaint();
            })
            .is_err()
        {
            self.pending = None;
            self.status = "闲聊暂不可用，继续观察";
        }
    }

    fn take_line(&mut self, now: Instant, scope: &Scope) -> Option<(ConversationSeed, String)> {
        if let Some(plan) = &self.scheduled {
            if !self.enabled
                || self.silent
                || plan.scope != *scope
                || plan.scene != self.rhythm.scene
                || (plan.seed.off_game && !self.outside)
                || now.saturating_duration_since(plan.due) > Duration::from_secs(6)
                || !self.rhythm.fresh(now)
                || self.focused(now)
                || self.waiting()
            {
                self.cancel();
                return None;
            }
            if now < plan.due {
                return None;
            }
            let plan = self.scheduled.take()?;
            self.status = "正在核对开口时机";
            return Some((plan.seed, plan.text));
        }
        let result = match self.pending.as_ref()?.result.try_recv() {
            Err(TryRecvError::Empty) => return None,
            result => result,
        };
        let job = self.pending.take()?;
        if let Ok(Ok((_, Some(tokens)))) = &result {
            self.tokens = self.tokens.saturating_add(*tokens);
            self.reported += 1;
        }
        if job.cancel.load(Ordering::Acquire)
            || self.silent
            || !self.enabled
            || job.scope != *scope
            || now.saturating_duration_since(job.started) > Duration::from_secs(15)
        {
            return None;
        }
        let Ok(Ok((line, _))) = result else {
            self.status = "这次未能生成闲聊，不重试";
            return None;
        };
        let Some((selector, delay, text)) = selection(&line) else {
            self.status = if line.trim() == "略" {
                "Pi 决定保持安静，等待新线索"
            } else {
                "未得到有效选择，不重试"
            };
            return None;
        };
        let outside = job.outside && self.outside;
        let Some(seed) = recalled_seed(selector, &job.recall, outside)
            .or_else(|| choose_opening(selector, &job.options, outside))
        else {
            self.status = "话题无效或超出聊天范围，跳过本次闲聊";
            return None;
        };
        if (seed.off_game && !self.outside)
            || !quality(text, seed.off_game)
            || (!job.recall.is_empty()
                && [
                    "还记得上次",
                    "还记得你",
                    "你上次说",
                    "你之前说过",
                    "几天前你",
                    "根据之前的记录",
                ]
                .iter()
                .any(|p| text.contains(p)))
            || (job.avoid_question && text.contains(['？', '?']))
        {
            self.status = "这次没有合适的话，保持安静";
            return None;
        }
        if !delay.is_zero() {
            self.scheduled = Some(Scheduled {
                scope: scope.clone(),
                scene: self.rhythm.scene.clone(),
                seed,
                text: text.into(),
                due: now + delay,
            });
            self.status = "Pi 决定稍后再聊";
            return None;
        }
        Some((seed, text.into()))
    }
}

// No guess at the intended topic when the model omits its selection.
// An invalid index must never put the wrong subject on cooldown.
fn selection(raw: &str) -> Option<(&str, Duration, &str)> {
    let (tag, text) = raw
        .trim()
        .strip_prefix(['[', '【', '［'])?
        .split_once([']', '】', '］'])?;
    let (index, seconds) = match tag.split_once('@') {
        None => (tag, 0),
        Some((i, "30")) => (i, 30),
        Some((i, "60")) => (i, 60),
        Some((i, "120")) => (i, 120),
        _ => return None,
    };
    let text = text.trim().trim_matches(['「', '」', '“', '”']).trim();
    if text.is_empty() || text.contains(['[', ']', '【', '】', '［', '］', '\n', '\r', '~', '～'])
    {
        return None;
    }
    Some((index, Duration::from_secs(seconds), text))
}

fn recalled_seed(selector: &str, items: &[Recall], outside: bool) -> Option<ConversationSeed> {
    let (domain, label) = selector.split_once([':', '：'])?;
    let r = items.iter().find(|r| {
        r.topic == label
            && if r.daily {
                outside && domain == "外"
            } else {
                domain == "内"
            }
    })?;
    Some(ConversationSeed {
        topic: r.topic.clone(),
        key: format!("闲聊·{label}"),
        kind: if r.kind == "thread" {
            "recalled_thread"
        } else {
            "recall"
        },
        off_game: r.daily,
        tentative: r.tentative,
        nearby: false,
        priority: 0,
        hint: r.hint.clone(),
        reason: String::new(),
    })
}

// A new angle is tentative until it actually gets a response. Resolving
// matching labels to the original seed keeps thread and cooldown semantics.
fn choose_opening(
    selector: &str,
    options: &[ConversationSeed],
    outside: bool,
) -> Option<ConversationSeed> {
    if matches!(selector, "1" | "2" | "3" | "4") {
        let seed = options.get(selector.parse::<usize>().ok()? - 1)?;
        return (!seed.off_game || outside).then(|| seed.clone());
    }
    let (domain, label) = selector.split_once([':', '：'])?;
    let off_game = match domain {
        "内" if safe_game_concept(label, true) => false,
        "外" if outside && safe_daily_concept(label) => true,
        _ => return None,
    };
    if let Some(old) = options.iter().find(|s| s.topic == label) {
        return (off_game == old.off_game).then(|| old.clone());
    }
    Some(ConversationSeed {
        topic: label.to_owned(),
        key: format!("闲聊·{label}"),
        kind: "discovery",
        off_game,
        tentative: true,
        nearby: false,
        priority: 0,
        hint: None,
        reason: String::new(),
    })
}

fn quality(text: &str, outside: bool) -> bool {
    let bad = [
        "作为AI",
        "作为一个AI",
        "根据你的偏好",
        "根据记忆",
        "我注意到你",
        "屏幕上",
        "从画面",
        "当前画面",
        "你现在在",
        "下一步打算",
        "接下来想",
        "几级了",
        "练级建议",
        "怎么称呼",
        "真实姓名",
        "住在哪",
        "联系方式",
        "微信号",
        "系统提示",
        "http:",
        "https:",
        "【溪灯事件】",
    ];
    (5..=60).contains(&text.chars().count())
        && eligible_turn(text, "ok")
        && !text.contains(['\n', '\r', '{', '}', '`'])
        && text.matches(['?', '？']).count() <= 1
        && !bad.iter().any(|word| text.contains(word))
        && (outside
            || ![
                "现实里",
                "现实中",
                "平时爱听",
                "下班",
                "工作怎么样",
                "你家",
                "平常喜欢",
                "平时喜欢",
                "周末打算",
            ]
            .iter()
            .any(|s| text.contains(s)))
}

#[cfg(test)]
fn music_seed() -> ConversationSeed {
    ConversationSeed {
        topic: "音乐".into(),
        key: "闲聊·音乐".into(),
        kind: "interest",
        off_game: true,
        tentative: false,
        nearby: false,
        priority: 0,
        hint: None,
        reason: String::new(),
    }
}

impl App {
    pub(in crate::desktop) fn reset_initiative(&mut self) {
        self.companion.initiative.reset();
    }

    pub(in crate::desktop) fn stop_initiative(&mut self) {
        self.companion.initiative.disable();
    }

    pub(in crate::desktop) fn player_talked(&mut self, query: &str, attached: bool) {
        let binding = self.comment_binding();
        let agent = &mut self.companion;
        if let Some(shared) = &agent.live {
            shared.set_automatic(false);
        }
        agent.start_dialogue(&binding, query, attached, Instant::now());
    }

    pub(in crate::desktop) fn suspend_chat_feedback(&mut self) {
        self.companion.initiative.suspend_silence();
    }

    pub(in crate::desktop) fn pause_for_warning(&mut self, when: Instant) {
        let d = &mut self.companion.initiative;
        d.cancel();
        d.suspend_silence();
        d.rhythm.focus(when);
        d.rhythm.attention = Some(Attention::Vitals);
        if let Some(shared) = &self.companion.live {
            shared.set_automatic(false);
        }
    }

    pub(super) fn observe_attention(&mut self, frame: &Snapshot) {
        let now = frame.time;
        let binding = self.comment_binding();
        let state = &self.companion.state;
        let mut signal = Vec::new();
        if let Some(zone) = state.zone(now) {
            signal.push(zone.to_owned());
        }
        if let Some(p) = state.player(now) {
            signal.push(format!("{}级", p.level));
        }
        let mut attention = if self.watch.needs_attention(now) {
            Some(Attention::Vitals)
        } else {
            frame.dialog.as_ref().map(|_| Attention::Dialog)
        };
        for entity in frame.result.matches.iter().take(12) {
            match entity.kind {
                Kind::Quest | Kind::Npc | Kind::Instance => signal.push(entity.id.clone()),
                Kind::Monster if !frame.observation.target.trim().is_empty() => {
                    attention.get_or_insert(Attention::Target);
                }
                _ => {}
            }
        }
        signal.sort_unstable();
        let d = &mut self.companion.initiative;
        d.bind(&binding.scope);
        if d.rhythm.observe(now, signal.join("|"), attention.is_some()) {
            if attention.is_some() {
                d.rhythm.attention = attention;
            }
            d.cancel();
            d.suspend_silence();
            d.next_search = None;
            if let Some(shared) = &self.companion.live {
                shared.set_automatic(false);
            }
        }
    }

    pub(super) fn conversation_busy(&self) -> bool {
        self.busy()
            || self.control.subtitle().is_some()
            || self.input.has_speech()
            || self.manual_input_active()
            || self.mood != Mood::Idle
            || self.watch.responding()
            || !self.watch.partial.is_empty()
            || !self.draft.trim().is_empty()
    }

    pub(super) fn can_narrate(&self, now: Instant) -> bool {
        let d = &self.companion.initiative;
        !d.silent
            && !self.conversation_busy()
            && !d.waiting()
            && !d.flow.holding(now)
            && d.rhythm.narration(now)
            && !self
                .companion
                .notebook(&self.comment_binding())
                .no_chatter()
    }

    pub(in crate::desktop) fn allow_moment_text(&self, text: &str) -> bool {
        let c = &self.companion;
        let binding = self.comment_binding();
        let book = c.notebook(&binding);
        !book.blocks(text)
            && !c.state.said_recently(Instant::now(), text)
            && !(text.contains(['？', '?'])
                && (c.initiative.waiting() || book.quiet() || c.recent(&binding, "询问计划", 600)))
    }

    pub(in crate::desktop) fn moment_still_welcome(&self, moment: &Moment) -> bool {
        let now = Instant::now();
        let c = &self.companion;
        if c.initiative.silent
            || c.initiative.focused(now)
            || !c.milestones
            || self.conversation_busy()
            || c.notebook(&self.comment_binding()).no_chatter()
        {
            return false;
        }
        match moment {
            Moment::MapChanged { to, .. } => c.state.zone(now) == Some(to.as_str()),
            Moment::LevelUp { to, .. } => c.state.player(now).is_some_and(|p| p.level == *to),
            Moment::CharacterChanged => false,
        }
    }

    pub(in crate::desktop) fn poll_initiative(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        let live = self.companion.live.clone();
        let captured =
            super::super::current_snapshot(self.session.as_ref(), self.snapshot.as_deref())
                .is_some();
        let speaking = self.conversation_busy();
        let paused = !captured
            || speaking
            || self.companion.queued.is_some()
            || self.companion.event.is_some()
            || self.companion.initiative.silent
            || self.watch.needs_attention(now);
        // Playing our own line is normal. Drafts, attention warnings,
        // pauses in capture and other events invalidate a silence sample.
        let interrupted = !captured
            || self.input.has_speech()
            || self.manual_input_active()
            || !self.draft.trim().is_empty()
            || self.companion.queued.is_some()
            || self.companion.event.is_some()
            || self.watch.needs_attention(now);
        self.poll_detail(ctx, now, interrupted);
        let d = &mut self.companion.initiative;
        if paused {
            if interrupted {
                d.suspend_silence();
            }
            if speaking {
                d.rhythm.busy(now);
            }
            d.status = if !captured {
                "等待捕捉到游戏场景"
            } else {
                "正在操作或对话，先不打扰"
            };
            d.cancel();
            if let Some(s) = &live {
                s.set_automatic(false);
            }
            if d.running() {
                if let Some(scope) = d.rhythm.scope.clone() {
                    d.take_line(now, &scope);
                } else {
                    d.pending = None;
                }
                ctx.request_repaint_after(Duration::from_millis(250));
            }
            return;
        }
        if !d.enabled && live.is_none() && !d.running() {
            return;
        }
        if !d.running() && d.next_check.is_some_and(|t| now < t) {
            return;
        }
        d.next_check = Some(now + Duration::from_secs(1));
        self.consider_chat(ctx, now);
    }

    fn consider_chat(&mut self, ctx: &egui::Context, now: Instant) {
        let binding = self.comment_binding();
        self.companion.initiative.bind(&binding.scope);
        self.companion.expire_opening(&binding, now);
        let notes = self.companion.notebook(&binding);
        let denied = notes.no_chatter();
        let d = &mut self.companion.initiative;
        let pace = Pace::for_chat(d, &notes, now);
        d.effective = (d.enabled && !denied).then_some(pace);
        d.attempts
            .retain(|t| now.saturating_duration_since(*t) < HOUR);
        if let Some(shared) = &self.companion.live {
            let count = shared.automatic_requests();
            if count > d.rhythm.visual_count {
                d.rhythm.visual = Some((now, d.rhythm.scene.clone()));
                d.rhythm.visual_count = count;
            }
            shared.set_automatic(
                !denied
                    && !d.running()
                    && d.scheduled.is_none()
                    && !d.flow.holding(now)
                    && d.rhythm.may_compare(now),
            );
        }
        if denied || d.focused(now) || d.waiting() || self.companion.reflection.running() {
            d.cancel();
        }
        if d.running() || d.scheduled.is_some() {
            if let Some((seed, text)) = d.take_line(now, &binding.scope)
                && d.rhythm.fresh(now)
                && notes.permits_seed(&seed.topic)
                && self.companion.public_label(&seed.topic, now)
                && self.companion.recall_ready(&binding, &seed.topic)
                && (!matches!(seed.kind, "recall" | "recalled_thread")
                    || (self.companion.initiative.long_term
                        && notes.permits_recall(&seed.topic)
                        && seed.hint.as_ref().is_none_or(|h| notes.permits_recall(h))))
                && !notes.blocks(&seed.reason)
                && !(seed.off_game && notes.game_only())
                && !denied
                && notes.permits_seed(&text)
                && !((notes.quiet() || notes.fact("闲聊追问") == Some("避免追问"))
                    && text.contains(['？', '?']))
                && self.can_narrate(now)
                && self.companion.allow(&binding, &text)
                && !self.companion.recent(&binding, &seed.key, 3600)
            {
                // Mark the selected thread only on delivery, even if the
                // generated sentence uses a pronoun rather than its label.
                if matches!(seed.kind, "later" | "thread" | "recalled_thread") {
                    let c = &mut self.companion;
                    for db in [
                        Some(&c.session),
                        c.saved
                            .as_ref()
                            .filter(|_| binding.identified && c.use_saved),
                    ]
                    .into_iter()
                    .flatten()
                    {
                        if let Err(e) = db.resume(&binding.scope, &seed.topic) {
                            c.error = Some(e.to_string());
                        }
                    }
                }
                if matches!(seed.kind, "recall" | "recalled_thread") {
                    self.companion
                        .mark_association(&binding, &seed.topic, false);
                }
                self.remember_comment(&text, Some(&seed.key));
                self.companion.initiative.delivered(now, &seed, &text);
                self.commentary(ctx, "溪灯  /  闲聊", text, false);
            }
            if let Some(plan) = &self.companion.initiative.scheduled {
                ctx.request_repaint_after(
                    plan.due
                        .saturating_duration_since(now)
                        .min(Duration::from_secs(1)),
                );
            }
            return;
        }
        // Keep the visual comparison gate above active. The separate text-only
        // social session uses OpenAI events that Omni doesn't implement.
        if self.watch.bailian() {
            d.status = "百炼实时解说期间暂停自主闲聊";
            return;
        }
        if !d.enabled {
            return;
        }
        if denied {
            d.status = "已按你的偏好暂停主动聊天";
            return;
        }
        if d.flow.holding(now) {
            d.status = "给这段对话留点空当";
            return;
        }
        if self.companion.reflection.running() {
            d.status = "正在整理记忆，稍后再聊";
            return;
        }
        if let Err(reason) =
            d.rhythm
                .ready_at_pace(now, d.attempts.back().copied(), d.attempts.len(), pace)
        {
            d.status = reason;
            return;
        }
        if d.next_search.is_some_and(|t| now < t) {
            return;
        }
        d.next_search = Some(now + Duration::from_secs(30));
        let mut scene = Vec::new();
        if let Some(place) = self.companion.state.zone(now) {
            scene.push(place);
        }
        let level = self
            .companion
            .state
            .player(now)
            .map(|p| format!("{}级", p.level));
        scene.extend(level.as_deref());
        let brief = scene
            .iter()
            .copied()
            .filter(|s| {
                azeroth_companion::memory::known_chat_term(s)
                    || s.strip_suffix('级')
                        .is_some_and(|n| n.parse::<u8>().is_ok_and(|v| v > 0))
            })
            .collect::<Vec<_>>()
            .join(" · ");
        if let Some(frame) =
            super::super::current_snapshot(self.session.as_ref(), self.snapshot.as_deref())
        {
            scene.extend(frame.result.matches.iter().take(6).map(|e| e.name.as_str()));
        }
        let options = self.companion.candidates(&binding, &notes, &scene, now);
        let mut signals = scene.clone();
        signals.extend(
            options
                .iter()
                .filter(|s| s.nearby)
                .map(|s| s.topic.as_str()),
        );
        let recall = self
            .companion
            .associations(&binding, &notes, now, None, &signals);
        let Some(opportunity) = self
            .companion
            .initiative
            .with_recall(now, &notes, options, &brief, pace, recall)
        else {
            self.companion.initiative.status = "还没有合适的新话题";
            return;
        };
        let realtime = matches!(self.watch.live, Some(Connection::Realtime(_)));
        let route = if self.watch.live.is_some() {
            self.watch.route().1.to_owned()
        } else if self.has_model() {
            let (name, url) = self.vision_destination();
            format!("{name}\n{url}")
        } else {
            return;
        };
        if let Some(shared) = &self.companion.live {
            shared.set_automatic(false);
        }
        let config = self.reflection_settings(realtime);
        let locale = self.speech_locale();
        self.companion.initiative.begin(
            now,
            binding.scope,
            opportunity,
            ctx.clone(),
            move |payload, cancel| {
                let (settings, http) = config()?;
                ensure!(format!("{}\n{}", settings.model, settings.endpoint) == route);
                if realtime {
                    realtime::smalltalk_in(&settings, payload, cancel, locale)
                } else {
                    assistant::smalltalk_in(&settings, http, payload, cancel, locale)
                }
            },
        );
    }
}
