//! Paired player bars in the 1922 × 1112 mage layout, including window chrome.
use azeroth_companion::realtime::VideoFrame;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const WINDOW: Duration = Duration::from_secs(2);

pub(super) use azeroth_companion::game::hud::{
    native_player_health, player_in_combat, read, target_engaged, target_health,
};

#[derive(Default)]
pub(super) struct Vitals {
    last: Option<(u64, Instant)>,
    previous: Option<[u8; 2]>,
    stable: Option<[u8; 2]>,
    recent: VecDeque<(Instant, [u8; 2])>,
    low: [bool; 2],
    dropped: [bool; 2],
}

impl Vitals {
    pub(super) fn needs_attention(&self, now: Instant) -> bool {
        self.last
            .is_some_and(|(_, at)| now.saturating_duration_since(at) < WINDOW)
            && (self.low.iter().any(|v| *v) || self.dropped[0])
    }

    pub(super) fn status(&self) -> Option<String> {
        let (_, time) = self.last?;
        let [hp, mp] = self.stable?;
        let approx = |v: u8| ((v + 5) / 10).clamp(1, 10) * 10;
        (time.elapsed() < WINDOW)
            .then(|| format!("估算  生命约 {}%  ·  法力约 {}%", approx(hp), approx(mp)))
    }

    pub(super) fn observe(&mut self, frame: &VideoFrame) -> Option<String> {
        let now = frame.time;
        if let Some((seq, time)) = self.last {
            if frame.seq <= seq || now <= time {
                return None;
            }
            if now.duration_since(time) > WINDOW {
                *self = Self::default();
            }
        }
        let Some(current) = read(&frame.preview) else {
            self.recent.clear();
            self.previous = None;
            self.stable = None;
            return None;
        };
        self.last = Some((frame.seq, now));
        let prior = self.previous.replace(current)?;
        self.stable = (0..2)
            .all(|i| current[i].abs_diff(prior[i]) <= 10)
            .then_some(current);
        self.recent
            .retain(|(time, _)| now.duration_since(*time) <= WINDOW);
        // Compare the lower of two earlier readings to the higher of the last two.
        // A single bright or obscured frame cannot trigger a drop or a recovery.
        let floor = [prior[0].min(current[0]), prior[1].min(current[1])];
        let ceiling = [prior[0].max(current[0]), prior[1].max(current[1])];
        self.recent.push_back((now, floor));
        for (i, threshold) in [35, 22].into_iter().enumerate() {
            if ceiling[i] <= threshold && !self.low[i] {
                self.low[i] = true;
                self.dropped[i] = true;
                return Some(
                    [
                        "看到  生命条偏低。\n建议  先停手拉开距离，能用护盾就先自保。",
                        "看到  法力条偏低。\n建议  先别开下一波，脱战后喝水回蓝。",
                    ][i]
                        .into(),
                );
            }
        }
        for i in 0..2 {
            let peak = self.recent.iter().map(|(_, v)| v[i]).max()?;
            let falling = peak.saturating_sub(ceiling[i]) >= 25;
            if falling && !self.low[i] && !self.dropped[i] {
                self.dropped[i] = true;
                return Some(
                    [
                        "看到  生命条正在快速缩短。\n建议  先拉开距离，用减速或控制争取时间。",
                        "看到  法力消耗很快。\n建议  先集中处理当前目标，给控制技能留蓝。",
                    ][i]
                        .into(),
                );
            }
            if peak.saturating_sub(floor[i]) < 15 {
                self.dropped[i] = false;
            }
            if self.low[i] && floor[i] >= 60 {
                self.low[i] = false;
                return Some([
                    "看到  生命条已回到一半以上。\n建议  再看一下法力和附近敌人，确认安全再拉怪。",
                    "看到  法力已回到一半以上。\n建议  先确认血量，再从单个目标开始。",
                ][i].into());
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage, imageops};

    fn sample(hp: u32, mp: u32) -> RgbaImage {
        let mut image = RgbaImage::new(1922, 1112);
        for (rows, percent, color) in [
            (807..820, hp, [100, 183, 18, 255]),
            (824..832, mp, [29, 104, 196, 255]),
        ] {
            for y in rows {
                for x in 518..638 {
                    let rgb = if x < 518 + 120 * percent / 100 {
                        color
                    } else {
                        [35, 25, 15, 255]
                    };
                    image.put_pixel(x, y, Rgba(rgb));
                }
            }
        }
        image
    }

    #[test]
    fn paired_bars_survive_thumbnail_but_occlusion_or_empty_slots_do_not() {
        let image = imageops::thumbnail(&sample(75, 25), 1280, 741);
        let [hp, mp] = read(&image).unwrap();
        assert!(hp.abs_diff(75) < 4 && mp.abs_diff(25) < 4);
        assert_eq!(read(&sample(75, 0)), None);
        let mut image = sample(75, 25);
        for y in 824..832 {
            for x in 575..638 {
                image.put_pixel(x, y, Rgba([80, 90, 90, 255]));
            }
        }
        assert_eq!(read(&image), None);
    }

    #[test]
    fn alerts_need_distinct_frames_and_do_not_repeat_or_bridge_gaps() {
        let now = Instant::now();
        let mut watch = Vitals::default();
        let mut observe = |seq, hp, mp| {
            watch.observe(&VideoFrame {
                seq,
                time: now + Duration::from_millis(seq * 200),
                preview: sample(hp, mp),
            })
        };
        assert!(observe(1, 100, 100).is_none());
        assert!(observe(2, 100, 100).is_none());
        assert!(observe(3, 60, 100).is_none());
        assert!(observe(3, 60, 100).is_none());
        assert!(observe(4, 60, 100).unwrap().contains("快速"));
        assert!(observe(5, 30, 100).is_none());
        assert!(observe(6, 30, 100).unwrap().contains("生命条偏低"));
        assert!(observe(7, 30, 100).is_none());
        assert!(observe(8, 70, 100).is_none());
        assert!(observe(9, 70, 100).unwrap().contains("回到"));
        assert!(observe(10, 70, 15).is_none());
        assert!(observe(25, 70, 15).is_none());
        assert!(observe(26, 70, 15).unwrap().contains("法力条偏低"));
        assert!(watch.status().unwrap().contains("约"));
    }
}
