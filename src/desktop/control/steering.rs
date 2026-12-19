//! One approved landmark, one continuous W press. Only new camera samples
//! can extend it. This model has neither an input handle nor a model client.
mod landmark;
#[cfg(test)]
mod tests;

use azeroth_companion::{
    assistant::pilot::{Action, valid_waypoint},
    realtime::VideoFrame,
};
use landmark::Landmark;
use std::time::{Duration, Instant};

const LEASE: Duration = Duration::from_millis(300);
const MAX_AGE: Duration = Duration::from_millis(220);
const MAX_TRAVEL: Duration = Duration::from_secs(6);
const STALL: Duration = Duration::from_millis(700);
const TURN_INTERVAL: Duration = Duration::from_millis(350);

pub(super) struct Travel {
    pub action: Action,
    pub until: Instant,
    limit: Instant,
    size: (u32, u32),
    landmark: Landmark,
    last: (u64, Instant),
    progress: (i32, Instant),
    speed: f32,
    last_turn: Option<Instant>,
    turn_ms: u64,
    health: Option<u8>,
}

#[derive(Debug, PartialEq)]
pub(super) enum Update {
    Wait,
    Renew(Option<(&'static str, Duration)>),
    Brake(&'static str),
}

impl Travel {
    pub fn start(
        frame: &VideoFrame,
        size: (u32, u32),
        (x, y): (u16, u16),
        turn_ms: u64,
        now: Instant,
        order_limit: Instant,
    ) -> Option<Self> {
        if !valid_waypoint(x, y)
            || now.checked_duration_since(frame.time)? > MAX_AGE
            || order_limit <= now + LEASE
        {
            return None;
        }
        let mut landmark = Landmark::new(&frame.preview, x, y)?;
        // A repeating texture can have enough contrast yet be impossible
        // to follow. Require a unique peak before the initial W-down.
        landmark.track(&frame.preview, false)?;
        Some(Self {
            action: Action::Approach { x, y },
            until: now + LEASE,
            limit: order_limit.min(now + MAX_TRAVEL),
            size,
            progress: (landmark.position().1, now),
            landmark,
            last: (frame.seq, now),
            speed: 0.,
            last_turn: None,
            turn_ms,
            health: super::super::vitals::read(&frame.preview).map(|bars| bars[0]),
        })
    }

    pub fn update(&mut self, frame: &VideoFrame, size: (u32, u32), now: Instant) -> Update {
        use Update::*;
        if now >= self.limit {
            return Brake("本段已到时限");
        }
        if now >= self.until || self.size != size || frame.time > now {
            return Brake("画面中断或尺寸改变");
        }
        if frame.seq <= self.last.0 || frame.time <= self.last.1 {
            return Wait;
        }
        let age = now.duration_since(frame.time);
        if age > MAX_AGE {
            return Brake("画面延迟过高");
        }
        if let Some([hp, _]) = super::super::vitals::read(&frame.preview) {
            let baseline = self.health.get_or_insert(hp);
            if hp.saturating_add(5) < *baseline {
                return Brake("检测到生命下降");
            }
            *baseline = hp.max(*baseline);
        }
        let turning = self
            .last_turn
            .is_some_and(|t| now.duration_since(t) < TURN_INTERVAL);
        let previous = self.landmark.position().1;
        let Some((x, y)) = self.landmark.track(&frame.preview, turning) else {
            return Brake("地标已丢失或无法区分");
        };
        if !(350..=650).contains(&x) || y < self.progress.0 - 18 {
            return Brake("地标偏离前进方向");
        }

        // Estimate downward image velocity (per mille per second). Brake one
        // camera interval plus capture lag early, before the avatar obscures
        // the ground point. This is not an estimate of distance in yards.
        let dt = frame
            .time
            .duration_since(self.last.1)
            .as_secs_f32()
            .max(0.04);
        self.speed = 0.55 * self.speed + 0.45 * (y - previous) as f32 / dt;
        self.last = (frame.seq, frame.time);
        let ahead = self.speed.max(0.) * (age.as_secs_f32() + 0.085);
        if y as f32 + ahead >= 580. {
            return Brake("已接近画面地标");
        }
        if y >= self.progress.0 + 6 {
            self.progress = (y, frame.time);
        } else if frame.time.duration_since(self.progress.1) >= STALL {
            return Brake("地标未持续接近，可能受阻");
        }

        // Use the player's half-turn calibration, a centre dead band and a
        // cooldown. With a roughly 90° view, correct ~70% of the error at once.
        let error = x.abs_diff(500);
        let ms = u64::from(error) * self.turn_ms * 35 / 100_000;
        // A faster turn binding can require a pulse shorter than the input
        // timer can produce. Rounding it up would steer across the target.
        let turn = if !turning && error > 45 && y < 530 && ms >= 10 {
            self.last_turn = Some(now);
            Some((
                if x < 500 { "A" } else { "D" },
                Duration::from_millis(ms.min(50)),
            ))
        } else {
            None
        };
        self.until = (frame.time + LEASE).min(self.limit);
        Renew(turn)
    }
}
