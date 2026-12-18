//! Corroborate a model-selected title and button against fresh local OCR.
//! No quest catalog, NPC binding or objective counters are used here.
use super::capture::{DialogAction, Snapshot};
use anyhow::{Result, bail, ensure};
use azeroth_companion::assistant::pilot::DialogButton;
use std::time::{Duration, Instant};

type Pixel = (u32, u32);

pub(super) struct DialogCheck {
    title: String,
    button: DialogButton,
    started: Instant,
    first: Option<(Instant, Pixel)>,
}

fn near(a: Pixel, b: Pixel) -> bool {
    a.0.abs_diff(b.0) <= 5 && a.1.abs_diff(b.1) <= 5
}

impl DialogCheck {
    pub fn new(title: String, button: DialogButton, started: Instant) -> Self {
        Self {
            title,
            button,
            started,
            first: None,
        }
    }

    fn position(&self, action: Option<DialogAction>) -> Result<Option<Pixel>> {
        Ok(match (self.button, action) {
            (_, Some(DialogAction::ChooseReward)) => bail!("需要玩家自行选择任务奖励"),
            (DialogButton::Quest, Some(DialogAction::Quest(x, y)))
            | (DialogButton::Continue, Some(DialogAction::Continue(x, y)))
            | (DialogButton::Accept, Some(DialogAction::Accept(x, y)))
            | (DialogButton::Complete, Some(DialogAction::Complete(x, y))) => Some((x, y)),
            _ => None,
        })
    }

    fn sample(&self, frame: &Snapshot, size: Pixel) -> Result<Option<Pixel>> {
        ensure!(frame.frame_size == size, "任务面板尺寸已变化");
        self.position(
            frame
                .dialog
                .as_ref()
                .and_then(|panel| panel.action(&self.title)),
        )
    }

    pub fn observe(
        &mut self,
        frame: Option<&Snapshot>,
        size: Pixel,
        now: Instant,
    ) -> Result<Option<Pixel>> {
        ensure!(
            now.duration_since(self.started) < Duration::from_secs(9),
            "未能在任务面板核对「{}」和对应按钮",
            self.title
        );
        let Some(frame) = frame.filter(|f| {
            f.time > self.started && now.duration_since(f.time) < Duration::from_secs(2)
        }) else {
            self.first = None;
            return Ok(None);
        };
        Ok(self.confirm(frame.time, self.sample(frame, size)?))
    }

    fn confirm(&mut self, time: Instant, point: Option<Pixel>) -> Option<Pixel> {
        let Some(point) = point else {
            self.first = None;
            return None;
        };
        if let Some((start, origin)) = self.first {
            let delta = time.saturating_duration_since(start);
            if near(origin, point) && delta < Duration::from_secs(3) {
                return (delta >= Duration::from_millis(350)).then_some(point);
            }
        }
        self.first = Some((time, point));
        None
    }

    pub fn verify(&self, frame: &Snapshot, size: Pixel, destination: Pixel) -> Result<()> {
        ensure!(
            frame.time.elapsed() < Duration::from_secs(2)
                && self
                    .sample(frame, size)?
                    .is_some_and(|point| near(point, destination)),
            "任务标题、按钮或位置已变化，未点击"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requested_button_must_match_and_rewards_block_clicks() {
        let check = DialogCheck::new(
            "未收录的委托".into(),
            DialogButton::Complete,
            Instant::now(),
        );
        assert_eq!(
            check
                .position(Some(DialogAction::Complete(50, 20)))
                .unwrap(),
            Some((50, 20))
        );
        assert!(
            check
                .position(Some(DialogAction::Accept(50, 20)))
                .unwrap()
                .is_none()
        );
        assert!(check.position(Some(DialogAction::ChooseReward)).is_err());
        assert!(check.position(None).unwrap().is_none());
    }

    #[test]
    fn require_two_distinct_stable_readings_after_each_change() {
        let t = Instant::now();
        let mut check = DialogCheck::new("新目标".into(), DialogButton::Quest, t);
        let sample = |ms| t + Duration::from_millis(ms);
        let p = Some((40, 20));
        assert_eq!(check.confirm(t, p), None);
        assert_eq!(check.confirm(t, p), None);
        assert_eq!(check.confirm(sample(250), p), None);
        assert_eq!(check.confirm(sample(500), Some((40, 60))), None);
        assert_eq!(check.confirm(sample(900), None), None);
        assert_eq!(check.confirm(sample(1100), p), None);
        assert_eq!(check.confirm(sample(1550), p), p);
        assert_eq!(check.confirm(sample(5100), p), None);
    }
}
