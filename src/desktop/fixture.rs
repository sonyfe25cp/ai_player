use super::{ACCENT, capture, theme};
use anyhow::{Result, ensure};
use azeroth_companion::coach::Coach;
use eframe::egui::{self, Color32, vec2};
use serde_json::json;
use std::{
    thread,
    time::{Duration, Instant},
};

const FIXTURE_TITLE: &str = "Forever Capture Fixture";
const TIMELINE_TITLE: &str = "Forever Capture Fixture · Timeline";

// Explicit local diagnostic. Never stream, save pixels, print raw OCR or
// select a similar-looking window when the exact title is ambiguous.
pub(super) fn game_probe() -> Result<()> {
    let windows = capture::windows()?;
    let mut games = windows
        .iter()
        .filter(|w| w.title == "魔兽世界" || w.title == "World of Warcraft");
    let choice = games
        .next()
        .ok_or_else(|| anyhow::anyhow!("未找到魔兽世界窗口"))?;
    ensure!(games.next().is_none(), "多个同名窗口，请在主界面手动选择");
    let session = capture::Session::start(
        choice,
        capture::Options {
            server: false,
            ..capture::Options::game_layout()
        },
    )?;
    let start = Instant::now();
    let mut coach = Coach::default();
    let mut vitals = super::vitals::Vitals::default();
    let mut seq = 0;
    let mut samples = 0;
    while start.elapsed() < Duration::from_secs(6) {
        ensure!(
            !session.ended() && !session.minimized(),
            "窗口已关闭或不可见"
        );
        if let Some(frame) = session.video() {
            seq = frame.seq;
            if let Some(cue) = vitals.observe(&frame) {
                println!("{}", json!({"seq":seq, "vitals_cue":cue}));
            }
        }
        if let Some(sample) = session.latest.lock().unwrap().take() {
            let snapshot = sample.map_err(anyhow::Error::msg)?;
            samples += 1;
            let cue = coach.observe(snapshot.time, &snapshot.observation, &snapshot.result);
            println!(
                "{}",
                json!({
                    "ms":start.elapsed().as_millis(), "seq":seq,
                    "age_ms":snapshot.time.elapsed().as_millis(),
                    "vitals":vitals.status(),
                    "size":[snapshot.preview.width(), snapshot.preview.height()],
                    "matches":snapshot.result.matches.iter().map(|e|&e.name).collect::<Vec<_>>(),
                    "cue":cue.map(|c| [c.happened, c.advice]),
                })
            );
        }
        thread::sleep(Duration::from_millis(50));
    }
    ensure!(seq > 1 && samples > 1, "未收到连续画面或识别结果");
    Ok(())
}

fn has_flag(flag: &str) -> bool {
    std::env::args().any(|arg| arg == flag)
}

fn title(timeline: bool) -> &'static str {
    if timeline {
        TIMELINE_TITLE
    } else {
        FIXTURE_TITLE
    }
}

struct Fixture {
    english: bool,
    timeline: bool,
}

impl eframe::App for Fixture {
    fn update(&mut self, context: &egui::Context, _: &mut eframe::Frame) {
        egui::CentralPanel::default().show(context, |ui| {
            let rect = ui.max_rect();
            let time = ui.input(|input| input.time);
            let hunting = self.timeline && time % 8.0 < 4.0;
            let paint = ui.painter();
            paint.rect_filled(rect.shrink(4.0), 0, Color32::from_rgb(25, 42, 51));
            let labels = match (self.english, hunting) {
                (false, false) => ["治安官玛克布莱德", "闪金镇", "剿灭狗头人"],
                (false, true) => ["狗头人歹徒", "北郡山谷", "剿灭狗头人"],
                (true, false) => ["Marshal McBride", "Goldshire", "Kobold Camp Cleanup"],
                (true, true) => ["Kobold Vermin", "Northshire Valley", "Kobold Camp Cleanup"],
            };
            let label = |left: f32, top: f32, text: &str| {
                paint.text(
                    rect.min + vec2(rect.width() * left, rect.height() * top),
                    egui::Align2::LEFT_TOP,
                    text,
                    egui::FontId::proportional(24.0),
                    Color32::WHITE,
                );
            };
            label(0.15, 0.04, labels[0]);
            label(0.79, 0.04, labels[1]);
            label(0.76, 0.22, labels[2]);
            if self.timeline {
                label(0.76, 0.29, if hunting { "3/10" } else { "10/10" });
            }
            paint.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                format!("SYNTHETIC TEST WINDOW  ·  {time:.1}"),
                egui::FontId::proportional(21.0),
                ACCENT,
            );
        });
        context.request_repaint_after(Duration::from_millis(100));
    }
}

pub(super) fn fixture() -> eframe::Result {
    let timeline = has_flag("--timeline");
    eframe::run_native(
        title(timeline),
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default().with_inner_size([1100.0, 680.0]),
            ..Default::default()
        },
        Box::new(move |creation| {
            theme(&creation.egui_ctx);
            Ok(Box::new(Fixture {
                english: has_flag("--en"),
                timeline,
            }))
        }),
    )
}

pub(super) fn probe() -> Result<()> {
    let timeline = has_flag("--timeline");
    let mut fixtures = capture::windows()?
        .into_iter()
        .filter(|window| window.title == title(timeline));
    let Some(choice) = fixtures.next() else {
        anyhow::bail!(
            "Open --fixture{} first",
            if timeline { " --timeline" } else { "" }
        );
    };
    ensure!(
        fixtures.next().is_none(),
        "Keep only one matching fixture open"
    );
    let session = capture::Session::start(
        &choice,
        capture::Options {
            language: if has_flag("--en") { "en-US" } else { "zh-Hans" },
            server: !has_flag("--offline"),
            ..capture::Options::default()
        },
    )?;
    let started = Instant::now();
    let timeout = Duration::from_secs(if timeline { 24 } else { 12 });
    let mut coach = Coach::default();
    let mut seen = [false; 2];
    let mut frames = 0;
    let mut seq = 0;
    let mut observations = 0;
    while started.elapsed() < timeout {
        ensure!(!session.ended(), "Fixture window closed");
        if let Some(video) = session.video() {
            ensure!(video.seq >= seq, "Video sequence went backwards");
            if video.seq > seq {
                seq = video.seq;
                frames += 1;
            }
        }
        let next = session.latest.lock().unwrap().take();
        if let Some(result) = next {
            let snapshot = result.map_err(anyhow::Error::msg)?;
            observations += 1;
            let matches = &snapshot.result.matches;
            let has = |id: &str| matches.iter().any(|item| item.id == id);
            if !timeline {
                println!(
                    "{}",
                    json!({"observation": snapshot.observation, "result": snapshot.result, "server": snapshot.server})
                );
                if has("zone:goldshire") && has("quest:7") && has("npc:mcbride") {
                    return Ok(());
                }
            } else {
                let cue = coach.observe(snapshot.time, &snapshot.observation, &snapshot.result);
                // A run can start mid-cycle. Require actual commentary on two
                // different scenes, regardless of order or numeric OCR quality.
                if let Some(cue) = &cue
                    && !cue.advice.trim().is_empty()
                    && has("quest:7")
                {
                    for (i, ids) in [
                        ["zone:northshire", "monster:kobold-vermin"],
                        ["zone:goldshire", "npc:mcbride"],
                    ]
                    .iter()
                    .enumerate()
                    {
                        seen[i] |= matches.iter().any(|item| {
                            ids.contains(&item.id.as_str()) && cue.happened.contains(&item.name)
                        });
                    }
                }
                println!(
                    "{}",
                    json!({
                        "elapsed_ms": started.elapsed().as_millis(),
                        "video_seq": seq, "video_frames_seen": frames,
                        "ocr_samples": observations, "ocr_age_ms": snapshot.time.elapsed().as_millis(),
                        "observation": snapshot.observation, "server": snapshot.server,
                        "matches": matches.iter().map(|item| &item.id).collect::<Vec<_>>(),
                        "cue": cue.map(|c| json!({"happened": c.happened, "advice": c.advice})),
                        "scenes_confirmed": seen,
                    })
                );
                if seen == [true, true] && frames >= 2 {
                    return Ok(());
                }
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    anyhow::bail!(
        "Fixture probe timed out after {frames} video frames and {observations} OCR samples"
    )
}
