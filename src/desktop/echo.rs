//! Align two independently packetized WASAPI streams for WebRTC AEC3.
//! Only the processed microphone signal is returned to the speech pipeline.
use anyhow::{Context, Result};
use sonora::{
    AudioProcessing, Config, StreamConfig,
    config::{EchoCanceller, EchoCanceller3Config},
};
use std::collections::VecDeque;

const FRAME: usize = 160; // AEC3 requires exactly 10 ms per call at 16 kHz.
const TICKS: u64 = 625; // WASAPI QPC positions are in 100 ns units.
const HISTORY: usize = 50 * FRAME;
const HOLD: usize = 5 * FRAME;

#[derive(Default)]
struct Timeline {
    start: u64,
    pcm: VecDeque<i16>,
}

impl Timeline {
    fn end(&self) -> u64 {
        self.start + self.pcm.len() as u64
    }

    fn append(&mut self, qpc: u64, pcm: &[i16], fallback: u64) {
        let next = self.end();
        let time = if qpc != 0 {
            qpc / TICKS
        } else if next == 0 || fallback > next + HOLD as u64 {
            // Some drivers never timestamp packets. Anchor to the other
            // stream, including when loopback resumes after a long silence.
            fallback
        } else {
            next
        };
        // Keep contiguous PCM through clock jitter. Re-anchor buffered
        // samples instead of dropping speech for a backwards clock step.
        if next == 0 || next.abs_diff(time) > (FRAME / 2) as u64 {
            self.start = time.saturating_sub(self.pcm.len() as u64);
        }
        self.pcm.extend(pcm);
        self.discard(self.pcm.len().saturating_sub(HISTORY));
    }

    fn discard(&mut self, n: usize) {
        self.pcm.drain(..n);
        self.start += n as u64;
    }

    fn frame(&mut self, time: u64) -> [i16; FRAME] {
        let skip = time.saturating_sub(self.start).min(self.pcm.len() as u64);
        self.discard(skip as usize);
        let mut data = [0; FRAME];
        let offset = self.start.saturating_sub(time).min(FRAME as u64) as usize;
        for (dest, &src) in data[offset..].iter_mut().zip(&self.pcm) {
            *dest = src;
        }
        data
    }
}

// AEC3 needs time to learn the room after every new utterance. While it
// converges, check for a delayed copy of the actual playback waveform.
// Neither a loud output device nor speech on both tracks implies an echo.
const STEP: usize = FRAME / 8;
const WINDOW: usize = 6 * STEP;
const SEARCH: usize = 30 * STEP;

struct Leakage {
    output: [f32; WINDOW + SEARCH],
    input: [f32; WINDOW],
}

impl Leakage {
    fn update(history: &mut [f32], frame: &[i16; FRAME]) {
        history.rotate_left(STEP);
        for (dst, samples) in history
            .last_chunk_mut::<STEP>()
            .unwrap()
            .iter_mut()
            .zip(frame.chunks_exact(8))
        {
            *dst = samples.iter().map(|&s| s as f32).sum::<f32>() / 8.;
        }
    }

    fn suppress(&mut self, render: &[i16; FRAME], mic: &[i16; FRAME], clean: &mut [i16; FRAME]) {
        Self::update(&mut self.output, render);
        Self::update(&mut self.input, mic);
        // Only search on audible residuals. Compare 60 ms of audio at 2 kHz
        // across 300 ms of device delays, regardless of volume or polarity.
        let power = |x: &[f32]| x.iter().map(|s| s * s).sum::<f32>();
        if clean.iter().map(|&s| (s as f32).powi(2)).sum::<f32>() < (FRAME * 40 * 40) as f32 {
            return;
        }
        let input = power(&self.input);
        let mut output = power(&self.output[..WINDOW]);
        for (i, window) in self.output.windows(WINDOW).enumerate() {
            if i > 0 {
                output += window[WINDOW - 1].powi(2) - self.output[i - 1].powi(2);
            }
            if output < (WINDOW * 16 * 16) as f32 {
                continue;
            }
            let dot = window
                .iter()
                .zip(&self.input)
                .map(|(x, y)| x * y)
                .sum::<f32>();
            if dot * dot > 0.88 * 0.88 * input * output {
                clean.fill(0);
                return;
            }
        }
    }
}

pub(super) struct Echo {
    processor: AudioProcessing,
    leakage: Leakage,
    playback: Timeline,
    mic: Timeline,
    active: bool,
    signal_frames: usize,
}

impl Echo {
    pub(super) fn new() -> Self {
        let stream = StreamConfig::new(16_000, 1);
        // Listening starts a fresh filter for each question. Assuming unity
        // speaker-to-mic gain until the filter converges clips the player's
        // first words over a video. Leakage still catches direct digital mixes.
        let mut tuning = EchoCanceller3Config::default();
        tuning.ep_strength.default_gain = 0.5;
        let processor = AudioProcessing::builder()
            .echo_canceller3_config(tuning)
            .config(Config {
                echo_canceller: Some(EchoCanceller::default()),
                ..Default::default()
            })
            .capture_config(stream)
            .render_config(stream)
            .build();
        Self {
            processor,
            leakage: Leakage {
                output: [0.; WINDOW + SEARCH],
                input: [0.; WINDOW],
            },
            playback: Timeline::default(),
            mic: Timeline::default(),
            active: false,
            signal_frames: 0,
        }
    }

    pub(super) fn render(&mut self, qpc: u64, pcm: &[i16]) {
        // Unlike a microphone, an idle loopback stream may skip seconds.
        // Keep the intervening silence, never slide old audio into that gap.
        let next = self.playback.end();
        let start = if qpc == 0 {
            self.mic.end()
        } else {
            qpc / TICKS
        };
        let gap = start.saturating_sub(next) as usize;
        if next != 0 && gap > if qpc == 0 { HOLD } else { FRAME / 2 } {
            if gap < HISTORY {
                self.playback.pcm.resize(self.playback.pcm.len() + gap, 0);
            } else {
                self.playback = Timeline::default();
            }
        }
        self.playback.append(qpc, pcm, self.mic.end());
    }

    pub(super) fn has_signal(&self) -> bool {
        self.signal_frames > 0
    }

    pub(super) fn capture(
        &mut self,
        qpc: u64,
        pcm: &[i16],
        push: &mut dyn FnMut(&[i16]) -> bool,
    ) -> Result<bool> {
        self.mic.append(
            qpc,
            pcm,
            self.playback.end().saturating_sub(pcm.len() as u64),
        );
        // Let the output device deliver its packets first. Feed one reference
        // frame just ahead of each mic frame so even a direct mix is causal.
        // The adaptive filter estimates the acoustic delay and room response.
        while self.mic.pcm.len() >= FRAME + HOLD {
            let time = self.mic.start;
            let render = self.playback.frame(time + FRAME as u64);
            let mic = self.mic.frame(time);
            self.mic.discard(FRAME);
            let level = render.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
            self.active |= level > 4;
            self.signal_frames = if level > 32 {
                75
            } else {
                self.signal_frames.saturating_sub(1)
            };
            let mut clean = [0; FRAME];
            if self.active {
                self.processor
                    .process_render_i16(&render, &mut [0; FRAME])
                    .context("处理播放参考音频失败")?;
                self.processor
                    .process_capture_i16(&mic, &mut clean)
                    .context("麦克风回声消除失败")?;
                self.leakage.suppress(&render, &mic, &mut clean);
            }
            if !push(if self.active { &clean } else { &mic }) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microphone_clock_jitter_cannot_discard_speech() -> Result<()> {
        let mut echo = Echo::new();
        let mut received = vec![];
        for i in 0..100 {
            let time = 10_000_000 + i * 100_000 + if i % 2 == 0 { 40_000 } else { 0 };
            echo.capture(time, &[i as i16; FRAME], &mut |samples| {
                received.extend_from_slice(samples);
                true
            })?;
        }
        assert_eq!(received.len(), 100 * FRAME - HOLD);
        assert!(
            received
                .iter()
                .enumerate()
                .all(|(n, &s)| s == (n / FRAME) as i16)
        );
        Ok(())
    }

    #[test]
    fn missing_timestamps_and_paused_playback_realign_to_the_live_stream() -> Result<()> {
        for (mic_clock, output_clock) in
            [(true, false), (false, true), (false, false), (true, true)]
        {
            let mut echo = Echo::new();
            for i in 0..180 {
                let time = 10_000_000 + i * 100_000;
                if !(30..150).contains(&i) {
                    echo.render(if output_clock { time } else { 0 }, &[500; FRAME]);
                }
                echo.capture(if mic_clock { time } else { 0 }, &[0; FRAME], &mut |_| true)?;
                if matches!(i, 20 | 130 | 175) {
                    assert_eq!(
                        echo.has_signal(),
                        i != 130,
                        "frame {i}, mic {mic_clock}, render {output_clock}"
                    );
                }
            }
        }
        Ok(())
    }
}
