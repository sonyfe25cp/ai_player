//! A route is a paid click. The worker can inspect pixels but never owns
//! the window, and the label it read must still be visible at dispatch.
use super::{QuestionFrame, pilot::difference};
use crate::desktop::flight;
use anyhow::{Result, ensure};
use image::RgbaImage;
use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

struct Pending {
    sample: QuestionFrame,
    result: mpsc::Receiver<Result<[u32; 4]>>,
}

pub(super) struct Boarding {
    before: QuestionFrame,
    point: (u16, u16),
    station: String,
    pending: Option<Pending>,
}

impl Boarding {
    pub fn new(before: QuestionFrame, point: (u16, u16), station: String) -> Self {
        Self {
            before,
            point,
            station,
            pending: None,
        }
    }

    pub fn pixel(&self) -> (u32, u32) {
        let (width, height) = self.before.original.dimensions();
        (
            u32::from(self.point.0) * (width - 1) / 1000,
            u32::from(self.point.1) * (height - 1) / 1000,
        )
    }

    pub fn check_map(&self, frame: &QuestionFrame, starting: bool) -> Result<()> {
        let old = &self.before.video;
        let new = &frame.video.preview;
        ensure!(
            self.before.original.dimensions() == frame.original.dimensions()
                && difference(&old.preview, new, None) <= 18,
            "航线图已变化，未点击"
        );
        // The tooltip should only appear after we start moving.
        if starting {
            ensure!(
                old.time.elapsed() < Duration::from_secs(1)
                    && difference(&old.preview, new, Some(self.point)) <= 22,
                "航点已变化，未移动鼠标"
            );
        }
        Ok(())
    }

    pub fn ready(&mut self, frame: &QuestionFrame, arrived: Instant) -> Result<bool> {
        if frame.video.time <= arrived + Duration::from_millis(300) {
            return Ok(false);
        }
        let Some(check) = &self.pending else {
            let (tx, result) = mpsc::sync_channel(1);
            let before = self.before.original.clone();
            let after = frame.original.clone();
            let point = self.pixel();
            let name = self.station.clone();
            thread::Builder::new()
                .name("flight-hover".into())
                .spawn(move || {
                    let _ = tx.send(flight::verify_hover(&before, &after, point, &name));
                })?;
            self.pending = Some(Pending {
                sample: frame.clone(),
                result,
            });
            return Ok(false);
        };
        let rect = match check.result.try_recv() {
            Ok(r) => r?,
            Err(mpsc::TryRecvError::Empty) => return Ok(false),
            Err(_) => anyhow::bail!("站名核对中断，未点击"),
        };
        let sample = &check.sample;
        ensure!(
            sample.video.time.elapsed() < Duration::from_secs(3)
                && difference(
                    &sample.video.preview,
                    &frame.video.preview,
                    Some(self.point)
                ) <= 12
                && same_label(&sample.original, &frame.original, rect),
            "悬停站名已变化或过期，未点击"
        );
        Ok(true)
    }
}

pub(super) fn same_label(old: &RgbaImage, new: &RgbaImage, [l, t, r, b]: [u32; 4]) -> bool {
    if old.dimensions() != new.dimensions()
        || r > old.width()
        || b > old.height()
        || l >= r
        || t >= b
    {
        return false;
    }
    // Check high-contrast lettering independently from the background.
    let mut ink = 0;
    let mut changed = 0;
    for y in t..b {
        for x in l..r {
            let a = old.get_pixel(x, y);
            let z = new.get_pixel(x, y);
            if a[0].max(a[1]) > 160 || z[0].max(z[1]) > 160 {
                ink += 1;
                changed += u32::from((0..3).any(|i| a[i].abs_diff(z[i]) > 35));
            }
        }
    }
    ink > 0 && changed * 50 <= ink
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_hidden_or_replaced_station_even_when_map_is_unchanged() {
        let blank = RgbaImage::new(160, 90);
        let mut label = blank.clone();
        for x in 21..41 {
            label.put_pixel(x, 30, image::Rgba([240; 4]));
        }
        let rect = [20, 25, 46, 35];
        assert!(same_label(&label, &label, rect));
        assert!(!same_label(&label, &blank, rect));
        let mut changed = label.clone();
        changed.put_pixel(35, 30, image::Rgba([0; 4]));
        assert!(!same_label(&label, &changed, rect));
        assert!(!same_label(&label, &label, [20, 25, 200, 35]));
    }
}
