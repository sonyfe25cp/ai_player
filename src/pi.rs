//! Pi Agent Core bridge. One turn owns a private, bounded JSON-lines channel.
//! The child gets no endpoint, key, raw frame, microphone or filesystem tools.
use crate::{knowledge, model};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, Mutex, RwLock, mpsc},
    time::{Duration, Instant},
};

pub(crate) const REFLECTION_TIMEOUT: Duration = Duration::from_secs(15);

mod dialogue;
pub use dialogue::{Action, Choice, Decision, Dialogue, Interest};

#[derive(Clone)]
pub struct TurnContext {
    pub game: String,
    pub model: String,
    pub memory: String,
    pub observed: Value,
    pub voice: bool,
    /// Desktop selection for spoken replies, independent of input transcription.
    pub reply_locale: Option<&'static str>,
    pub tools_enabled: bool,
    pub dialogue: Option<Dialogue>,
    /// One-shot receipt owned by this submitted question, never a session-wide slot.
    pub decision: Option<Decision>,
}

impl Default for TurnContext {
    fn default() -> Self {
        Self {
            game: model::GAME.into(),
            model: String::new(),
            memory: String::new(),
            observed: Value::Null,
            voice: false,
            reply_locale: None,
            tools_enabled: true,
            dialogue: None,
            decision: None,
        }
    }
}

#[derive(Clone, Default)]
pub struct SharedContext {
    context: Arc<RwLock<TurnContext>>,
    automatic: Arc<Mutex<Automatic>>,
}
impl SharedContext {
    pub fn new(context: TurnContext) -> Self {
        Self {
            context: Arc::new(RwLock::new(context)),
            ..Self::default()
        }
    }
    pub fn snapshot(&self) -> TurnContext {
        self.context.read().unwrap().clone()
    }
    pub fn replace(&self, context: TurnContext) {
        *self.context.write().unwrap() = context;
    }

    /// Opt in before starting a session. Replacing OCR, memory or the question
    /// snapshot must not reset the spending window shared by both transports.
    pub fn manage_automatic(&self) {
        let mut state = self.automatic.lock().unwrap();
        if !state.managed || state.allowed {
            state.managed = true;
            state.allowed = false;
            state.epoch += 1;
        }
    }

    pub fn set_automatic(&self, allowed: bool) {
        let mut state = self.automatic.lock().unwrap();
        if state.managed && state.allowed != allowed {
            state.allowed = allowed;
            state.epoch += 1;
        }
    }

    /// Cumulative dispatch count. The separate hourly window rolls forward.
    pub fn automatic_requests(&self) -> usize {
        self.automatic.lock().unwrap().count
    }
}

// Compare locally against the last *requested* scene, not the previous frame.
// Sparse cursor movement, compression noise and tiny HUD changes should not
// trigger a turn. Slow changes can still accumulate into a different scene.
pub(crate) struct Scene {
    size: (u32, u32),
    cells: [[u8; 3]; 12 * 8],
}

impl Scene {
    pub(crate) fn sample(image: &image::RgbaImage) -> Arc<Self> {
        let (w, h) = image.dimensions();
        let mut cells = [[0; 3]; 12 * 8];
        if w != 0 && h != 0 {
            for (i, rgb) in cells.iter_mut().enumerate() {
                let x = (2 * (i % 12) + 1) * w as usize / 24;
                let y = (2 * (i / 12) + 1) * h as usize / 16;
                let (x, y) = (x as u32, y as u32);
                let mut sum = [0u16; 3];
                let mut count = 0;
                for row in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                    for col in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                        let pixel = image.get_pixel(col, row);
                        for k in 0..3 {
                            sum[k] += u16::from(pixel[k]);
                        }
                        count += 1;
                    }
                }
                *rgb = sum.map(|v| (v / count) as u8);
            }
        }
        Arc::new(Self {
            size: (w, h),
            cells,
        })
    }

    pub(crate) fn differs(&self, old: &Scene) -> bool {
        if self.size != old.size {
            return true;
        }
        // Require both coverage and contrast. A dozen patches fluctuating
        // just above the noise floor should not spend a whole model turn.
        let mut changed = 0;
        let mut contrast = 0;
        for (a, b) in self.cells.iter().zip(&old.cells) {
            let delta: u32 = (0..3).map(|k| u32::from(a[k].abs_diff(b[k]))).sum();
            if delta >= 60 {
                changed += 1;
                contrast += delta.min(180);
                if changed >= 12 && contrast >= 96 * 3 * 5 {
                    return true;
                }
            }
        }
        false
    }

    /// On a hard cut, the prior scene is a poor reference for unsolicited
    /// observations. Explicit questions can still compare across a cut.
    pub(crate) fn overlaps(&self, old: &Scene) -> bool {
        self.size == old.size
            && self
                .cells
                .iter()
                .zip(&old.cells)
                .filter(|(a, b)| (0..3).map(|k| u16::from(a[k].abs_diff(b[k]))).sum::<u16>() < 60)
                .nth(23)
                .is_some()
    }
}

#[derive(Default)]
struct Automatic {
    managed: bool,
    allowed: bool,
    epoch: u64,
    count: usize,
    recent: VecDeque<Instant>,
    quiet: u8,
    scene: Option<Arc<Scene>>,
}

impl Automatic {
    fn due(&mut self, now: Instant) -> bool {
        if !self.managed {
            return true;
        }
        while self
            .recent
            .front()
            .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(3600))
        {
            self.recent.pop_front();
        }
        let wait = Duration::from_secs(60 << self.quiet.saturating_sub(1).min(3));
        self.allowed
            && self.recent.len() < 12
            && self
                .recent
                .back()
                .is_none_or(|t| now.duration_since(*t) >= wait)
    }

    fn changed(&self, scene: Option<&Arc<Scene>>) -> bool {
        !self.managed || scene.is_some_and(|s| self.scene.as_ref().is_none_or(|old| s.differs(old)))
    }
}

/// Empty permits are for explicit questions, confirmed events and legacy
/// sessions. Revocation invalidates a pending automatic turn even if permission
/// is re-enabled before its network result reaches the desktop.
#[derive(Clone, Default)]
pub(crate) struct AutomaticPermit(Option<(Arc<Mutex<Automatic>>, u64)>);

impl AutomaticPermit {
    pub(crate) fn prepare(context: Option<&SharedContext>) -> Option<Self> {
        let Some(context) = context else {
            return Some(Self::default());
        };
        let mut state = context.automatic.lock().unwrap();
        state
            .due(Instant::now())
            .then(|| Self(Some((context.automatic.clone(), state.epoch))))
    }

    pub(crate) fn valid(&self) -> bool {
        self.0
            .as_ref()
            .is_none_or(|(gate, epoch)| gate.lock().unwrap().epoch == *epoch)
    }

    pub(crate) fn changed(&self, scene: Option<&Arc<Scene>>) -> bool {
        self.0.as_ref().is_none_or(|(gate, epoch)| {
            let state = gate.lock().unwrap();
            state.epoch == *epoch && state.changed(scene)
        })
    }

    pub(crate) fn start(&self, scene: Option<&Arc<Scene>>) -> bool {
        self.start_at(scene, Instant::now())
    }

    fn start_at(&self, scene: Option<&Arc<Scene>>, now: Instant) -> bool {
        let Some((gate, epoch)) = &self.0 else {
            return true;
        };
        let mut state = gate.lock().unwrap();
        if state.epoch != *epoch || !state.due(now) || !state.changed(scene) {
            return false;
        }
        if state.managed {
            state.count += 1;
            state.recent.push_back(now);
            state.scene = scene.cloned();
        }
        true
    }

    pub(crate) fn delivered(&self, quiet: bool) {
        if let Some((gate, epoch)) = &self.0 {
            let mut state = gate.lock().unwrap();
            if state.epoch == *epoch && state.managed {
                state.quiet = if quiet {
                    state.quiet.saturating_add(1)
                } else {
                    0
                };
            }
        }
    }
}

#[derive(Clone, Deserialize, Default, Debug)]
pub struct Plan {
    pub policy: String,
    pub supplement: String,
    pub tools: Vec<Value>,
    pub results: Vec<Value>,
    /// Transport limits come from the desktop, never from generated text.
    #[serde(skip)]
    pub dialogue: Option<Dialogue>,
    #[serde(skip)]
    pub(crate) reply_locale: Option<&'static str>,
}

impl Plan {
    pub(crate) fn spoken_instructions(&self, original: &str) -> String {
        match self.reply_locale.and_then(crate::voice_packs::find) {
            Some(pack) => pack.instructions(original),
            None => original.into(),
        }
    }
}

struct Worker {
    child: Child,
    input: ChildStdin,
    events: mpsc::Receiver<Value>,
}

// Resolve the executable in the caller's trusted PATH before clearing the
// worker environment. On Unix an env-cleared Command may otherwise search
// only /bin:/usr/bin, which breaks non-system Node installations.
fn development_node() -> Result<PathBuf> {
    let name = if cfg!(windows) { "node.exe" } else { "node" };
    let path = std::env::var_os("PATH").context("无法定位 Node：缺少 PATH")?;
    for dir in std::env::split_paths(&path).filter(|dir| dir.is_absolute()) {
        let candidate = dir.join(name);
        let Ok(metadata) = candidate.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o111 == 0 {
                continue;
            }
        }
        return candidate.canonicalize().context("无法解析 Node 路径");
    }
    bail!("未在绝对 PATH 目录中找到 Node.js，请检查 Node.js 22.19+")
}

fn command() -> Result<Command> {
    let mut cmd;
    if let Some(version) = option_env!("XIDENG_VERSION").filter(|s| !s.is_empty()) {
        let root = std::env::current_exe()?
            .parent()
            .context("无法定位溪灯")?
            .join(format!("pi-{version}"));
        ensure!(
            root.join("worker.cjs").is_file() && root.join("node.exe").is_file(),
            "缺少 Pi 运行环境。请将 pi-{version} 目录和溪灯程序放在一起。"
        );
        cmd = Command::new(root.join("node.exe"));
        cmd.arg(root.join("worker.cjs"));
    } else {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("agent");
        ensure!(
            root.join("node_modules/@earendil-works/pi-agent-core")
                .is_dir(),
            "Pi 尚未安装，请运行 npm --prefix agent ci --ignore-scripts。"
        );
        cmd = Command::new(development_node()?);
        cmd.arg(root.join("main.mjs"));
    }
    // No NODE_OPTIONS preloads or provider environment variables in the worker.
    cmd.env_clear();
    for name in ["SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    Ok(cmd)
}

impl Worker {
    fn start() -> Result<Self> {
        let mut child = command()?
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("无法启动 Pi，请检查 Node.js 22.19+ 和 Pi 运行环境")?;
        let input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let (tx, events) = mpsc::sync_channel(4);
        std::thread::spawn(move || {
            loop {
                let mut line = Vec::new();
                if !matches!(
                    output
                        .by_ref()
                        .take(256 * 1024)
                        .read_until(b'\n', &mut line),
                    Ok(1..)
                ) || line.last() != Some(&b'\n')
                {
                    break;
                }
                let Ok(value) = serde_json::from_slice(&line) else {
                    break;
                };
                if tx.send(value).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            input,
            events,
        })
    }
    fn send(&mut self, message: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&message)?;
        ensure!(bytes.len() <= 256 * 1024, "Pi 单次消息过长");
        bytes.push(b'\n');
        self.input.write_all(&bytes).context("Pi 已断开")
    }
    fn reply(&mut self, value: Value) -> Result<()> {
        self.send(json!({"type":"result","value":value}))
    }
    fn read(&mut self, deadline: Option<Instant>) -> Result<Value> {
        let timeout = Duration::from_secs(3);
        let remaining = deadline.map_or(timeout, |until| {
            timeout.min(until.saturating_duration_since(Instant::now()))
        });
        self.events
            .recv_timeout(remaining)
            .context("Pi 没有响应，请检查 Node 版本、运行文件和依赖")
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Closing a turn is definitive, including a transport error, interruption
        // or a late result from a disconnected capture.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The pilot has exactly one request and one terminal proposal. Do not route
/// it through Turn::next, which also handles memories, transcripts and OCR.
pub(crate) struct PilotTurn(Worker);

impl PilotTurn {
    pub(crate) fn begin(model: &str, policy: &str, question: &str) -> Result<Self> {
        let mut worker = Worker::start()?;
        worker.send(json!({
            "protocol":1, "mode":"pilot", "frames":1, "model":model,
            "policy":policy, "question":question
        }))?;
        ensure!(
            worker.read(None)?
                == json!({
                    "action":"pilot_completion",
                    "args":{"tool":"propose_game_action", "policy":policy, "question":question}
                }),
            "Pi 游戏动作请求与当前委托不符"
        );
        Ok(Self(worker))
    }

    pub(crate) fn finish(mut self, text: String) -> Result<String> {
        ensure!(text.chars().count() < 1500, "模型动作回复过长");
        self.0.reply(json!({"text":text}))?;
        // A Pi result grants no input authority. Accept only the model's
        // original bytes so the final Rust parser can detect duplicate keys.
        ensure!(
            self.0.read(None)? == json!({"type":"done", "text":text}),
            "Pi 未收到单个符合当前授权范围的游戏动作"
        );
        Ok(text)
    }
}

pub struct CompletedAnswer {
    pub text: String,
    pub sources: Vec<knowledge::Citation>,
}

const MAX_CITATIONS: usize = 4;

pub struct Turn {
    worker: Worker,
    context: TurnContext,
    knowledge: knowledge::KnowledgeScope,
    sources: Vec<knowledge::Citation>,
    plan: Plan,
    question: String,
    frames: usize,
    step: u8,
    actions: u8,
    focused: bool,
    background_deadline: Option<Instant>,
}

impl Turn {
    pub fn begin(
        mut context: TurnContext,
        mode: &str,
        question: &str,
        frames: usize,
    ) -> Result<Self> {
        ensure!(mode != "pilot", "游戏动作只能通过独立的提议通道提交");
        let background_deadline =
            matches!(mode, "reflect" | "smalltalk").then(|| Instant::now() + REFLECTION_TIMEOUT);
        if background_deadline.is_some() {
            ensure!(frames == 0, "后台文字请求不接受画面");
            // Keep only a model binding, even if the caller supplied a regular
            // question context containing a transcript, OCR or a memory dump.
            context = TurnContext {
                model: context.model,
                tools_enabled: false,
                ..TurnContext::default()
            };
        }
        if !matches!(mode, "qa" | "timed" | "realtime")
            || question.trim().is_empty()
            || question.trim_start().starts_with("【溪灯事件】")
            || frames > 0
        {
            if context.dialogue.take().is_some() {
                context.memory.clear();
            }
        } else if context.dialogue.is_some() {
            context.tools_enabled = false;
            context.observed = Value::Null;
        }
        let mut worker = Worker::start()?;
        context.tools_enabled &= mode == "qa" && !question.is_empty();
        context.voice &= !question.is_empty();
        worker.send(
            json!({"protocol":1,"mode":mode,"question":question,"voice":context.voice,
            "frames":frames,"toolsEnabled":context.tools_enabled}),
        )?;
        let knowledge = knowledge::scope(&context.game);
        let mut turn = Self {
            worker,
            context,
            knowledge,
            sources: Vec::new(),
            plan: Plan::default(),
            question: question.to_owned(),
            frames,
            step: 0,
            actions: 0,
            focused: mode == "focus",
            background_deadline,
        };
        ensure!(turn.next()?.is_none(), "Pi 未请求模型");
        Ok(turn)
    }

    fn next(&mut self) -> Result<Option<String>> {
        while self.actions < 20 {
            let request = self.worker.read(self.background_deadline)?;
            self.actions += 1;
            if request["type"] == "done" {
                let text = request["text"].as_str().context("Pi 未提供文本")?;
                ensure!(text.len() <= 16_384, "Pi 回复过长");
                return Ok(Some(text.into()));
            }
            let args = &request["args"];
            let action = request["action"].as_str().unwrap_or_default();
            if self.background_deadline.is_some() {
                ensure!(
                    matches!(
                        (self.actions, action),
                        (1, "select_model") | (2, "stream_completion")
                    ),
                    "后台文字请求只允许一次模型调用"
                );
            }
            let value = match action {
                "select_model" => json!({"model":self.context.model}),
                "read_transcript" if self.context.voice => json!(self.question),
                "inspect_frame" if self.frames > 0 => json!({"count":self.frames,"frozen":true}),
                "read_ocr" if !self.focused => self.context.observed.clone(),
                "recall_memory" if !self.focused => {
                    let values = self
                        .context
                        .memory
                        .lines()
                        .map(|line| {
                            serde_json::from_str::<Value>(line).unwrap_or_else(|_| json!(line))
                        })
                        .collect::<Vec<_>>();
                    match values.len() {
                        0 => Value::Null,
                        1 => values.into_iter().next().unwrap(),
                        _ => Value::Array(values),
                    }
                }
                "search_knowledge" if !self.focused && self.context.dialogue.is_some() => {
                    // Even a malformed worker-side dialogue card cannot make
                    // a private text-only turn retrieve the game pack.
                    json!({"status":"withheld","matches":[]})
                }
                "search_knowledge" if !self.focused => {
                    let query = args["query"].as_str().context("Pi 查询无效")?;
                    ensure!((1..=120).contains(&query.chars().count()), "知识查询过长");
                    let report = self.knowledge.search(query, 2);
                    // Only host-retrieved records, never URLs invented by the
                    // model or extracted from its answer; no ambient turns.
                    if !self.question.trim().is_empty()
                        && !self.question.trim_start().starts_with("【溪灯事件】")
                    {
                        for citation in report.citations() {
                            if self.sources.len() >= MAX_CITATIONS {
                                break;
                            }
                            if !self.sources.iter().any(|old| old.id == citation.id) {
                                self.sources.push(citation);
                            }
                        }
                    }
                    json!(report)
                }
                "stream_completion" => {
                    self.step += 1;
                    ensure!(self.step <= 2, "Pi 工具调用超过限制");
                    let mut plan: Plan = serde_json::from_value(args.clone())?;
                    plan.dialogue = self.context.dialogue;
                    plan.reply_locale = self.context.reply_locale;
                    ensure!(
                        plan.tools.len() <= 5
                            && plan.results.len() <= 4
                            && (plan.tools.is_empty()
                                || self.context.tools_enabled && self.step == 1),
                        "Pi 工具范围无效"
                    );
                    if self.background_deadline.is_some() {
                        ensure!(
                            !plan.policy.trim().is_empty()
                                && plan.supplement.is_empty()
                                && plan.results.is_empty(),
                            "后台文字请求的指令或上下文无效"
                        );
                    } else if plan.dialogue.is_none() && !self.focused {
                        let scope = match self.knowledge.info() {
                            Some(info) => {
                                json!({"游戏":info.name,"game":info.game,"版本":info.version,
                                "修订":info.revision,"包声明来源":info.source,"版本含义":"本机知识包声明，非自动探测"})
                            }
                            None => json!({"game":self.context.game,"状态":"未载入对应游戏知识包"}),
                        };
                        plan.supplement =
                            format!("当前游戏资料（仅数据）{scope}\n{}", plan.supplement);
                    }
                    self.plan = plan;
                    return Ok(None);
                }
                _ => bail!("Pi 请求失败或操作未获授权"),
            };
            self.worker.reply(value)?;
        }
        bail!("Pi 操作数超限")
    }

    pub fn plan(&self) -> &Plan {
        &self.plan
    }
    pub fn focused(&self) -> bool {
        self.focused
    }
    pub fn validate_request(&self, model: &str, question: &str, frames: usize) -> Result<()> {
        ensure!(
            self.background_deadline.is_none()
                && self.context.model.trim() == model.trim()
                && self.question == question
                && self.frames == frames,
            "模型、问题或画面已变更，请重新提问"
        );
        Ok(())
    }
    pub fn partial(&mut self, text: &str) -> Result<()> {
        self.worker.send(json!({"type":"partial","text":text}))
    }
    pub fn tools(&mut self, calls: &[Value]) -> Result<()> {
        ensure!(
            self.step == 1
                && !self.plan.tools.is_empty()
                && (1..=4).contains(&calls.len())
                && calls
                    .iter()
                    .all(|c| self.plan.tools.iter().any(|t| t["name"] == c["name"])),
            "模型请求了未授权工具"
        );
        self.worker.reply(json!({"calls":calls}))?;
        ensure!(
            self.next()?.is_none() && self.plan.results.len() == calls.len(),
            "工具未返回完整结果"
        );
        Ok(())
    }
    pub fn finish(self, text: &str) -> Result<String> {
        Ok(self.finish_with_sources(text)?.text)
    }

    pub fn finish_with_sources(mut self, text: &str) -> Result<CompletedAnswer> {
        self.worker.reply(json!({"text":text}))?;
        let text = self.next()?.context("Pi 意外请求了更多推理")?;
        let Some(dialogue) = self.plan.dialogue else {
            let sources = if matches!(
                text.trim_matches([' ', '\n', '「', '」', '。', '“', '”']),
                "" | "略"
            ) {
                Vec::new()
            } else {
                self.sources
            };
            return Ok(CompletedAnswer { text, sources });
        };
        let (body, concept) = dialogue::split_concept(&text, &self.context.memory);
        let (choice, answer) = dialogue.resolve(body);
        ensure!(
            !answer.is_empty() || choice.is_some_and(|c| c.action == Action::Quiet),
            "Pi 没有返回完整接话"
        );
        if let (Some(receipt), Some(choice)) = (&self.context.decision, choice) {
            receipt.complete(
                choice,
                concept.filter(|_| !matches!(choice.action, Action::Quiet | Action::Finish)),
            );
        }
        Ok(CompletedAnswer {
            text: answer,
            sources: Vec::new(),
        })
    }
    pub fn interrupt(mut self) {
        let _ = self.worker.send(json!({"type":"interrupt"}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    fn scene(level: u8) -> Arc<Scene> {
        Scene::sample(&RgbaImage::from_pixel(
            24,
            16,
            Rgba([level, level, level, 255]),
        ))
    }

    #[test]
    fn local_animation_needs_contrast_and_a_different_scene_can_be_a_hard_cut() {
        let base = scene(0);
        let mut weak = scene(0);
        Arc::get_mut(&mut weak).unwrap().cells[..16].fill([25; 3]);
        assert!(!weak.differs(&base));
        let mut panel = scene(0);
        Arc::get_mut(&mut panel).unwrap().cells[..16].fill([90; 3]);
        assert!(panel.differs(&base) && panel.overlaps(&base));
        let other = scene(160);
        assert!(other.differs(&base) && !other.overlaps(&base));
    }

    #[test]
    fn managed_budget_is_shared_atomic_and_rolling() {
        let context = SharedContext::default();
        let other = context.clone();
        context.set_automatic(false);
        let legacy = AutomaticPermit::prepare(Some(&other)).unwrap();
        assert!(legacy.start(None) && legacy.start(None));
        assert_eq!(context.automatic_requests(), 0);
        context.manage_automatic();
        assert!(!legacy.valid());
        assert!(AutomaticPermit::prepare(Some(&other)).is_none());
        context.set_automatic(true);
        let timed = AutomaticPermit::prepare(Some(&context)).unwrap();
        let realtime = AutomaticPermit::prepare(Some(&other)).unwrap();
        let start = Instant::now();
        assert!(timed.start_at(Some(&scene(0)), start));
        assert!(!realtime.start_at(Some(&scene(255)), start));
        assert!(!realtime.start_at(Some(&scene(255)), start + Duration::from_secs(59)));
        context.replace(TurnContext::default());
        for i in 1..12 {
            let current = scene(if i % 2 == 0 { 0 } else { 255 });
            assert!(realtime.start_at(Some(&current), start + Duration::from_secs(60 * i)));
        }
        assert!(!timed.start_at(Some(&scene(0)), start + Duration::from_secs(3599)));
        assert_eq!(other.automatic_requests(), 12);
        assert!(timed.start_at(Some(&scene(0)), start + Duration::from_secs(3600)));
        assert_eq!(context.automatic_requests(), 13);
        context.set_automatic(false);
        context.set_automatic(true);
        assert!(!timed.valid() && !realtime.valid());
        assert_eq!(context.automatic_requests(), 13);
    }

    #[test]
    fn sparse_changes_and_pixel_noise_do_not_spend_a_turn_and_quiet_replies_back_off() {
        let context = SharedContext::default();
        context.manage_automatic();
        context.set_automatic(true);
        let gate = AutomaticPermit::prepare(Some(&context)).unwrap();
        let start = Instant::now();
        assert!(gate.start_at(Some(&scene(0)), start));
        gate.delivered(true);
        let mut jitter = RgbaImage::from_pixel(24, 16, Rgba([5, 4, 3, 255]));
        jitter.put_pixel(1, 1, Rgba([255; 4]));
        assert!(!gate.start_at(
            Some(&Scene::sample(&jitter)),
            start + Duration::from_secs(60)
        ));
        assert!(gate.start_at(Some(&scene(255)), start + Duration::from_secs(60)));
        gate.delivered(true);
        assert!(!gate.start_at(Some(&scene(0)), start + Duration::from_secs(120)));
        assert!(gate.start_at(Some(&scene(0)), start + Duration::from_secs(180)));
        gate.delivered(false);
        assert!(gate.start_at(Some(&scene(255)), start + Duration::from_secs(240)));
        assert_eq!(context.automatic_requests(), 4);
    }

    #[test]
    fn knowledge_turn_exposes_only_pinned_pack_metadata_and_real_entry_sources() {
        let context = TurnContext {
            model: "test".into(),
            ..Default::default()
        };
        let turn = Turn::begin(context.clone(), "qa", "悬赏黑石氏族", 0).unwrap();
        let supplement = &turn.plan().supplement;
        assert!(supplement.contains(crate::model::REVISION));
        assert!(supplement.contains("国服 1.60.1.71542"));
        assert!(supplement.contains("https://wuxianwow.com/quest/128"));
        assert!(supplement.contains("matched") && supplement.contains("非自动探测"));
        let missing = Turn::begin(
            TurnContext {
                game: "missing-game".into(),
                ..context
            },
            "qa",
            "悬赏黑石氏族",
            0,
        )
        .unwrap();
        assert!(missing.plan().supplement.contains("unknown_game"));
        assert!(!missing.plan().supplement.contains("wuxianwow.com"));
    }

    #[test]
    fn completed_citations_are_bounded_deduplicated_host_results_not_model_links() {
        let context = TurnContext {
            model: "test".into(),
            ..Default::default()
        };
        let mut turn = Turn::begin(context.clone(), "qa", "悬赏黑石氏族", 0).unwrap();
        turn.tools(&[
            json!({"id":"a","name":"search_knowledge","arguments":{"query":"悬赏黑石氏族"}}),
            json!({"id":"b","name":"search_knowledge","arguments":{"query":"黑石勇士"}}),
            json!({"id":"c","name":"search_knowledge","arguments":{"query":"暴风城"}}),
        ])
        .unwrap();
        let answer = turn
            .finish_with_sources("参考 https://fabricated.example/link")
            .unwrap();
        assert!(answer.text.contains("fabricated.example"));
        assert_eq!(answer.sources.len(), MAX_CITATIONS);
        assert_eq!(
            answer
                .sources
                .iter()
                .filter(|s| s.id == "quest:128")
                .count(),
            1
        );
        assert!(answer.sources.iter().all(|s| s.game == crate::model::GAME
            && s.revision == crate::model::REVISION
            && !s.source.contains("fabricated.example")));
        let skipped = Turn::begin(context.clone(), "qa", "悬赏黑石氏族", 0)
            .unwrap()
            .finish_with_sources("略")
            .unwrap();
        assert!(skipped.sources.is_empty());
        let ambient = Turn::begin(context, "realtime", "【溪灯事件】悬赏黑石氏族任务", 1)
            .unwrap()
            .finish_with_sources("提示")
            .unwrap();
        assert!(ambient.sources.is_empty());
    }

    #[test]
    fn pi_cannot_retrieve_a_labeled_spoiler_even_by_exact_id() {
        let context = TurnContext {
            model: "test".into(),
            ..Default::default()
        };
        let mut turn = Turn::begin(context, "qa", "洛克莫丹的故事", 0).unwrap();
        assert!(!turn.plan().supplement.contains("秘密会面的地方"));
        assert!(!turn.plan().supplement.contains("story:loch-modan"));
        turn.tools(&[json!({"id":"hidden","name":"search_knowledge","arguments":{"query":"story:loch-modan"}})]).unwrap();
        let result = turn.plan().results[0]["text"].as_str().unwrap();
        assert!(result.contains("no_match"));
        assert!(!result.contains("秘密会面的地方") && !result.contains("story:loch-modan"));
    }

    #[test]
    fn smalltalk_is_text_only_and_does_not_load_the_game_or_regular_context() {
        let context = TurnContext {
            model: "test".into(),
            voice: true,
            observed: json!({"label":"private-ocr"}),
            memory: "private-memory".into(),
            ..TurnContext::default()
        };
        let payload = r#"{"topic":"采矿","reason":"任务间歇"}"#;
        assert!(Turn::begin(context.clone(), "smalltalk", payload, 1).is_err());
        let turn = Turn::begin(context, "smalltalk", payload, 0).unwrap();
        assert!(turn.plan().supplement.is_empty() && turn.plan().tools.is_empty());
        assert!(!turn.plan().policy.is_empty() && !turn.plan().policy.contains("private-"));
        assert_eq!(turn.finish("略").unwrap(), "略");
    }
}
