//! Only delivered, online player exchanges enter this queue. SQLite stays on
//! the desktop thread. A worker gets an immutable bounded projection and can
//! propose an update, but cannot access the notebook or publish a reply.
use super::{App, Binding, Companion, MUTED, Scope, egui};
use crate::desktop::{Mood, watch::Connection};
use anyhow::{Result, ensure};
use azeroth_companion::{assistant, realtime};
use batch::{Batch, Exchange, Update, WINDOW};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

mod batch;

#[cfg(test)]
mod tests;

const COOL_DOWN: Duration = Duration::from_secs(120);
const HOUR: Duration = Duration::from_secs(3600);
const MAX_AGE: Duration = Duration::from_secs(30 * 60);

/// Offline packaging check. The worker and SQLite are real, but the model
/// answer is synthetic, so no credential or game session is required.
pub(super) fn probe() -> Result<()> {
    use azeroth_companion::{
        model,
        pi::{Turn, TurnContext},
    };
    let mut companion = Companion::new();
    let binding = companion.binding(model::GAME, "reflection-probe");
    companion.reflection.enabled = true;
    companion.record_online(&binding, "这次也别等人齐了，咱们先走。", "那就先出发。");
    companion.record_online(
        &binding,
        "昨天没等队友一路逛完了，公会合照到二十级那天再挑地点吧。",
        "好呀。",
    );
    let batch = Batch::new(
        companion.reflection.turns.iter().cloned().collect(),
        0,
        companion.notebook(&binding),
    );
    companion.reflection.launch(Instant::now(), batch, egui::Context::default(), |payload,_| {
        let turn = Turn::begin(TurnContext::default(), "reflect", payload, 0)?;
        ensure!(turn.plan().policy.contains("evidence") && turn.plan().supplement.is_empty()
            && turn.plan().tools.is_empty(), "Pi 归纳未隔离");
        let reply = serde_json::json!({"changes":[
            {"kind":"preference","key":"组队偏好","text":"可能更自在地独自出发","anchor":"","evidence":[1,2]},
            {"kind":"thread","key":"公会合照","text":"合照地点还没选","anchor":"20级","evidence":[2]}
        ]});
        Ok((turn.finish(&reply.to_string())?,None))
    });
    let start = Instant::now();
    loop {
        if let Some(delta) = companion.reflection.poll() {
            companion.accept_reflection(&binding, delta)?;
            break;
        }
        ensure!(
            companion.reflection.job.is_some() && start.elapsed() < Duration::from_secs(8),
            "后台归纳未完成"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let book = companion.notebook(&binding);
    ensure!(
        book.insights().len() == 2
            && !book.context("", &["19级"]).contains("合照地点")
            && book.context("", &["20级"]).contains("合照地点"),
        "场景记忆召回失败"
    );
    Ok(())
}

struct Job {
    cancelled: Arc<AtomicBool>,
    result: Receiver<Outcome>,
}

struct Outcome {
    tokens: Option<u64>,
    update: Result<Update>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

pub(super) struct Reflection {
    enabled: bool,
    hourly_limit: usize,
    starts: VecDeque<Instant>,
    attempts: usize,
    tokens: u64,
    reported: usize,
    status: String,
    scope: Option<Scope>,
    turns: VecDeque<Exchange>,
    last: Option<Instant>,
    submitted: u64,
    sequence: u64,
    job: Option<Job>,
}

impl Default for Reflection {
    fn default() -> Self {
        Self {
            enabled: false,
            hourly_limit: 6,
            starts: VecDeque::new(),
            attempts: 0,
            tokens: 0,
            reported: 0,
            status: String::new(),
            scope: None,
            turns: VecDeque::new(),
            last: None,
            submitted: 0,
            sequence: 0,
            job: None,
        }
    }
}

impl Reflection {
    pub(super) fn controls(&mut self, ui: &mut egui::Ui, connected: bool) {
        if ui
            .add_enabled(
                connected || self.enabled,
                egui::Checkbox::new(&mut self.enabled, "本次允许 Pi 在后台归纳对话"),
            )
            .changed()
        {
            self.discard();
        }
        if self.enabled {
            ui.colored_label(MUTED, "空闲时向原模型发送最近 2–6 轮问答摘录及已授权的小记，可能额外计费。推测会单独标注。");
            ui.add(egui::Slider::new(&mut self.hourly_limit, 1..=12).text("次 / 小时"));
            ui.colored_label(
                MUTED,
                "两次至少间隔 2 分钟。每次最多生成 384 Token，不附图、不重试。",
            );
            let label = if self
                .job
                .as_ref()
                .is_some_and(|j| !j.cancelled.load(Ordering::Acquire))
            {
                "正在后台整理…".into()
            } else if self.starts.len() >= self.hourly_limit {
                "本小时已达上限，稍后自动恢复".into()
            } else if self.new_count() > 0 {
                format!("待整理 {} 轮 · 空闲后合并处理", self.new_count())
            } else if self.status.is_empty() {
                "等待新的在线对话".into()
            } else {
                self.status.clone()
            };
            ui.label(label);
        }
        if self.attempts > 0 {
            ui.colored_label(
                MUTED,
                format!(
                    "本次运行已发起 {} 次归纳，{} 次返回用量，共 {} Token",
                    self.attempts, self.reported, self.tokens
                ),
            );
        }
    }

    pub(super) fn disable(&mut self) {
        self.enabled = false;
        self.discard();
    }

    pub(super) fn running(&self) -> bool {
        self.job.is_some()
    }

    fn cancel(&self) {
        if let Some(job) = &self.job {
            job.cancelled.store(true, Ordering::Release);
        }
    }

    fn discard(&mut self) {
        // Keep the receiver until the worker exits. Even toggling consent off
        // and on quickly cannot create two outstanding model requests.
        self.cancel();
        self.scope = None;
        self.turns.clear();
        self.last = None;
        self.submitted = 0;
        self.status.clear();
    }

    fn observe(
        &mut self,
        scope: &Scope,
        question: &str,
        answer: &str,
        now: Instant,
    ) -> Option<u64> {
        if !self.enabled {
            return None;
        }
        if [
            "忘掉",
            "忘记我",
            "别记住",
            "不要记",
            "别记录",
            "别保存",
            "不许记",
            "不要保存",
            "删除记忆",
        ]
        .iter()
        .any(|s| question.contains(s))
        {
            self.discard();
            return None;
        }
        if self.scope.as_ref() != Some(scope)
            || self
                .last
                .is_some_and(|t| now.saturating_duration_since(t) >= MAX_AGE)
        {
            self.discard();
        }
        // Never reuse an outstanding review link after a discard/reset.
        let id = self.sequence + 1;
        let turn = Exchange::new(id, question, answer)?;
        self.last = Some(now);
        if self
            .turns
            .back()
            .is_some_and(|old| batch::distinctive(&old.user) == batch::distinctive(&turn.user))
        {
            return None;
        }
        self.cancel();
        self.sequence = id;
        self.scope = Some(scope.clone());
        self.turns.push_back(turn);
        if self.turns.len() > WINDOW {
            self.turns.pop_front();
        }
        Some(id)
    }

    fn new_count(&self) -> usize {
        self.turns.iter().filter(|t| t.id > self.submitted).count()
    }

    fn delay(&self, now: Instant) -> Option<Duration> {
        if !self.enabled || self.job.is_some() || self.turns.len() < 2 || self.new_count() == 0 {
            return None;
        }
        // Busy conversations are batched quickly. Short exchanges, including
        // one changed decision after an earlier summary, get more idle time.
        let mut due = self.last? + Duration::from_secs(if self.new_count() >= 4 { 12 } else { 45 });
        if let Some(time) = self.starts.back() {
            due = due.max(*time + COOL_DOWN);
        }
        if self.starts.len() >= self.hourly_limit {
            due = due.max(self.starts[self.starts.len() - self.hourly_limit] + HOUR);
        }
        Some(due.saturating_duration_since(now))
    }

    fn launch(
        &mut self,
        now: Instant,
        batch: Batch,
        ctx: egui::Context,
        run: impl FnOnce(&str, &AtomicBool) -> Result<(String, Option<u64>)> + Send + 'static,
    ) {
        let (tx, result) = mpsc::sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        self.job = Some(Job {
            cancelled: cancel.clone(),
            result,
        });
        self.starts.push_back(now);
        self.attempts += 1;
        self.submitted = batch.turns.last().unwrap().id;
        let started = std::thread::Builder::new()
            .name("pi-memory".into())
            .spawn(move || {
                let mut tokens = None;
                let update = (|| {
                    let payload = batch.encode()?;
                    ensure!(!cancel.load(Ordering::Acquire));
                    let (response, used) = run(&payload, &cancel)?;
                    tokens = used;
                    batch.validate(&response)
                })();
                let _ = tx.send(Outcome { tokens, update });
                ctx.request_repaint();
            });
        if started.is_err() {
            self.job = None;
            self.status = "未能启动后台任务，保留原记忆".into();
        }
    }

    fn poll(&mut self) -> Option<Update> {
        let result = match self.job.as_ref()?.result.try_recv() {
            Err(TryRecvError::Empty) => return None,
            result => result,
        };
        let job = self.job.take()?;
        if let Ok(Outcome {
            tokens: Some(used), ..
        }) = &result
        {
            self.tokens = self.tokens.saturating_add(*used);
            self.reported += 1;
        }
        if job.cancelled.load(Ordering::Acquire) || !self.enabled {
            return None;
        }
        match result {
            Ok(Outcome {
                update: Ok(update), ..
            }) => Some(update),
            _ => {
                self.status = "本次未能归纳，保留原记忆。收到新对话后再试。".into();
                None
            }
        }
    }
}

impl Companion {
    pub(in crate::desktop) fn record_online(
        &mut self,
        binding: &Binding,
        question: &str,
        answer: &str,
    ) {
        let turn = if answer.is_empty() && self.selected_silence(binding, question) {
            self.notes = None;
            for db in [
                Some(&self.session),
                self.saved.as_ref().filter(|_| binding.identified),
            ]
            .into_iter()
            .flatten()
            {
                if let Err(e) = db.record_silent_statement(&binding.scope, question) {
                    self.error = Some(format!("保存玩家偏好失败 · {e}"));
                }
            }
            None
        } else {
            self.record(binding, question, answer);
            self.reflection
                .observe(&binding.scope, question, answer, Instant::now())
        };
        self.complete_reply(binding, question, answer, turn);
        self.note_exchange(binding, question, answer, Instant::now());
        self.finish_dialogue(binding, question, answer, Instant::now());
    }

    pub(in crate::desktop) fn discard_reflection(&mut self) {
        self.reflection.discard();
    }

    pub(in crate::desktop) fn prioritize_question(&self) {
        self.reflection.cancel();
    }

    fn accept_reflection(&mut self, binding: &Binding, update: Update) -> Result<()> {
        ensure!(self.reflection.enabled && self.reflection.scope.as_ref() == Some(&binding.scope));
        let engaged = update
            .engaged
            .is_some_and(|id| self.confirm_engagement(binding, id));
        if update.changes.is_empty() {
            self.reflection.status = if engaged {
                "已根据接话更新闲聊偏好"
            } else {
                "已整理，没有新的可靠线索"
            }
            .into();
            return Ok(());
        }
        self.session
            .apply_evidenced(&binding.scope, &update.changes, &update.redirects)?;
        self.notes = None;
        if let Some(db) = self.saved.as_ref().filter(|_| binding.identified) {
            db.apply_evidenced(&binding.scope, &update.changes, &update.redirects)?;
        }
        self.reflection.status = format!("上次整理已处理 {} 条线索", update.changes.len());
        Ok(())
    }
}

impl App {
    pub(in crate::desktop) fn poll_reflection(&mut self, ctx: &egui::Context) {
        if self.watch.bailian() {
            self.companion.discard_reflection();
            // Drain a cancelled job from the previous model once it exits.
            let _ = self.companion.reflection.poll();
            return;
        }
        let now = Instant::now();
        let r = &mut self.companion.reflection;
        r.starts
            .retain(|t| now.saturating_duration_since(*t) < HOUR);
        if r.scope.is_none() && r.job.is_none() {
            return;
        }
        let binding = self.comment_binding();
        let r = &mut self.companion.reflection;
        if r.scope.as_ref() != Some(&binding.scope)
            || r.last
                .is_some_and(|t| now.saturating_duration_since(t) >= MAX_AGE)
        {
            r.discard();
        }
        if r.job.is_some() {
            ctx.request_repaint_after(Duration::from_secs(1));
        } else if let Some(last) = r.last {
            ctx.request_repaint_after((last + MAX_AGE).saturating_duration_since(now));
        }
        // A completed player reply invalidates old results in observe(). Do
        // not commit an older interpretation while a correction is in flight.
        if self.busy()
            || self.mood != Mood::Idle
            || self.input.has_speech()
            || self.watch.responding()
            || !self.watch.partial.is_empty()
        {
            ctx.request_repaint_after(Duration::from_secs(1));
            return;
        }
        if let Some(update) = self.companion.reflection.poll() {
            if self.companion.accept_reflection(&binding, update).is_err() {
                self.companion.reflection.status = "归纳结果未能完整保存，请检查记忆库".into();
            }
            self.refresh_live_context();
        }
        let r = &self.companion.reflection;
        let Some(delay) = r.delay(now) else {
            return;
        };
        if !delay.is_zero() {
            ctx.request_repaint_after(delay.min(MAX_AGE));
            return;
        }
        if self.companion.initiative.running() {
            ctx.request_repaint_after(Duration::from_secs(1));
            return;
        }
        let realtime = matches!(self.watch.live, Some(Connection::Realtime(_)));
        let route = if self.watch.live.is_some() {
            self.watch.route().1.to_owned()
        } else if self.has_model() {
            let (model, url) = self.vision_destination();
            format!("{model}\n{url}")
        } else {
            self.companion.discard_reflection();
            return;
        };
        let config = self.reflection_settings(realtime);
        let overlap = r.turns.len().saturating_sub(r.new_count() + 2);
        let book = self.companion.notebook(&binding);
        let review = self
            .companion
            .initiative
            .review_for_batch(&binding.scope, &book);
        let mut batch = Batch::new(
            r.turns.iter().skip(overlap).cloned().collect(),
            r.submitted,
            book,
        );
        batch.attach_review(review);
        self.companion
            .reflection
            .launch(now, batch, ctx.clone(), move |payload, cancel| {
                let (settings, http) = config()?;
                ensure!(format!("{}\n{}", settings.model, settings.endpoint) == route);
                if realtime {
                    realtime::reflect(&settings, payload, cancel)
                } else {
                    assistant::reflect(&settings, http, payload, cancel)
                }
            });
        ctx.request_repaint_after(Duration::from_secs(1));
    }
}
