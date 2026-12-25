//! Only direct reads of a recognized game UI can stay on the local model.
//! This path never receives a remote API key or the conversation history.
use super::{
    App, MUTED,
    capture::QuestionFrame,
    egui,
    question_images::{self, Focus},
};
use anyhow::{Context, Result, ensure};
use azeroth_companion::assistant::{local_read, local_vision, preview, vision_probe};
use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

type Read = fn(&str, &str, &str, &[&[u8]]) -> Result<String>;

// Explicit UI action only. Avoid changing other instances, listening on the
// LAN, or requesting a download from inside the game companion.
fn start_service() -> Result<()> {
    use std::{os::windows::process::CommandExt, path::PathBuf, process::Command};
    let cli = PathBuf::from(std::env::var_os("USERPROFILE").context("找不到用户目录")?)
        .join(".lmstudio/bin/lms.exe");
    let run = |args: &[&str]| -> Result<Vec<u8>> {
        let output = Command::new(&cli)
            .args(args)
            .creation_flags(0x08000000)
            .output()
            .context("找不到 LM Studio 命令行工具")?;
        ensure!(
            output.status.success(),
            "启动失败，请在 LM Studio 中检查模型和服务状态"
        );
        Ok(output.stdout)
    };
    let status: serde_json::Value = serde_json::from_slice(&run(&["server", "status", "--json"])?)?;
    if status["running"] == false {
        run(&["server", "start", "--bind", "127.0.0.1", "--port", "1234"])?;
    } else {
        ensure!(
            status["running"] == true && status["port"] == 1234,
            "请在 LM Studio 核对本机端口 1234"
        );
    }
    if local_vision::detect().is_ok() {
        return Ok(());
    }
    let loaded: Vec<serde_json::Value> = serde_json::from_slice(&run(&["ps", "--json"])?)?;
    ensure!(
        loaded.is_empty(),
        "已有模型在运行，请在 LM Studio 手动加载 Qwen3-VL-4B-Instruct"
    );
    let models: Vec<serde_json::Value> = serde_json::from_slice(&run(&["ls", "--json"])?)?;
    ensure!(
        models
            .iter()
            .any(|m| m["modelKey"] == "qwen3-vl-4b-instruct"
                && m["vision"] == true
                && m["quantization"]["name"] == "Q4_K_M"),
        "请先在 LM Studio 安装 Qwen3-VL-4B-Instruct Q4_K_M 和视觉组件"
    );
    run(&[
        "load",
        "qwen3-vl-4b-instruct",
        "--gpu",
        "max",
        "--context-length",
        "4096",
        "--parallel",
        "1",
        "--identifier",
        local_vision::MODEL_ID,
        "-y",
    ])?;
    Ok(())
}

struct Detection {
    id: String,
    // Catalog-only refreshes leave the last actual inference result intact.
    vision: Option<Result<(), String>>,
}

fn connect(start: bool, previous: Option<&str>) -> Result<Detection> {
    if start {
        start_service()?;
    }
    let id = local_vision::detect()?;
    let vision = if previous != Some(&id) {
        // First vision inference can compile GPU kernels. Move that cost off
        // the user's question, once per connection, without using any game data.
        let (jpeg, expected) = vision_probe::challenge()?;
        let result =
            local_vision::read(&id, "只输出六个颜色字母。", vision_probe::PROMPT, &[&jpeg])
                .map_err(|e| e.to_string())
                .and_then(|answer| {
                    if vision_probe::matches(&answer, &expected) {
                        Ok(())
                    } else {
                        Err("测试图颜色顺序未通过".into())
                    }
                });
        Some(result)
    } else {
        None
    };
    Ok(Detection { id, vision })
}

#[derive(Clone)]
pub(super) struct Reader {
    id: String,
    read: Read,
}

type Prepared = mpsc::Receiver<Option<String>>;
type HudRead = fn(Focus, &image::RgbaImage) -> Option<String>;

pub(super) fn read_hud(area: Focus, image: &image::RgbaImage) -> Option<String> {
    match area {
        Focus::Selection { top, bottom } => super::selection_ocr::preview(image, top, bottom),
        Focus::Player => super::player_ocr::preview(image),
    }
}

/// Overlap a local-only HUD read with the quiet tail. Until final dictation
/// there is no answer, external request, game command, speech or history.
pub(super) struct Early {
    pub(super) ended: Instant,
    question: String,
    id: String,
    frame: QuestionFrame,
    focus: Focus,
    preview: bool,
    output: Prepared,
    ocr: Prepared,
}

impl Early {
    pub(super) fn begin(app: &App, ended: Instant, question: String) -> Option<Self> {
        let hud = azeroth_companion::assistant::focus::eligible(&question)
            || preview::player_analysis(&question);
        if app.options.game != azeroth_companion::model::GAME
            || azeroth_companion::knowledge::spoiler_query(&question).is_some()
            || azeroth_companion::timeline::model_review_request(&question).is_some()
            || azeroth_companion::timeline::ReviewQuery::parse(&question).is_some()
            || !hud
            || !app.auto_attach
            || !app.hybrid.ready()
            || app.watch.live.is_some()
            || azeroth_companion::orders::parse(&question).is_some()
            || ended.elapsed() > Duration::from_secs(1)
        {
            return None;
        }
        let session = app.session.as_ref()?;
        let frame = session.question_frame()?;
        if frame.video.time < ended || frame.original.dimensions() != (1922, 1112) {
            return None;
        }
        let layout = app.options.clone();
        let focus = question_images::locate(&frame.original, &layout)?;
        let local = app.hybrid.for_question(Some(focus), &question);
        let preview = local.is_none();
        let reader = if preview {
            if !app.has_model() || app.image_unsupported() {
                return None;
            }
            app.hybrid.for_preview(&question)?
        } else {
            local?
        };
        let id = reader.id.clone();
        let sample = frame.clone();
        let valid = session.question_guard();
        let text = question.clone();
        let (tx, output) = mpsc::sync_channel(1);
        let (ocr_tx, ocr) = mpsc::sync_channel(1);
        let pixels = frame.original.clone();
        let hud_reader = app.hybrid.hud_reader();
        thread::spawn(move || {
            let _ = ocr_tx.send(hud_reader(focus, &pixels));
        });
        thread::spawn(move || {
            let run = || {
                let pair = question_images::encode_focused(
                    &sample.video.preview,
                    &sample.original,
                    &layout,
                    focus,
                )
                .ok()?;
                if !valid(sample.stamp()) || ended.elapsed() > Duration::from_millis(1300) {
                    return None;
                }
                let energy = preview
                    && text.contains("职业")
                    && question_images::energy_bar(&sample.original, &layout);
                let (system, prompt) = if preview {
                    (
                        preview::INSTRUCTIONS,
                        preview::question_with_evidence(&text, energy),
                    )
                } else {
                    (local_read::INSTRUCTIONS, text)
                };
                let images = pair.iter().map(Vec::as_slice).collect::<Vec<_>>();
                (reader.read)(&reader.id, system, &prompt, &images).ok()
            };
            let _ = tx.send(run());
        });
        Some(Self {
            ended,
            question,
            id,
            frame,
            focus,
            preview,
            output,
            ocr,
        })
    }

    pub(super) fn confirm(
        self,
        app: &App,
        question: &str,
        frame: &mut Option<QuestionFrame>,
        focus: Option<Focus>,
        reader: Option<&Reader>,
        preview: bool,
    ) -> Option<(Prepared, Prepared)> {
        if self.question != question
            || self.preview != preview
            || self.id != reader?.id
            || Some(self.focus) != focus
            || self.ended.elapsed() > Duration::from_millis(1550)
            || self.frame.video.time >= frame.as_ref()?.video.time
            || !app.session.as_ref()?.question_guard()(self.frame.stamp())
            || !same_hud(&self.frame.original, &frame.as_ref()?.original, self.focus)
            || question_images::energy_bar(&self.frame.original, &app.options)
                != question_images::energy_bar(&frame.as_ref()?.original, &app.options)
        {
            return None;
        }
        // This frame was captured after the final syllable. Keep the two
        // models, OCR and the UI on that exact frame, even if the camera moved.
        *frame = Some(self.frame);
        Some((self.output, self.ocr))
    }
}

fn same_hud(previous: &image::RgbaImage, current: &image::RgbaImage, focus: Focus) -> bool {
    if previous.dimensions() != (1922, 1112) || current.dimensions() != previous.dimensions() {
        return false;
    }
    // Label backgrounds and animated cooldowns change every frame. Compare
    // the bright strokes in the same native crops used by the independent OCR.
    let unchanged = |x0, y0, x1, y1| {
        let stroke = |img: &image::RgbaImage, x, y| {
            let [r, g, b, _] = img.get_pixel(x, y).0;
            r > 172 && g > 146 && !(130..=168).contains(&b)
        };
        let mut changes = 0;
        for y in y0..y1 {
            for x in x0..x1 {
                if stroke(previous, x, y) != stroke(current, x, y) {
                    changes += 1;
                }
                if changes > 4 {
                    return false;
                }
            }
        }
        true
    };
    match focus {
        Focus::Player => {
            unchanged(519, 790, 638, 806)
                && unchanged(448, 826, 474, 845)
                && unchanged(1723, 35, 1824, 51)
        }
        Focus::Selection { top, bottom } => {
            bottom <= 1112 && top < bottom && unchanged(1575, top, 1855, bottom)
        }
    }
}

impl Reader {
    fn raw(
        &self,
        early: Option<Prepared>,
        system: &str,
        prompt: &str,
        images: &[&[u8]],
    ) -> Option<String> {
        if let Some(rx) = early {
            // This is the very same image and prompt. Don't spend another
            // full timeout submitting it to the single local worker again.
            return rx.recv_timeout(Duration::from_secs(4)).ok().flatten();
        }
        (self.read)(&self.id, system, prompt, images).ok()
    }

    pub(super) fn preliminary(
        &self,
        question: &str,
        images: &[Vec<u8>],
        energy: bool,
        evidence: mpsc::Receiver<Option<String>>,
        early: Option<Prepared>,
    ) -> Option<String> {
        let refs: Vec<_> = images.iter().map(Vec::as_slice).collect();
        let prompt = preview::question_with_evidence(question, energy);
        // A confirmed pause gives us two different frames with the same
        // player HUD and a measured yellow lower rail on both. Only this
        // observation can stand alone if the local model stalls or abstains.
        let measured = early.is_some() && energy && preview::player_analysis(question);
        let raw = match early {
            Some(rx) if measured => rx.recv_timeout(Duration::from_millis(320)).ok().flatten(),
            other => self.raw(other, preview::INSTRUCTIONS, &prompt, &refs),
        };
        let ocr = evidence
            .recv_timeout(Duration::from_millis(180))
            .ok()
            .flatten();
        raw.as_deref()
            .and_then(|text| preview::checked_for(question, text, ocr.as_deref(), energy))
            .or_else(|| preview::measured_preview(question, ocr.as_deref(), energy))
            .or_else(|| {
                measured.then(|| {
                    "头像下方是黄色能量条。单凭颜色还不能确定职业，需要核对技能图标。".to_owned()
                })
            })
    }

    pub(super) fn answer(
        &self,
        question: &str,
        images: &[&[u8]],
        evidence: mpsc::Receiver<Option<String>>,
        early: Option<Prepared>,
    ) -> (Option<String>, Option<local_read::LevelCheck>) {
        let raw = self.raw(early, local_read::INSTRUCTIONS, question, images);
        // A missing or late independent read never counts as confirmation.
        let ocr = evidence
            .recv_timeout(Duration::from_millis(200))
            .ok()
            .flatten();
        let direct = raw
            .as_deref()
            .and_then(|text| local_read::checked_answer(question, text, ocr.as_deref()));
        let check = if direct.is_none() {
            local_read::LevelCheck::for_question(question, raw.as_deref(), ocr.as_deref())
        } else {
            None
        };
        (direct, check)
    }
}

pub(super) struct Hybrid {
    enabled: bool,
    preliminary: bool,
    reader: Option<Reader>,
    hud_reader: HudRead,
    check: Option<mpsc::Receiver<Result<Detection>>>,
    vision: Option<Result<(), String>>,
    next: Instant,
    error: Option<String>,
}

impl Default for Hybrid {
    fn default() -> Self {
        Self {
            enabled: true,
            preliminary: true,
            reader: None,
            hud_reader: read_hud,
            check: None,
            vision: None,
            next: Instant::now(),
            error: None,
        }
    }
}

impl Hybrid {
    pub(super) fn hud_reader(&self) -> HudRead {
        self.hud_reader
    }

    pub(super) fn ready(&self) -> bool {
        self.enabled && self.reader.is_some()
    }

    pub(super) fn for_preview(&self, question: &str) -> Option<Reader> {
        (self.enabled
            && self.preliminary
            && (preview::eligible(question)
                || (question.contains("职业") && super::assistant::focus::eligible(question))))
        .then(|| self.reader.clone())
        .flatten()
    }

    pub(super) fn for_question(&self, focus: Option<Focus>, question: &str) -> Option<Reader> {
        if !self.enabled || !super::assistant::focus::eligible(question) {
            return None;
        }
        // A player's class isn't printed in the in-world portrait. Skip the
        // local round trip when answering requires interpreting ability icons.
        if focus? == Focus::Player && (question.contains("职业") || question.contains("依据")) {
            return None;
        }
        self.reader.clone()
    }

    pub(super) fn poll(&mut self, ctx: &egui::Context) {
        if !self.enabled {
            return;
        }
        if let Some(rx) = &self.check {
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(_) => Err(anyhow::anyhow!("本机检测中断")),
            };
            self.check = None;
            match result {
                Ok(Detection { id, vision }) => {
                    if vision.is_some() {
                        self.vision = vision;
                    }
                    self.reader = Some(Reader {
                        id,
                        read: local_vision::read,
                    });
                    self.error = None;
                }
                Err(e) => {
                    self.reader = None;
                    self.vision = None;
                    self.error = Some(e.to_string());
                }
            }
            self.next = Instant::now() + Duration::from_secs(15);
        }
        if Instant::now() < self.next {
            ctx.request_repaint_after(self.next.saturating_duration_since(Instant::now()));
            return;
        }
        self.check_now(ctx, false, false);
    }

    fn check_now(&mut self, ctx: &egui::Context, start: bool, retest: bool) {
        if !self.enabled || self.check.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.check = Some(rx);
        self.error = None;
        let previous = self
            .reader
            .as_ref()
            .filter(|_| !retest)
            .map(|r| r.id.clone());
        let context = ctx.clone();
        thread::spawn(move || {
            let _ = tx.send(connect(start, previous.as_deref()));
            context.request_repaint();
        });
    }
}

impl App {
    pub(super) fn local_model_preferences(&self) -> (bool, bool) {
        (self.hybrid.enabled, self.hybrid.preliminary)
    }

    pub(super) fn restore_local_model_preferences(&mut self, enabled: bool, parallel: bool) {
        if self.hybrid.enabled != enabled {
            self.hybrid = Hybrid {
                enabled,
                ..Hybrid::default()
            };
        }
        self.hybrid.preliminary = parallel;
    }

    pub(super) fn local_model_summary(&self) -> (&'static str, String, String, bool) {
        let h = &self.hybrid;
        let config = if !h.enabled {
            "LM Studio · 已关闭"
        } else if h.ready() {
            "LM Studio · 在线"
        } else {
            "LM Studio · 已启用"
        };
        let result = if !h.enabled {
            "已停用"
        } else if h.check.is_some() {
            if h.reader.is_some() {
                "检测中"
            } else {
                "检测并预热中"
            }
        } else if let Some(error) = &h.error {
            error.as_str()
        } else {
            match &h.vision {
                Some(Ok(())) => "看图已验证",
                Some(Err(error)) => error.as_str(),
                None => "未检测",
            }
        };
        (
            "Qwen3-VL-4B-Instruct",
            config.into(),
            result.into(),
            h.enabled && h.check.is_none(),
        )
    }

    pub(super) fn test_local_model(&mut self, ctx: &egui::Context) {
        self.hybrid.check_now(ctx, false, true);
    }

    pub(super) fn hybrid_controls(&mut self, ui: &mut egui::Ui) {
        let remote = self.has_model();
        let hybrid = &mut self.hybrid;
        let previous = hybrid.enabled;
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut hybrid.enabled, "简单看图优先用 LM Studio")
                .on_hover_text("仅连接本机 127.0.0.1:1234。角色、等级和地名优先在本机识别。结果存疑或问题复杂时交给已接入的问答模型。");
            if hybrid.enabled && ui.add_enabled(hybrid.check.is_none(), egui::Button::new("检测本机").small()).clicked() {
                hybrid.check_now(ui.ctx(), false, true);
            }
        });
        if previous != hybrid.enabled {
            *hybrid = Hybrid {
                enabled: hybrid.enabled,
                preliminary: hybrid.preliminary,
                ..Hybrid::default()
            };
            self.stop_voice_input();
            return;
        }
        if !hybrid.enabled {
            return;
        }
        if remote {
            ui.checkbox(&mut hybrid.preliminary, "复杂看图先显示本机初答")
                .on_hover_text(
                    "本机和问答模型并行看同一帧。开启语音播报时先读本机初答，复核后只读补充和更正。仅最终回答进入问答历史。",
                );
        }
        if let Some(reader) = &hybrid.reader {
            let suffix = if remote {
                "复杂问题用已接入模型"
            } else {
                "仅本机快读"
            };
            ui.colored_label(super::ACCENT, format!("Qwen3-VL 4B · {suffix}"))
                .on_hover_text(&reader.id);
        } else if let Some(reason) = &hybrid.error {
            ui.colored_label(
                MUTED,
                if remote {
                    "本机未就绪 · 使用已接入模型"
                } else {
                    "本机视觉模型未就绪"
                },
            )
            .on_hover_text(format!(
                "{reason}。在 LM Studio 加载 Qwen3-VL-4B-Instruct，启动本地服务后可重新检测。"
            ));
            if ui.small_button("启动本机模型").on_hover_text("仅使用本机已安装的 Qwen3-VL 4B 和 4096 上下文。启动本机服务会占用显存，关闭溪灯不会卸载模型。").clicked() {
                hybrid.check_now(ui.ctx(), true, true);
            }
        } else {
            ui.colored_label(MUTED, "正在检测并预热本机视觉模型…");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::{Event, PendingAnswer, Session, Settings, providers};
    use image::{Rgba, RgbaImage};
    use serde_json::{Value, json};

    fn demo() -> Reader {
        Reader {
            id: "test".into(),
            read: |id, _, q, images| {
                assert_eq!(id, "test");
                assert_eq!(images.len(), 2);
                assert_eq!(q, "我现在几级？");
                Ok(r#"{"name":"雨林 微风","level":26,"class":null,"zone":"湿地"}"#.into())
            },
        }
    }

    #[test]
    fn local_status_separates_catalog_availability_from_vision_success() {
        let mut app = App::new();
        let ctx = egui::Context::default();
        app.hybrid = Hybrid::default();
        assert_eq!(app.local_model_summary().2, "未检测");
        for (vision, status) in [
            (Some(Err("首轮超时".into())), "首轮超时"),
            (None, "首轮超时"),
            (Some(Ok(())), "看图已验证"),
            (None, "看图已验证"),
        ] {
            let (tx, rx) = mpsc::channel();
            app.hybrid.check = Some(rx);
            assert!(!app.local_model_summary().3);
            tx.send(Ok(Detection {
                id: local_vision::MODEL_ID.into(),
                vision,
            }))
            .unwrap();
            app.hybrid.poll(&ctx);
            let (_, config, tested, can_test) = app.local_model_summary();
            assert!(config.contains("在线") && can_test);
            assert_eq!(tested, status);
        }
        app.restore_local_model_preferences(true, false);
        assert_eq!(app.local_model_preferences(), (true, false));
        assert_eq!(app.local_model_summary().2, "看图已验证");
        app.restore_local_model_preferences(false, false);
        assert_eq!(app.local_model_preferences(), (false, false));
        assert!(!app.hybrid.ready() && !app.local_model_summary().3);
        app.test_local_model(&ctx);
        assert!(app.hybrid.check.is_none());
        app.restore_local_model_preferences(true, true);
        assert_eq!(app.local_model_preferences(), (true, true));
        assert_eq!(app.local_model_summary().2, "未检测");
    }

    #[test]
    fn a_changed_label_or_level_invalidates_a_paused_read() {
        let before = RgbaImage::new(1922, 1112);
        let mut after = before.clone();
        let bright = Rgba([233, 211, 37, 255]);
        after.put_pixel(761, 395, bright);
        assert!(same_hud(&before, &after, Focus::Player));
        for (x, y) in [(523, 790), (452, 833), (1731, 40)] {
            let mut next = after.clone();
            for i in 0..10 {
                next.put_pixel(x + i, y, bright);
            }
            assert!(!same_hud(&before, &next, Focus::Player));
        }
        assert!(!same_hud(&before, &RgbaImage::new(1, 1), Focus::Player));
        let selection = Focus::Selection {
            top: 200,
            bottom: 292,
        };
        for i in 0..10 {
            after.put_pixel(1650 + i, 221, bright);
        }
        assert!(!same_hud(&before, &after, selection));
    }

    #[test]
    fn a_verified_resource_read_never_invents_a_class_or_level() {
        let question = "我现在是什么职业？根据资源条和技能栏说明依据，再给一条单人练级建议。";
        let empty = || {
            let (tx, rx) = mpsc::channel();
            tx.send(None).unwrap();
            rx
        };
        let read = |q, energy| demo().preliminary(q, &[], energy, empty(), Some(empty()));
        let answer = read(question, true).unwrap();
        assert!(answer.contains("黄色能量条"));
        assert!(!answer.contains('级') && !answer.contains("潜行者"));
        assert!(read(question, false).is_none());
        assert!(read("给我推荐装备", true).is_none());
    }

    #[test]
    fn failed_preload_does_not_issue_a_duplicate_inference() {
        let (tx, rx) = mpsc::channel();
        tx.send(None).unwrap();
        assert_eq!(demo().raw(Some(rx), "", "", &[]), None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_can_start_before_preview_and_only_its_final_text_enters_history() {
        use axum::{Json, Router, routing::post};
        let (body_tx, body_rx) = mpsc::channel();
        let release = std::sync::Arc::new(tokio::sync::Notify::new());
        let ready = release.clone();
        let api = Router::new().route(
            "/v1/responses",
            post(move |Json(body): Json<Value>| async move {
                body_tx.send(body).unwrap();
                ready.notified().await;
                Json(json!({"output_text":"已检查技能栏，先确认任务目标。"}))
            }),
        );
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1/responses", socket.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(socket, api).await.unwrap() });
        let mut app = App::new();
        app.speech = false;
        app.models = providers::Models::new(true);
        app.settings = Settings {
            endpoint,
            model: "loopback".into(),
            key: String::new(),
        };
        app.hybrid.reader = Some(Reader {
            id: "test".into(),
            read: |_, _, _, images| {
                assert_eq!(images.len(), 2);
                Ok("任务追踪有未完成的目标。建议先查看任务日志。".into())
            },
        });
        let q = "根据当前画面，我的任务下一步做什么？";
        app.hybrid.preliminary = false;
        assert!(app.hybrid.for_preview(q).is_none());
        app.hybrid.preliminary = true;
        assert!(app.hybrid.for_preview(q).is_some());
        app.session = Some(Session::synthetic_image(
            RgbaImage::new(480, 272),
            Duration::ZERO,
        ));
        let ctx = egui::Context::default();
        app.ask(&ctx, q.into(), None);
        let _source = app.session.take();
        let body = body_rx.recv_timeout(Duration::from_secs(6)).unwrap();
        assert!(!body.to_string().contains("先查看任务日志"));
        assert_eq!(body["input"][0]["content"].as_array().unwrap().len(), 3);
        let draft = app.rx.recv_timeout(Duration::from_secs(6)).unwrap();
        assert!(matches!(draft, Event::Preliminary(1, _)));
        app.tx.send(draft).unwrap();
        app.poll(&ctx);
        assert!(app.pending_answer.as_ref().unwrap().preliminary.is_some());
        assert!(app.history.is_empty() && app.captions.len() == 1);
        release.notify_one();
        let answer = app.rx.recv_timeout(Duration::from_secs(6)).unwrap();
        assert!(matches!(answer, Event::Answer(1, _, Ok(_), _)));
        app.tx.send(answer).unwrap();
        app.tx.send(Event::Preliminary(1, "迟到".into())).unwrap();
        app.poll(&ctx);
        assert_eq!(app.captions.len(), 3);
        assert!(app.captions[1].0.contains("本机初答"));
        assert!(app.captions[2].0.contains("复核"));
        assert_eq!(app.history.len(), 1);
        assert_eq!(app.history[0].answer, "已检查技能栏，先确认任务目标。");
        server.abort();
    }

    #[test]
    fn failed_review_leaves_a_marked_draft_and_cancelled_answers_cannot_reappear() {
        let mut app = App::new();
        app.speech = false;
        let ctx = egui::Context::default();
        app.request_id = 5;
        app.pending_answer = Some(PendingAnswer::new());
        app.tx.send(Event::Preliminary(5, "初答".into())).unwrap();
        app.tx
            .send(Event::Answer(
                5,
                super::super::Turn {
                    question: "看画面".into(),
                    answer: String::new(),
                },
                Err(anyhow::anyhow!("上游中断")),
                Vec::new(),
            ))
            .unwrap();
        app.poll(&ctx);
        assert!(app.captions[0].0.contains("复核未完成"));
        assert!(app.history.is_empty());
        app.pending_answer = Some(PendingAnswer::new());
        app.stop_capture();
        app.tx.send(Event::Preliminary(5, "已取消".into())).unwrap();
        app.poll(&ctx);
        assert_eq!(app.captions.len(), 1);
    }

    #[test]
    fn simple_questions_require_a_visible_layout_and_two_agreeing_sources() {
        let mut hybrid = Hybrid {
            reader: Some(demo()),
            ..Hybrid::default()
        };
        let question = "我现在几级？";
        let player = Some(Focus::Player);
        assert!(hybrid.for_question(None, question).is_none());
        assert!(
            hybrid
                .for_question(player, "我现在几级，该去哪练级？")
                .is_none()
        );
        assert!(hybrid.for_question(player, "我是什么职业？").is_none());
        assert!(
            hybrid
                .for_question(
                    Some(Focus::Selection {
                        top: 370,
                        bottom: 463
                    }),
                    "我是什么职业？"
                )
                .is_some()
        );
        let reader = hybrid.for_question(player, question).unwrap();
        for (ocr, expected) in [
            (Some("雨林 微风 · 26 级 · 湿地"), Some("26 级。")),
            (Some("雨林 微风 · 28 级 · 湿地"), None),
            (None, None),
        ] {
            let (tx, rx) = mpsc::channel();
            tx.send(ocr.map(str::to_owned)).unwrap();
            assert_eq!(
                reader
                    .answer(question, &[&[1], &[2]], rx, None)
                    .0
                    .as_deref(),
                expected
            );
        }
        hybrid.enabled = false;
        assert!(hybrid.for_question(player, question).is_none());
    }

    #[test]
    fn local_answer_does_not_become_remote_history_and_old_results_are_discarded() {
        let mut app = App::new();
        app.speech = false;
        app.request_id = 4;
        app.begin_request();
        app.pending_answer = Some(PendingAnswer::new());
        for id in [3, 4, 4] {
            app.tx
                .send(Event::LocalAnswer(id, format!("第{id}次")))
                .unwrap();
        }
        app.poll(&egui::Context::default());
        assert_eq!(app.captions.len(), 1);
        assert_eq!(app.captions[0].1, "第4次");
        assert!(app.history.is_empty() && !app.busy());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn missing_local_evidence_transfers_one_frozen_pair_only_to_an_enabled_destination() {
        use axum::{Json, Router, routing::post};
        let (tx, rx) = mpsc::channel();
        let api = Router::new().route(
            "/v1/responses",
            post(move |Json(body): Json<Value>| async move {
                tx.send(body).unwrap();
                Json(json!({"output_text":"已复核"}))
            }),
        );
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1/responses", socket.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(socket, api).await.unwrap() });
        let ctx = egui::Context::default();
        for remote in [false, true] {
            let mut app = App::new();
            app.speech = false;
            app.settings = Settings {
                endpoint: endpoint.clone(),
                model: "loopback".into(),
                key: String::new(),
            };
            app.models = providers::Models::new(remote);
            app.hybrid.reader = Some(demo());
            // This fixture verifies fallback with missing OCR evidence, not
            // native OCR installation or recognition accuracy.
            app.hybrid.hud_reader = |_, _| None;
            let mut image = RgbaImage::new(1922, 1112);
            for x in 518..638 {
                for y in 809..819 {
                    image.put_pixel(x, y, Rgba([10, 180, 50, 255]));
                }
            }
            app.session = Some(Session::synthetic_image(image, Duration::ZERO));
            app.ask(&ctx, "我现在几级？".into(), None);
            let next = || app.rx.recv_timeout(Duration::from_secs(8)).unwrap();
            if remote {
                assert!(matches!(next(), Event::Fallback(1)));
                assert!(matches!(next(), Event::Answer(1, _, Ok(_), _)));
                let body = rx.try_recv().unwrap();
                assert_eq!(body["input"][0]["content"].as_array().unwrap().len(), 3);
                assert!(!body.to_string().contains("雨林"));
            } else {
                assert!(matches!(next(), Event::Answer(1, _, Err(_), _)));
            }
            assert!(rx.try_recv().is_err());
        }
        server.abort();
    }
}
