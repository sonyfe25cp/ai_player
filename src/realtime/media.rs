//! Local frame selection and encoding shared by timed and streaming vision.
use super::{COMPARISON_WINDOW, Encoded, MOMENT_PREFIX, Session, VideoFrame};
use crate::pi::{AutomaticPermit, Scene};
use anyhow::{Context, Result, bail, ensure};
use image::{RgbaImage, codecs::jpeg::JpegEncoder, imageops};
use std::{
    borrow::Cow,
    sync::Arc,
    time::{Duration, Instant},
};

const OVERVIEW: (u32, u32) = (768, 480);
const COMPACT: (u32, u32) = (640, 400);
const DETAIL: (u32, u32) = (1280, 800);
pub(super) const MAX_OMNI_JPEG: usize = 190_000;

/// A small source already fits both profiles. Changing quality alone would
/// force a duplicate upload when a question arrives on an unchanged panel.
fn detail(image: &RgbaImage, question: bool) -> bool {
    question || (image.width() <= OVERVIEW.0 && image.height() <= OVERVIEW.1)
}

pub(crate) fn compact_detail(image: &RgbaImage, question: bool) -> bool {
    question || (image.width() <= COMPACT.0 && image.height() <= COMPACT.1)
}

pub(crate) fn jpeg(source: &RgbaImage, detail: bool, omni: bool) -> Result<Vec<u8>> {
    let (bounds, quality) = if detail {
        (DETAIL, 78)
    } else if omni {
        (COMPACT, 66)
    } else {
        (OVERVIEW, 70)
    };
    encode(source, bounds, quality, omni)
}

pub(crate) fn timed_jpeg(source: &RgbaImage, detail: bool) -> Result<Vec<u8>> {
    if detail {
        jpeg(source, true, false)
    } else {
        encode(source, COMPACT, 66, false)
    }
}

fn encode(source: &RgbaImage, bounds: (u32, u32), quality: u8, omni: bool) -> Result<Vec<u8>> {
    let (w, h) = source.dimensions();
    ensure!(w > 0 && h > 0, "画面为空");
    let mut image = Cow::Borrowed(source);
    let mut bytes = Vec::new();
    for ((max_w, max_h), q) in [
        (bounds, quality),
        (bounds, 55),
        ((640, 400), 42),
        ((384, 240), 36),
    ] {
        if image.width() > max_w || image.height() > max_h {
            let ratio = (max_w as f64 / w as f64).min(max_h as f64 / h as f64);
            image = Cow::Owned(imageops::thumbnail(
                source,
                (w as f64 * ratio).round().max(1.) as u32,
                (h as f64 * ratio).round().max(1.) as u32,
            ));
        }
        bytes.clear();
        JpegEncoder::new_with_quality(&mut bytes, q)
            .encode_image(image.as_ref())
            .context("视频帧编码失败")?;
        if !omni || bytes.len() <= MAX_OMNI_JPEG {
            return Ok(bytes);
        }
    }
    bail!("百炼视频帧压缩后仍过大")
}

pub(super) struct Sample {
    frame: Arc<VideoFrame>,
    scene: Arc<Scene>,
    detail: bool,
    omni: bool,
    generation: u64,
    prior: bool,
}

impl Sample {
    pub fn encode(self) -> Result<(Encoded, u64, bool)> {
        let encoded = Encoded {
            seq: self.frame.seq,
            time: self.frame.time,
            jpeg: jpeg(&self.frame.preview, self.detail, self.omni)?,
            detail: self.detail,
            scene: Some(self.scene),
        };
        Ok((encoded, self.generation, self.prior))
    }
}

pub(super) struct Comparison {
    frame: Arc<VideoFrame>,
    scene: Arc<Scene>,
}

pub(crate) fn asks_for_change(prompt: &str) -> bool {
    let lower = prompt.to_ascii_lowercase();
    [
        "变化",
        "变动",
        "变了",
        "刚才",
        "刚刚",
        "之前",
        "上次",
        "前后",
        "先后",
        "两张",
        "两帧",
        "上一",
        "对比",
        "对照",
        "比较",
        "相比",
        "差别",
        "不同",
        "进展",
        "进度",
        "下一步",
        "发生",
        "change",
        "compare",
        "before",
        "difference",
    ]
    .iter()
    .any(|term| lower.contains(term))
}

impl Session<'_> {
    fn needs_update(&self, scene: &Arc<Scene>) -> bool {
        // Prime the first pair. OpenAI can accept a changed frame mid-turn.
        // Once primed, keep deferred changes local until a turn is due.
        if self.uploaded < 2 || (self.omni.is_none() && !self.changed) {
            return true;
        }
        self.active.is_none()
            && self.job.is_none()
            && self.delivery.is_none()
            && Instant::now() >= self.next_auto
            && AutomaticPermit::prepare(self.agent.as_ref())
                .is_some_and(|permit| permit.changed(Some(scene)))
    }

    // Preserve a recent comparison after the remote window expires. Keep
    // just one small unencoded thumbnail, never the full capture Arc. It
    // leaves the machine only on an explicit question about a change.
    fn remember_comparison(&mut self, frame: &VideoFrame, scene: Arc<Scene>) {
        if self.frames.back().is_some_and(|(_, t)| {
            frame.time.saturating_duration_since(*t) < COMPARISON_WINDOW - Duration::from_secs(2)
        }) || self.comparison.as_ref().is_some_and(|old| {
            frame.time.saturating_duration_since(old.frame.time) < Duration::from_millis(1500)
        }) {
            return;
        }
        let (w, h) = frame.preview.dimensions();
        if w == 0 || h == 0 {
            return;
        }
        let ratio = (384. / w as f64).min(240. / h as f64).min(1.);
        let width = (w as f64 * ratio).round().max(1.) as u32;
        let height = (h as f64 * ratio).round().max(1.) as u32;
        let preview = RgbaImage::from_fn(width, height, |x, y| {
            *frame.preview.get_pixel(x * w / width, y * h / height)
        });
        self.comparison = Some(Comparison {
            frame: Arc::new(VideoFrame {
                seq: frame.seq,
                time: frame.time,
                preview,
            }),
            scene,
        });
    }

    /// Decide before scaling, JPEG compression, Base64 and (for Omni) PCM.
    /// Compare against the last upload so gradual motion can accumulate.
    pub(super) fn select_frame(&mut self, frame: Arc<VideoFrame>) -> Option<Sample> {
        if self.directive.private_context.is_some() {
            return None;
        }
        let omni = self.omni.is_some();
        if self
            .comparison
            .as_ref()
            .is_some_and(|old| old.frame.time.elapsed() > Duration::from_secs(2))
        {
            self.comparison = None;
        }
        let question = self.refresh
            && self
                .directive
                .question
                .as_deref()
                .is_some_and(|q| !q.starts_with(MOMENT_PREFIX));
        let detail = if omni {
            compact_detail(&frame.preview, question)
        } else {
            detail(&frame.preview, question)
        };
        let confirmation = omni && self.frames.len() == 1 && !self.refresh;
        if !self.frames.is_empty()
            && self
                .last_sample
                .as_ref()
                .is_some_and(|last| last.seq == frame.seq && (!detail || last.detail))
        {
            self.deferred = false;
            self.refresh = false;
            return None;
        }
        let scene = Scene::sample(&frame.preview);
        if question
            && let Some(prior) = self.comparison.take()
            && self
                .directive
                .question
                .as_deref()
                .is_some_and(asks_for_change)
            && self.frames.is_empty()
            && prior.frame.time < frame.time
            && scene.differs(&prior.scene)
        {
            self.deferred = true;
            return Some(Sample {
                frame: prior.frame,
                scene: prior.scene,
                detail: false,
                omni,
                generation: self.directive.generation,
                prior: true,
            });
        }
        if !self.refresh && !confirmation {
            if self.scene().is_some_and(|old| !scene.differs(old)) {
                self.deferred = false;
                return None;
            }
            if !self.needs_update(&scene) {
                self.remember_comparison(&frame, scene);
                self.deferred = true;
                return None;
            }
        }
        // Never let a newly granted permit race ahead of the selected frame.
        self.deferred = true;
        self.comparison = None;
        Some(Sample {
            frame,
            scene,
            detail,
            omni,
            generation: self.directive.generation,
            prior: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        pi::SharedContext,
        realtime::{Events, INSTRUCTIONS, Provider, bailian::Omni},
    };
    use image::Rgba;
    use tokio::sync::mpsc;

    fn sample(time: Instant, seq: u64, shade: u8) -> Arc<VideoFrame> {
        Arc::new(VideoFrame {
            time,
            seq,
            preview: RgbaImage::from_pixel(32, 24, Rgba([shade, shade, shade, 255])),
        })
    }

    #[test]
    fn busy_minute_without_inference_limits_uploads_and_refreshes_before_a_turn() {
        for omni in [false, true] {
            let events = Events::default();
            let (tx, mut rx) = mpsc::channel(8);
            let mut session = Session::new(tx, &events);
            let context = SharedContext::default();
            context.manage_automatic();
            session.agent = Some(context.clone());
            session.ready = true;
            if omni {
                session.omni = Some(Omni::new(Provider::BailianPayAsYouGo, INSTRUCTIONS));
            }
            let start = Instant::now() - Duration::from_secs(60);
            let mut encoded = 0;
            let mut audio = 0;
            for i in 0..60 {
                let time = start + Duration::from_secs(i);
                let current = sample(time, i + 1, (i % 3) as u8 * 100);
                if let Some(selected) = session.select_frame(current) {
                    encoded += 1;
                    session.upload(selected.encode().unwrap().0).unwrap();
                    session.deferred = false;
                }
                while let Ok(packet) = rx.try_recv() {
                    if packet
                        .message
                        .to_text()
                        .unwrap()
                        .contains("input_audio_buffer.append")
                    {
                        audio += 1;
                    }
                }
            }
            assert_eq!(encoded, 2);
            assert_eq!(session.uploaded, encoded);
            assert_eq!(audio, if omni { 2 } else { 0 });
            assert_eq!(context.automatic_requests(), 0);
            assert!(session.deferred);
            context.set_automatic(true);
            // Granting permission cannot start Pi against the old buffer.
            session.schedule().unwrap();
            assert!(session.job.is_none());
            assert!(
                session
                    .select_frame(sample(Instant::now(), 61, 255))
                    .is_some()
            );
        }
    }

    #[test]
    fn locally_held_comparison_is_small_recent_and_only_for_explicit_changes() {
        let events = Events::default();
        for omni in [false, true] {
            for (prompt, age, shade, expected) in [
                ("画面有什么变化？", 1, 220, true),
                ("我几级？", 1, 220, false),
                ("画面有什么变化？", 3, 220, false),
                ("画面有什么变化？", 1, 21, false),
            ] {
                let (tx, mut rx) = mpsc::channel(8);
                let mut session = Session::new(tx, &events);
                session.ready = true;
                session.uploaded = 2;
                session.changed = true;
                if omni {
                    session.omni = Some(Omni::new(Provider::BailianPayAsYouGo, INSTRUCTIONS));
                }
                let context = SharedContext::default();
                context.manage_automatic();
                session.agent = Some(context);
                let original = Arc::new(VideoFrame {
                    time: Instant::now() - Duration::from_secs(age),
                    seq: 3,
                    preview: RgbaImage::from_pixel(960, 540, Rgba([20, 20, 20, 255])),
                });
                assert!(session.select_frame(original.clone()).is_none());
                assert_eq!(Arc::strong_count(&original), 1);
                let previous = &session.comparison.as_ref().unwrap().frame;
                assert_eq!(previous.preview.dimensions(), (384, 216));
                assert!(rx.try_recv().is_err());

                session.directive.question = Some(prompt.into());
                session.refresh = true;
                let current = Arc::new(VideoFrame {
                    time: Instant::now(),
                    seq: 4,
                    preview: RgbaImage::from_pixel(960, 540, Rgba([shade, shade, shade, 255])),
                });
                let first = session.select_frame(current.clone()).unwrap();
                assert_eq!(first.prior, expected);
                let last = if expected {
                    assert_eq!(first.frame.seq, 3);
                    session.upload(first.encode().unwrap().0).unwrap();
                    session.select_frame(current).unwrap()
                } else {
                    first
                };
                assert!(last.detail && !last.prior);
                assert_eq!(last.frame.seq, 4);
            }
        }
    }

    #[test]
    fn stale_preuploads_expire_once_and_a_new_permit_requires_a_fresh_scene() {
        for omni in [false, true] {
            let events = Events::default();
            let (tx, mut rx) = mpsc::channel(8);
            let mut session = Session::new(tx, &events);
            let context = SharedContext::default();
            context.manage_automatic();
            session.agent = Some(context.clone());
            session.ready = true;
            if omni {
                session.omni = Some(Omni::new(Provider::BailianPayAsYouGo, INSTRUCTIONS));
            }
            let start = Instant::now() - Duration::from_secs(25);
            for i in 0..2 {
                let f = sample(start + Duration::from_secs(i), i + 1, i as u8 * 100);
                let (encoded, _, _) = session.select_frame(f).unwrap().encode().unwrap();
                session.upload(encoded).unwrap();
                session.deferred = false;
            }
            while rx.try_recv().is_ok() {}
            assert!(
                session
                    .select_frame(sample(Instant::now(), 3, 200))
                    .is_none()
            );
            session.schedule().unwrap();
            if omni {
                assert!(session.renew_omni());
                assert!(!session.renew_omni());
                session.ready = true;
            } else {
                assert_eq!(rx.len(), 2);
            }
            assert!(session.frames.is_empty() && session.last_sample.is_none());
            assert!(
                session
                    .select_frame(sample(Instant::now(), 4, 160))
                    .is_none()
            );
            context.set_automatic(true);
            session.schedule().unwrap();
            assert!(session.job.is_none());
            let current = session
                .select_frame(sample(Instant::now(), 5, 255))
                .unwrap();
            assert!(!current.prior);
            assert_eq!(current.frame.seq, 5);
            let permit = AutomaticPermit::prepare(Some(&context)).unwrap();
            assert!(permit.start(Some(&current.scene)));
            assert!(!permit.start(Some(&current.scene)));
            assert_eq!(context.automatic_requests(), 1);
        }
    }

    #[test]
    fn skip_noise_before_encoding_but_always_check_small_changes_for_questions() {
        let events = Events::default();
        let (tx, _rx) = mpsc::channel(8);
        let mut session = Session::new(tx, &events);
        let original = sample(Instant::now(), 1, 55);
        let selected = session.select_frame(original).unwrap();
        session.upload(selected.encode().unwrap().0).unwrap();
        let mut changed = sample(Instant::now(), 2, 56);
        Arc::get_mut(&mut changed)
            .unwrap()
            .preview
            .put_pixel(1, 1, Rgba([255; 4]));
        assert!(session.select_frame(changed.clone()).is_none());
        session.directive.question = Some("左上角是什么？".into());
        session.refresh = true;
        let selected = session.select_frame(changed).unwrap();
        assert!(selected.detail);
        session.upload(selected.encode().unwrap().0).unwrap();
        assert_eq!(session.frames.len(), 1);
        assert_eq!(session.uploaded, 2);
    }

    #[test]
    fn overview_reduces_pixels_and_wire_bytes_without_cropping_the_window() {
        let image = RgbaImage::from_fn(1280, 720, |x, y| {
            Rgba([(x / 8) as u8, (x ^ y) as u8, (y / 4) as u8, 255])
        });
        let overview = jpeg(&image, false, false).unwrap();
        let timed = timed_jpeg(&image, false).unwrap();
        let full = jpeg(&image, true, false).unwrap();
        for (jpeg, size) in [
            (&timed, (640, 360)),
            (&overview, (768, 432)),
            (&full, (1280, 720)),
        ] {
            let decoded = image::load_from_memory(jpeg).unwrap();
            assert_eq!((decoded.width(), decoded.height()), size);
        }
        assert!(timed.len() < overview.len() && overview.len() < full.len());
        eprintln!(
            "1280x720 synthetic JPEG: {} -> {} bytes",
            full.len(),
            overview.len()
        );
    }
}
