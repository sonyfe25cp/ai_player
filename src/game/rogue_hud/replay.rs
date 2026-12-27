use super::{CalibratedSlot, Engine, Evidence, Kind, Proposal, Receipt, SIZE, Slot};
use crate::game::combat_timing::Timing;
use anyhow::{Context, Result, ensure};
use image::{ImageFormat, ImageReader, Limits, RgbaImage, imageops};
use serde::{Deserialize, Serialize};
use std::{fs, io::Cursor, path::Path, time::Instant};

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Judge {
    #[default]
    Unlabelled,
    Hold,
    Builder,
    Finisher,
}

impl Judge {
    fn kind(self) -> Option<Kind> {
        match self {
            Self::Builder => Some(Kind::Builder),
            Self::Finisher => Some(Kind::Finisher),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Score {
    frames: usize,
    judged_proposals: usize,
    wrong_proposals: usize,
    hold_frames: usize,
    proposals_on_hold: usize,
    eligible_windows: usize,
    missed_windows: usize,
    scored_windows: usize,
    eligible: Option<(Kind, u64, bool)>,
    decision_us: Vec<u64>,
    proposal_age_ms: Vec<u64>,
    reaction_ms: Vec<u64>,
    proposals: Vec<Proposal>,
}

#[derive(Serialize)]
pub struct Report {
    pub(super) frames: usize,
    pub(super) judged_proposals: usize,
    pub(super) wrong_proposals: usize,
    pub(super) hold_frames: usize,
    pub(super) proposals_on_hold: usize,
    pub(super) eligible_windows: usize,
    scored_windows: usize,
    missed_windows: usize,
    censored_windows: usize,
    missed_window_rate: Option<f64>,
    wrong_proposal_rate: Option<f64>,
    false_positive_frame_rate: Option<f64>,
    decision_cpu_us: PercentilesUs,
    proposal_capture_age_ms: Timing,
    eligible_to_proposal_ms: Timing,
    proposals: Vec<Proposal>,
    observed_casts: Vec<ObservedCast>,
    observed_cast_interval_ms: Timing,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ObservedCast {
    ms: u64,
    kind: Kind,
}

#[derive(Serialize)]
struct PercentilesUs {
    count: usize,
    p50: Option<u64>,
    p95: Option<u64>,
}

impl Score {
    pub(super) fn observe(
        &mut self,
        judge: Judge,
        captured: u64,
        delivered: u64,
        elapsed_us: u64,
        proposal: Option<Proposal>,
    ) {
        self.frames += 1;
        self.decision_us.push(elapsed_us);
        let expected = judge.kind();
        if expected != self.eligible.map(|(kind, ..)| kind) {
            if let Some((_, _, matched)) = self.eligible.take()
                && (matched || judge != Judge::Unlabelled)
            {
                self.scored_windows += 1;
                self.missed_windows += usize::from(!matched);
            }
            self.eligible = expected.map(|kind| {
                self.eligible_windows += 1;
                (kind, captured, false)
            });
        }
        if judge == Judge::Hold {
            self.hold_frames += 1;
        }
        if let Some(proposal) = proposal {
            self.proposal_age_ms.push(delivered - captured);
            self.proposals.push(proposal);
            if judge != Judge::Unlabelled {
                self.judged_proposals += 1;
                self.wrong_proposals += usize::from(expected != Some(proposal.kind));
                self.proposals_on_hold += usize::from(judge == Judge::Hold);
            }
            if let Some((kind, from, matched)) = &mut self.eligible
                && *kind == proposal.kind
                && !*matched
            {
                self.reaction_ms.push(delivered - *from);
                *matched = true;
            }
        }
    }

    pub(super) fn finish(mut self) -> Report {
        if self.eligible.is_some_and(|(_, _, matched)| matched) {
            self.scored_windows += 1;
        }
        let cpu = Timing::measure(self.decision_us);
        let rate = |wrong, count| (count > 0).then(|| wrong as f64 / count as f64);
        Report {
            frames: self.frames,
            judged_proposals: self.judged_proposals,
            wrong_proposals: self.wrong_proposals,
            hold_frames: self.hold_frames,
            proposals_on_hold: self.proposals_on_hold,
            eligible_windows: self.eligible_windows,
            scored_windows: self.scored_windows,
            missed_windows: self.missed_windows,
            censored_windows: self.eligible_windows - self.scored_windows,
            missed_window_rate: rate(self.missed_windows, self.scored_windows),
            wrong_proposal_rate: rate(self.wrong_proposals, self.judged_proposals),
            false_positive_frame_rate: rate(self.proposals_on_hold, self.hold_frames),
            decision_cpu_us: PercentilesUs {
                count: cpu.count,
                p50: cpu.p50_ms,
                p95: cpu.p95_ms,
            },
            proposal_capture_age_ms: Timing::measure(self.proposal_age_ms),
            eligible_to_proposal_ms: Timing::measure(self.reaction_ms),
            proposals: self.proposals,
            observed_casts: Vec::new(),
            observed_cast_interval_ms: Timing::default(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Calibration {
    config: Slot,
    ready: String,
    blocked: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    file: String,
    seq: u64,
    captured_ms: u64,
    delivered_ms: u64,
    evidence: Evidence,
    receipt: Option<Receipt>,
    observed_cast: Option<ObservedCast>,
    #[serde(default)]
    judge: Judge,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    target: u32,
    #[serde(default)]
    recording: bool,
    builder: Calibration,
    finisher: Option<Calibration>,
    frames: Vec<Frame>,
}

fn load_frame(root: &Path, file: &str) -> Result<RgbaImage> {
    ensure!(
        file.len() <= 128
            && file.ends_with(".jpg")
            && !file.starts_with('.')
            && file
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)),
        "帧文件需要同目录中的简单 .jpg 文件名"
    );
    let path = root.join(file);
    let meta = fs::symlink_metadata(&path).with_context(|| format!("无法读取帧 {file}"))?;
    ensure!(
        meta.is_file() && meta.len() <= 4 * 1024 * 1024,
        "帧需要是普通 JPEG 文件且不超过 4 MiB"
    );
    use std::io::Read;
    let mut encoded = Vec::new();
    fs::File::open(&path)?
        .take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut encoded)?;
    ensure!(encoded.len() <= 4 * 1024 * 1024, "帧超过 4 MiB");
    let mut reader = ImageReader::with_format(Cursor::new(encoded), ImageFormat::Jpeg);
    let mut limits = Limits::default();
    limits.max_image_width = Some(SIZE.0);
    limits.max_image_height = Some(SIZE.1);
    limits.max_alloc = Some(32 * 1024 * 1024);
    reader.limits(limits);
    let pixels = reader.decode()?.into_rgba8();
    match pixels.dimensions() {
        SIZE => Ok(pixels),
        (1920, 1080) => {
            let mut full = RgbaImage::new(SIZE.0, SIZE.1);
            imageops::replace(&mut full, &pixels, 1, 31);
            Ok(full)
        }
        _ => anyhow::bail!("需要 1922×1112 原始窗口帧或 1920×1080 原始客户区帧"),
    }
}

fn calibrate(root: &Path, spec: Calibration) -> Result<CalibratedSlot> {
    CalibratedSlot::new(
        spec.config,
        &load_frame(root, &spec.ready)?,
        &load_frame(root, &spec.blocked)?,
    )
}

pub fn run(input: &str, root: &Path) -> Result<Report> {
    ensure!(input.len() <= 1024 * 1024, "回放清单超过 1 MiB");
    let manifest: Manifest = serde_json::from_str(input)?;
    ensure!(
        (1..=2_000).contains(&manifest.frames.len()),
        "需要 1 到 2000 个回放帧"
    );
    let mut engine = Engine::new(
        manifest.target,
        calibrate(root, manifest.builder)?,
        manifest
            .finisher
            .map(|slot| calibrate(root, slot))
            .transpose()?,
    )?;
    if manifest.recording {
        engine = engine.for_recording();
    }
    let mut score = Score::default();
    let mut observed_casts = Vec::<ObservedCast>::new();
    let mut previous = None;
    let mut cached = None;
    for row in manifest.frames {
        ensure!(
            row.seq > 0
                && row.delivered_ms >= row.captured_ms
                && previous.is_none_or(|(seq, captured, delivered)| row.seq > seq
                    && row.captured_ms > captured
                    && row.delivered_ms >= delivered),
            "帧序号和时钟必须按采集顺序递增"
        );
        if let Some(cast) = row.observed_cast {
            ensure!(
                manifest.recording
                    && cast.ms <= row.captured_ms
                    && previous.is_none_or(|(_, captured, _)| cast.ms > captured),
                "人工出手标注应放在录制模式中首次包含该出手的帧"
            );
            observed_casts.push(cast);
        }
        ensure!(
            !manifest.recording || row.receipt.is_none(),
            "录像的人工出手不是提案回执"
        );
        previous = Some((row.seq, row.captured_ms, row.delivered_ms));
        if cached.as_ref().is_none_or(|(name, _)| name != &row.file) {
            cached = Some((row.file.clone(), load_frame(root, &row.file)?));
        }
        let pixels = &cached.as_ref().context("缺少回放帧")?.1;
        let start = Instant::now();
        let proposal = engine.step(
            row.seq,
            row.captured_ms,
            row.delivered_ms,
            row.evidence,
            pixels,
            row.receipt,
        );
        score.observe(
            row.judge,
            row.captured_ms,
            row.delivered_ms,
            start.elapsed().as_micros() as u64,
            proposal,
        );
    }
    let mut report = score.finish();
    report.observed_cast_interval_ms = Timing::measure(
        observed_casts
            .windows(2)
            .map(|pair| pair[1].ms - pair[0].ms)
            .collect(),
    );
    report.observed_casts = observed_casts;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn misses_require_a_closed_labelled_window() {
        let mut score = Score::default();
        score.observe(Judge::Builder, 0, 12, 0, None);
        score.observe(Judge::Hold, 75, 87, 0, None);
        score.observe(Judge::Builder, 150, 162, 0, None);
        score.observe(Judge::Unlabelled, 225, 237, 0, None);
        score.observe(Judge::Finisher, 300, 312, 0, None);
        let report = score.finish();
        assert_eq!(report.scored_windows, 1);
        assert_eq!(report.missed_windows, 1);
        assert_eq!(report.censored_windows, 2);
        assert_eq!(report.missed_window_rate, Some(1.0));
    }
}
