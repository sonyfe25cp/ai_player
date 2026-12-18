//! Advance a planned path on UI ticks. Arrival requires a fresh cursor reading;
//! the caller separately verifies the dialog before it can request a click.
use super::{
    game_input::{Action, GameWindow},
    motion::{Point, Profile},
};
use anyhow::{Result, ensure};
use std::time::{Duration, Instant};

const MAX_TICK_GAP: Duration = Duration::from_millis(250);

pub(super) struct Pointer {
    size: (u32, u32),
    started: Instant,
    last_tick: Instant,
    path: Vec<Point>,
    index: usize,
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
            index: 0,
        })
    }

    pub fn destination(&self) -> (u32, u32) {
        let last = self.path.last().expect("validated pointer path");
        (last.x as u32, last.y as u32)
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
        ensure!(
            now.duration_since(self.last_tick) <= MAX_TICK_GAP,
            "鼠标移动超时"
        );
        let prior = self.path[self.index];
        ensure!(
            cursor.0.abs_diff(prior.x as u32) <= 1 && cursor.1.abs_diff(prior.y as u32) <= 1,
            "检测到玩家移动鼠标，已停止操作"
        );
        self.last_tick = now;
        let elapsed = now.duration_since(self.started);
        let due = self.path.partition_point(|p| p.time <= elapsed) - 1;
        if due > self.index {
            let point = self.path[due];
            let target = (point.x as u32, point.y as u32);
            if cursor != target {
                send(target.0, target.1)?;
                self.index = due;
                // SendInput success only means the event was queued. The
                // next UI tick must observe its effect before declaring arrival.
                return Ok(false);
            }
            self.index = due;
        }
        Ok(self.index + 1 == self.path.len())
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
    fn follows_one_clock_skips_overdue_samples_and_rechecks_arrival() -> Result<()> {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut p = Pointer::plan(&Profile::default(), FROM, SIZE, TO, t)?;
        assert_eq!(p.destination(), TO);
        assert!(!p.advance(at(1), SIZE, FROM, no_move)?);
        let mut moves = Vec::new();
        let mut record = |x, y| {
            moves.push((x, y));
            Ok(())
        };
        assert!(!p.advance(at(90), SIZE, FROM, &mut record)?);
        assert!(!p.advance(at(91), SIZE, (150, 59), no_move)?);
        assert!(!p.advance(at(180), SIZE, (150, 59), &mut record)?);
        assert_eq!(moves, [(150, 59), TO]);
        assert!(p.advance(at(190), SIZE, (199, 51), no_move)?);
        assert!(p.advance(at(210), SIZE, TO, no_move)?);
        assert!(p.advance(at(220), SIZE, (202, 50), no_move).is_err());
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
