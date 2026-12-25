//! Back off only after several quiet samples. Decisions affect the next
//! readback or OCR pass, never whether to publish a newly captured frame.
use super::{
    GAME, OCR_INTERVAL, OcrClocks, Options, PARTY_TOOLTIP, PLAYER_INTERVAL, QuestionFrame,
    RgbaImage, VIDEO_INTERVAL, ocr_bounds,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const SETTLE: Duration = Duration::from_millis(800);
const QUIET_VIDEO: Duration = Duration::from_millis(375);
const QUIET_OCR: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct Activity {
    quiet_since: Option<Instant>,
    hud_changed: Option<Instant>,
}

impl Activity {
    pub(super) fn observe(&mut self, now: Instant, change: Change) {
        match change {
            Change::Motion => *self = Self::default(),
            Change::Quiet | Change::Hud => {
                self.quiet_since.get_or_insert(now);
                if change == Change::Hud {
                    self.hud_changed = Some(now);
                }
            }
        }
    }

    fn quiet(&self, now: Instant) -> bool {
        self.quiet_since
            .is_some_and(|at| now.saturating_duration_since(at) >= SETTLE)
    }

    pub(super) fn video_interval(&self, now: Instant) -> Duration {
        if self.quiet(now) {
            QUIET_VIDEO
        } else {
            VIDEO_INTERVAL
        }
    }

    pub(super) fn ocr_interval(&self, now: Instant, clocks: &OcrClocks) -> Duration {
        // Keep normal cadence for a second independent reading after a
        // change. A brief HUD change must survive a busy previous OCR pass.
        if !self.quiet(now)
            || self
                .hud_changed
                .is_some_and(|at| clocks.previous.is_none_or(|previous| previous < at))
            || clocks
                .player
                .is_some_and(|at| now.saturating_duration_since(at) >= PLAYER_INTERVAL)
        {
            OCR_INTERVAL
        } else {
            QUIET_OCR
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Change {
    Motion,
    Hud,
    Quiet,
}

impl Change {
    pub(super) fn between(old: &QuestionFrame, new: &QuestionFrame, layout: &Options) -> Self {
        if Arc::ptr_eq(&old.original, &new.original) {
            return Self::Quiet;
        }
        let (a, b) = (&old.original, &new.original);
        if a.dimensions() != b.dimensions() || moving(a, b) {
            return Self::Motion;
        }
        // Health/mana drops need consecutive timely samples even when the
        // rest of the window is still. Use the same pixels as the live alert.
        let forever = layout.game == GAME;
        if forever
            && super::super::vitals::read(&old.video.preview)
                != super::super::vitals::read(&new.video.preview)
        {
            return Self::Motion;
        }
        // Particle effects or a changing clock can cause local activity
        // without making a static view need six full readbacks per second.
        if [layout.minimap, layout.target, layout.tracker]
            .into_iter()
            .any(|region| changed_region(a, b, region))
            || (forever
                && [layout.player, layout.journal, PARTY_TOOLTIP]
                    .into_iter()
                    .any(|region| changed_region(a, b, region)))
        {
            return Self::Hud;
        }
        Self::Quiet
    }
}

// Count the area that moved, not the brightness of a small spell effect.
// Widespread lower-contrast camera motion should also restore full cadence.
fn moving(a: &RgbaImage, b: &RgbaImage) -> bool {
    const COLS: u32 = 48;
    const ROWS: u32 = 27;
    let (w, h) = a.dimensions();
    let (mut moderate, mut strong) = (0, 0);
    for row in 0..ROWS {
        let y = (2 * row + 1) * h / (2 * ROWS);
        for col in 0..COLS {
            let x = (2 * col + 1) * w / (2 * COLS);
            let (p, q) = (a[(x, y)].0, b[(x, y)].0);
            let delta = p[0]
                .abs_diff(q[0])
                .max(p[1].abs_diff(q[1]))
                .max(p[2].abs_diff(q[2]));
            moderate += u32::from(delta >= 9);
            strong += u32::from(delta >= 28);
        }
        if strong * 16 >= COLS * ROWS || moderate * 4 >= COLS * ROWS {
            return true;
        }
    }
    false
}

// Check every native pixel in the same boxes as OCR. A single changed
// stroke can fall between all the scene samples. Ignore alpha and slight
// shifts of translucent backgrounds; the periodic pass still reads them.
fn changed_region(a: &RgbaImage, b: &RgbaImage, region: [f32; 4]) -> bool {
    let (left, top, width, height) = ocr_bounds(a, region);
    (top..top + height).any(|y| {
        let start = ((y * a.width() + left) * 4) as usize;
        let end = start + width as usize * 4;
        let (p, q) = (&a.as_raw()[start..end], &b.as_raw()[start..end]);
        p != q
            && p.chunks_exact(4).zip(q.chunks_exact(4)).any(|(p, q)| {
                p[0].abs_diff(q[0]) >= 32 || p[1].abs_diff(q[1]) >= 32 || p[2].abs_diff(q[2]) >= 32
            })
    })
}

#[cfg(test)]
mod tests {
    use super::super::{STEERING_INTERVAL, Sampler, Session, mailbox};
    use super::*;
    use image::Rgba;

    #[test]
    fn exact_repeats_share_pixels_but_never_reuse_sample_times_or_approximate_matches() {
        let now = Instant::now();
        let image = RgbaImage::new(192, 108);
        let first = QuestionFrame::new(1, now, image.clone());
        let second = QuestionFrame::sampled(
            first.capture_id,
            2,
            now + VIDEO_INTERVAL,
            image.clone(),
            Some(&first),
        );
        assert!(Arc::ptr_eq(&first.original, &second.original));
        assert!(!Arc::ptr_eq(&first.video, &second.video));
        assert_eq!(first.video.time, now);
        assert_eq!(second.video.time, now + VIDEO_INTERVAL);
        assert_eq!(second.video.seq, 2);
        let mut changed = image;
        changed[(191, 107)][0] = 1;
        let third = QuestionFrame::sampled(
            first.capture_id,
            3,
            now + VIDEO_INTERVAL * 2,
            changed,
            Some(&second),
        );
        assert!(!Arc::ptr_eq(&second.original, &third.original));
        assert_eq!(third.video.preview[(191, 107)][0], 1);
    }

    #[test]
    fn particles_and_dim_motion_can_settle_but_camera_motion_and_resize_restore_cadence() {
        let now = Instant::now();
        let options = Options::game_layout();
        let base = QuestionFrame::new(1, now, RgbaImage::new(480, 270));
        let classify = |image| Change::between(&base, &QuestionFrame::new(2, now, image), &options);
        let small = RgbaImage::from_fn(480, 270, |x, y| {
            if x < 50 && y < 50 {
                Rgba([255; 4])
            } else {
                Rgba([7, 3, 2, 255])
            }
        });
        assert_eq!(classify(small), Change::Quiet);
        for (w, h, v) in [(480, 270, 11), (480, 270, 100), (270, 480, 0)] {
            assert_eq!(
                classify(RgbaImage::from_pixel(w, h, Rgba([v; 4]))),
                Change::Motion
            );
        }
        let mut activity = Activity::default();
        activity.observe(now, Change::Quiet);
        assert_eq!(
            activity.video_interval(now + VIDEO_INTERVAL),
            VIDEO_INTERVAL
        );
        assert_eq!(activity.video_interval(now + SETTLE), QUIET_VIDEO);
        activity.observe(now + SETTLE, Change::Motion);
        assert_eq!(activity.video_interval(now + SETTLE), VIDEO_INTERVAL);
    }

    #[test]
    fn a_single_native_stroke_in_each_ocr_region_wakes_ocr_even_between_grid_points() {
        let now = Instant::now();
        let mut options = Options::game_layout();
        options.target = [0.2, 0.3, 0.04, 0.04];
        let base = QuestionFrame::new(1, now, RgbaImage::new(480, 270));
        for region in [
            options.minimap,
            options.tracker,
            options.player,
            options.target,
            options.journal,
            PARTY_TOOLTIP,
        ] {
            let mut image = (*base.original).clone();
            let (x, y, w, h) = ocr_bounds(&image, region);
            image[(x + w - 1, y + h - 1)] = Rgba([0, 128, 0, 255]);
            let next = QuestionFrame::new(2, now + SETTLE, image);
            assert_eq!(
                Change::between(&base, &next, &options),
                Change::Hud,
                "{region:?}"
            );
        }
        let mut activity = Activity::default();
        let mut clocks = OcrClocks {
            last: Some(now),
            ..Default::default()
        };
        activity.observe(now, Change::Quiet);
        assert_eq!(activity.ocr_interval(now + SETTLE, &clocks), QUIET_OCR);
        activity.observe(now + SETTLE, Change::Hud);
        activity.observe(now + SETTLE * 2, Change::Quiet);
        assert_eq!(activity.video_interval(now + SETTLE * 2), QUIET_VIDEO);
        assert_eq!(
            activity.ocr_interval(now + SETTLE * 2, &clocks),
            OCR_INTERVAL
        );
        clocks.previous = clocks.last.replace(now + SETTLE * 2);
        assert_eq!(
            activity.ocr_interval(now + SETTLE * 3, &clocks),
            OCR_INTERVAL
        );
        clocks.previous = clocks.last.replace(now + SETTLE * 3);
        assert_eq!(activity.ocr_interval(now + SETTLE * 3, &clocks), QUIET_OCR);
        clocks.player = Some(now);
        assert_eq!(
            activity.ocr_interval(now + SETTLE * 3, &clocks),
            OCR_INTERVAL
        );
    }

    #[test]
    fn a_local_health_drop_wakes_fast_video_before_the_confirmation_reading() {
        let bars = |hp| {
            let mut image = RgbaImage::new(961, 556);
            for y in 403..411 {
                for x in 259..320 {
                    image[(x, y)] = if x < hp {
                        Rgba([60, 180, 20, 255])
                    } else {
                        Rgba([35, 25, 15, 255])
                    };
                }
            }
            for y in 412..417 {
                for x in 259..320 {
                    image[(x, y)] = Rgba([29, 104, 196, 255]);
                }
            }
            QuestionFrame::new(1, Instant::now(), image)
        };
        assert_eq!(
            Change::between(&bars(310), &bars(280), &Options::game_layout()),
            Change::Motion
        );
    }

    #[test]
    fn dialog_game_and_steering_bypass_idle_backoff_and_ocr_gets_real_samples() {
        let session = Session::synthetic_video(Duration::ZERO);
        let time = session.video().unwrap().time;
        let start = time - QUIET_OCR;
        session
            .feed
            .state
            .lock()
            .unwrap()
            .activity
            .observe(start, Change::Quiet);
        let (sender, _rx) = mailbox();
        let sampler = Sampler {
            feed: session.feed.clone(),
            sender,
            last: Some(time),
        };
        let mut clocks = OcrClocks {
            last: Some(time - OCR_INTERVAL),
            ..Default::default()
        };
        assert!(!sampler.readback_due(time + VIDEO_INTERVAL));
        assert!(sampler.readback_due(time + QUIET_VIDEO));
        assert!(session.feed.next_ocr_sample(&mut clocks).is_none());
        clocks.last = Some(start);
        assert_eq!(
            session
                .feed
                .next_ocr_sample(&mut clocks)
                .unwrap()
                .video
                .time,
            time
        );
        assert!(session.feed.next_ocr_sample(&mut clocks).is_none());
        session.set_dialog_ocr(true);
        assert!(sampler.readback_due(time + VIDEO_INTERVAL));
        clocks.last = Some(time - OCR_INTERVAL);
        assert!(session.feed.next_ocr_sample(&mut clocks).is_some());
        session.set_dialog_ocr(false);
        session.set_game_ocr(true);
        assert!(sampler.readback_due(time + VIDEO_INTERVAL));
        assert!(!sampler.readback_due(time + STEERING_INTERVAL));
        session.set_steering(true);
        assert!(sampler.readback_due(time + STEERING_INTERVAL));
    }
}
