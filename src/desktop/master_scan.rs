//! NPC observations only exist during the corresponding command.
//! At most one title OCR job is in flight. A late result must agree with
//! independent, newer native pixels before it can guide a proposal or end a search.
use super::{
    capture::{Apartment, QuestionFrame},
    egui,
    flight_master::{self, FlightMaster},
    pilot::difference,
};
use anyhow::{Context, Result};
use azeroth_companion::realtime::VideoFrame;
use image::RgbaImage;
use std::{
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};
use windows::{Globalization::Language, Media::Ocr::OcrEngine, core::HSTRING};

#[derive(Clone, Default)]
pub(super) enum Subject {
    #[default]
    FlightMaster,
    NamedMaster(String),
    Friendly(String),
}

fn scan(frame: &RgbaImage, language: &str, subject: &Subject) -> Result<Option<FlightMaster>> {
    let _apartment = Apartment::new()?;
    let language = Language::CreateLanguage(&HSTRING::from(language))?;
    let engine = OcrEngine::TryCreateFromLanguage(&language)
        .context("无法加载姓名板 OCR，请检查 Windows 语言包")?;
    match subject {
        Subject::FlightMaster => flight_master::locate(&engine, frame),
        Subject::NamedMaster(name) => flight_master::locate_named(&engine, frame, Some(name)),
        Subject::Friendly(name) => flight_master::locate_npc(&engine, frame, name),
    }
}

struct Read {
    video: Arc<VideoFrame>,
    size: (u32, u32),
    result: mpsc::Receiver<Result<Option<FlightMaster>>>,
}

#[derive(Default)]
pub(super) struct Survey {
    subject: Subject,
    pending: Option<Read>,
    last_scan: Option<Instant>,
    observed: Option<(Arc<VideoFrame>, (u32, u32), FlightMaster)>,
    confirmed: Option<FlightMaster>,
    first_read: bool,
    failed: bool,
}

impl Survey {
    pub fn new(subject: Subject) -> Self {
        Self {
            subject,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub fn submit_reading(&mut self, frame: &QuestionFrame, hit: FlightMaster) {
        let (tx, result) = mpsc::sync_channel(1);
        tx.send(Ok(Some(hit))).unwrap();
        self.last_scan = Some(frame.video.time);
        self.pending = Some(Read {
            video: frame.video.clone(),
            size: frame.original.dimensions(),
            result,
        });
    }

    pub fn candidate(&self) -> bool {
        self.observed.is_some()
    }

    pub fn current(&self) -> Option<FlightMaster> {
        self.confirmed
    }

    pub fn initializing(&self) -> bool {
        !self.first_read
            && !self.failed
            && self
                .pending
                .as_ref()
                .is_some_and(|read| read.video.time.elapsed() < Duration::from_millis(800))
    }

    pub fn unavailable(&self) -> bool {
        self.failed
    }

    pub fn update(
        &mut self,
        frame: &QuestionFrame,
        required: Option<&str>,
        language: &'static str,
        ctx: &egui::Context,
    ) {
        let size = frame.original.dimensions();
        let now = frame.video.time;
        if let Some(read) = &self.pending {
            match read.result.try_recv() {
                Ok(Ok(found)) => {
                    self.observed = found
                        .filter(|s| required.is_none_or(|role| role == s.role))
                        .map(|s| (read.video.clone(), read.size, s));
                    self.first_read = true;
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) => {
                    self.observed = None;
                    self.pending = None;
                    self.failed = true;
                }
            }
        }
        self.confirmed = None;
        if let Some((video, dimensions, hit)) = &self.observed {
            if *dimensions != size
                || video.time.elapsed() > Duration::from_millis(1000)
                || video.seq > frame.video.seq
                || !hit.still_visible(&frame.original)
                || difference(&video.preview, &frame.video.preview, Some(hit.point)) > 22
                || difference(&video.preview, &frame.video.preview, None) > 36
            {
                self.observed = None;
            } else if video.seq < frame.video.seq && video.time < now {
                self.confirmed = Some(*hit);
            }
        }
        // No image backlog. Re-read the label at a slower cadence while it
        // stays put, but resume searching quickly after a camera change.
        let period = if self.observed.is_some() {
            Duration::from_millis(480)
        } else {
            Duration::from_millis(155)
        };
        if self.failed
            || self.pending.is_some()
            || self
                .last_scan
                .is_some_and(|last| now.saturating_duration_since(last) < period)
        {
            return;
        }
        self.last_scan = Some(now);
        let subject = self.subject.clone();
        let pixels = frame.original.clone();
        let ctx = ctx.clone();
        let (tx, result) = mpsc::sync_channel(1);
        if thread::Builder::new()
            .name("npc-label".into())
            .spawn(move || {
                let found = scan(&pixels, language, &subject);
                if tx.send(found).is_ok() {
                    ctx.request_repaint();
                }
            })
            .is_ok()
        {
            self.pending = Some(Read {
                video: frame.video.clone(),
                size,
                result,
            });
        } else {
            self.failed = true;
        }
    }
}

pub(super) fn location(master: &FlightMaster) -> String {
    let (x, y) = master.point;
    let side = match x {
        0..=329 => "左侧",
        330..=454 => "中间偏左",
        455..=545 => "中央",
        546..=670 => "中间偏右",
        _ => "右侧",
    };
    let row = if y < 420 {
        "上方"
    } else if y > 580 {
        "下方"
    } else {
        ""
    };
    format!(
        "「{}」在画面{side}{row}，绿色称号下方（距左约 {}%，距上约 {}%）",
        master.role,
        (x + 5) / 10,
        (y + 5) / 10
    )
}
