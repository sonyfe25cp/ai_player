//! Local frame selection and encoding shared by timed and streaming vision.
use super::{Encoded, MOMENT_PREFIX, Session, VideoFrame};
use crate::pi::{AutomaticPermit, Scene};
use anyhow::{Context, Result, bail, ensure};
use image::{RgbaImage, codecs::jpeg::JpegEncoder, imageops};
use std::{
    borrow::Cow,
    sync::Arc,
    time::{Duration, Instant},
};

const OVERVIEW: (u32, u32) = (768, 480);
const DETAIL: (u32, u32) = (1280, 800);
pub(super) const MAX_OMNI_JPEG: usize = 190_000;
const IDLE_PERIOD: Duration = Duration::from_secs(4);

/// A small source already fits both profiles. Changing quality alone would
/// force a duplicate upload when a question arrives on an unchanged panel.
pub(crate) fn detail(image: &RgbaImage, question: bool) -> bool {
    question || (image.width() <= OVERVIEW.0 && image.height() <= OVERVIEW.1)
}

pub(crate) fn jpeg(source: &RgbaImage, detail: bool, omni: bool) -> Result<Vec<u8>> {
    let (w, h) = source.dimensions();
    ensure!(w > 0 && h > 0, "画面为空");
    let (bounds, quality) = if detail { (DETAIL, 78) } else { (OVERVIEW, 70) };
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
}

impl Sample {
    pub fn encode(self) -> Result<(Encoded, u64)> {
        let encoded = Encoded {
            seq: self.frame.seq,
            time: self.frame.time,
            jpeg: jpeg(&self.frame.preview, self.detail, self.omni)?,
            detail: self.detail,
            scene: Some(self.scene),
        };
        Ok((encoded, self.generation))
    }
}

impl Session<'_> {
    fn needs_update(&self, scene: &Arc<Scene>, time: Instant) -> bool {
        // Prime the comparison, including one update during a response.
        if self.frames.len() < 2 || !self.changed {
            return true;
        }
        // Omni cannot evict items. While no inference is due, keep its
        // buffer fixed. OpenAI can keep refreshing at a reduced rate.
        if self.omni.is_none()
            && self
                .last_sample
                .as_ref()
                .is_some_and(|last| time.saturating_duration_since(last.time) >= IDLE_PERIOD)
        {
            return true;
        }
        self.active.is_none()
            && self.job.is_none()
            && self.delivery.is_none()
            && Instant::now() >= self.next_auto
            && AutomaticPermit::prepare(self.agent.as_ref())
                .is_some_and(|permit| permit.changed(Some(scene)))
    }

    /// Decide before scaling, JPEG compression, Base64 and (for Omni) PCM.
    /// Compare against the last upload so gradual motion can accumulate.
    pub(super) fn select_frame(&mut self, frame: Arc<VideoFrame>) -> Option<Sample> {
        let omni = self.omni.is_some();
        let question = self.refresh
            && self
                .directive
                .question
                .as_deref()
                .is_some_and(|q| !q.starts_with(MOMENT_PREFIX));
        let detail = detail(&frame.preview, question);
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
        if !self.refresh && !confirmation {
            if self.scene().is_some_and(|old| !scene.differs(old)) {
                self.deferred = false;
                return None;
            }
            if !self.needs_update(&scene, frame.time) {
                self.deferred = true;
                return None;
            }
        }
        // Never let a newly granted permit race ahead of the selected frame.
        self.deferred = true;
        Some(Sample {
            frame,
            scene,
            detail,
            omni,
            generation: self.directive.generation,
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
            assert_eq!(encoded, if omni { 2 } else { 16 });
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
        let full = jpeg(&image, true, false).unwrap();
        for (jpeg, size) in [(&overview, (768, 432)), (&full, (1280, 720))] {
            let decoded = image::load_from_memory(jpeg).unwrap();
            assert_eq!((decoded.width(), decoded.height()), size);
        }
        assert!(overview.len() < full.len());
        eprintln!(
            "1280x720 synthetic JPEG: {} -> {} bytes",
            full.len(),
            overview.len()
        );
    }
}
