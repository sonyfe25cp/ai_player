//! Advance a planned path on UI ticks. Arrival requires a fresh cursor reading;
//! the caller separately verifies the dialog before it can request a click.
use super::{
    game_input::{Action, GameWindow, PlayerInput},
    motion::{Point, Profile},
};
use anyhow::{Result, ensure};
use std::time::{Duration, Instant};

const MAX_TICK_GAP: Duration = Duration::from_millis(250);
// A delayed UI frame may stretch the gesture, never fast-forward the pointer
// through an entire series of positions in one visible update.
const MAX_ADVANCE: Duration = Duration::from_millis(20);

pub(super) struct Pointer {
    size: (u32, u32),
    started: Instant,
    last_tick: Instant,
    path: Vec<Point>,
    elapsed: Duration,
    expected: (u32, u32),
}

impl Pointer {
    pub fn start(
        profile: &Profile,
        window: &GameWindow,
        size: (u32, u32),
        end: (u32, u32),
    ) -> Result<Self> {
        let start = window.cursor(size.0, size.1)?;
        Self::plan(profile, start, size, end, Instant::now())
    }

    fn plan(
        profile: &Profile,
        start: (u32, u32),
        size: (u32, u32),
        end: (u32, u32),
        now: Instant,
    ) -> Result<Self> {
        let path = profile.move_to(start, end);
        // Check every sample, even those a slow UI may skip. Clamping a
        // curved path can otherwise cause movement across window borders.
        ensure!(
            path.iter()
                .all(|p| p.x >= 0 && p.y >= 0 && (p.x as u32) < size.0 && (p.y as u32) < size.1)
                && path.last().is_some_and(|p| (p.x as u32, p.y as u32) == end),
            "鼠标轨迹超出游戏画面，未移动"
        );
        Ok(Self {
            size,
            started: now,
            last_tick: now,
            path,
            elapsed: Duration::ZERO,
            expected: start,
        })
    }

    pub fn destination(&self) -> (u32, u32) {
        let last = self.path.last().expect("validated pointer path");
        (last.x as u32, last.y as u32)
    }

    /// Interpolate between preflighted pixels at the actual render time.
    /// Rounding down to the last 120 Hz sample causes a brief stop followed
    /// by a double step when a display refresh falls just before a deadline.
    fn position(&self, elapsed: Duration) -> (u32, u32) {
        let next = self.path.partition_point(|p| p.time <= elapsed);
        let Some(b) = self.path.get(next) else {
            return self.destination();
        };
        let a = self.path[next - 1]; // The first sample is at time zero.
        let f = (elapsed - a.time).div_duration_f64(b.time - a.time);
        let lerp = |from: i32, to: i32| (f64::from(from) + f64::from(to - from) * f).round() as u32;
        (lerp(a.x, b.x), lerp(a.y, b.y))
    }

    pub fn tick(&mut self, window: &GameWindow, size: (u32, u32)) -> Result<bool> {
        let (width, height) = size;
        let cursor = window.cursor(width, height)?;
        self.advance(Instant::now(), size, cursor, |x, y| {
            window.send(Action::Move {
                x,
                y,
                width,
                height,
            })
        })
    }

    fn advance(
        &mut self,
        now: Instant,
        size: (u32, u32),
        cursor: (u32, u32),
        send: impl FnOnce(u32, u32) -> Result<()>,
    ) -> Result<bool> {
        ensure!(size == self.size, "鼠标移动期间游戏画面尺寸已变化");
        let gap = now.duration_since(self.last_tick);
        let duration = self.path.last().expect("validated pointer path").time;
        ensure!(gap <= MAX_TICK_GAP, "鼠标移动超时");
        // Never let repeated stalls prolong input indefinitely. Once at the
        // endpoint, the calling verification step has its own timeout.
        ensure!(
            self.elapsed >= duration
                || now.duration_since(self.started) <= duration * 2 + MAX_TICK_GAP,
            "画面更新过慢，已取消鼠标移动"
        );
        ensure!(
            cursor.0.abs_diff(self.expected.0) <= 1 && cursor.1.abs_diff(self.expected.1) <= 1,
            PlayerInput::Mouse
        );
        self.last_tick = now;
        self.elapsed = (self.elapsed + gap.min(MAX_ADVANCE)).min(duration);
        let target = self.position(self.elapsed);
        let changed = self.expected != target;
        self.expected = target;
        if changed && cursor != target {
            send(target.0, target.1)?;
            // SendInput success only means the event was queued. The
            // next UI tick must observe its effect before declaring arrival.
            return Ok(false);
        }
        Ok(self.elapsed == duration)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (u32, u32) = (400, 300);
    const FROM: (u32, u32) = (100, 50);
    const TO: (u32, u32) = (200, 50);

    fn no_move(_: u32, _: u32) -> Result<()> {
        panic!("unexpected movement");
    }

    #[test]
    fn delayed_render_does_not_skip_to_target_or_replay_stale_samples() -> Result<()> {
        let t = Instant::now();
        let size = (1600, 900);
        let end = (1100, 50);
        let mut p = Pointer::plan(&Profile::default(), FROM, size, end, t)?;
        let mut cursor = FROM;
        let mut now = t;
        let mut done = false;
        for i in 0..60 {
            let ms = if i == 17 { 180 } else { 16 };
            now += Duration::from_millis(ms);
            let prior = cursor;
            done = p.advance(now, size, cursor, |x, y| {
                cursor = (x, y);
                Ok(())
            })?;
            assert!((prior.0..=prior.0 + 67).contains(&cursor.0));
            if i == 17 {
                assert!(cursor.0 < 700, "clock fast-forwarded on a delayed frame");
            }
            if done {
                assert_eq!(cursor, prior, "arrival needs a separate cursor read");
                break;
            }
        }
        assert!(done);
        assert_eq!(cursor, end);
        assert!(p.advance(now, size, (1099, 51), no_move)?);
        let drift = p.advance(now, size, (1102, 50), no_move).unwrap_err();
        assert_eq!(drift.downcast_ref(), Some(&PlayerInput::Mouse));
        Ok(())
    }

    #[test]
    fn motion_is_interpolated_between_samples_even_on_fast_displays() -> Result<()> {
        let t = Instant::now();
        let p = Pointer::plan(&Profile::default(), FROM, SIZE, TO, t)?;
        let a = p.path[p.path.len() / 2];
        let b = p.path[p.path.len() / 2 + 1];
        let (x, _) = p.position((a.time + b.time) / 2);
        assert!(a.x < x as i32 && (x as i32) < b.x);
        assert_eq!(p.position(Duration::ZERO), FROM);
        assert_eq!(p.position(p.path.last().unwrap().time), TO);
        Ok(())
    }

    #[test]
    fn repeated_short_stalls_cannot_keep_a_gesture_alive() -> Result<()> {
        let t = Instant::now();
        let mut p = Pointer::plan(&Profile::default(), FROM, SIZE, TO, t)?;
        let mut cursor = FROM;
        for ms in [200, 400, 600] {
            assert!(
                !p.advance(t + Duration::from_millis(ms), SIZE, cursor, |x, y| {
                    cursor = (x, y);
                    Ok(())
                })?
            );
        }
        assert!(
            p.advance(t + Duration::from_millis(800), SIZE, cursor, no_move)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn rejects_drift_resizing_and_stalls_before_emission() -> Result<()> {
        let t = Instant::now();
        for (ms, size, cursor) in [
            (16, SIZE, (102, 50)),
            (90, (401, 300), FROM),
            (251, SIZE, FROM),
        ] {
            let mut p = Pointer::plan(&Profile::default(), FROM, SIZE, TO, t)?;
            assert!(
                p.advance(t + Duration::from_millis(ms), size, cursor, no_move)
                    .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn preflights_the_whole_curve_and_stationary_targets_need_no_move() -> Result<()> {
        let t = Instant::now();
        let profile = Profile::default();
        assert!(Pointer::plan(&profile, (0, 0), SIZE, (0, 100), t).is_err());
        assert!(Pointer::plan(&profile, FROM, SIZE, (400, 200), t).is_err());
        assert!(Pointer::plan(&profile, FROM, SIZE, (u32::MAX, 0), t).is_err());
        let mut p = Pointer::plan(&profile, FROM, SIZE, FROM, t)?;
        assert!(p.advance(t, SIZE, FROM, no_move)?);
        Ok(())
    }
}
