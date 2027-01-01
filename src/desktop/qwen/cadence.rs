//! The codec writes bursts of PCM. Pipe reads can split a burst anywhere,
//! including in the middle of a syllable. Only play across those boundaries
//! when synthesis has enough headroom to keep up with the output device.
mod tempo;
use super::audio;
use anyhow::{Result, ensure};
use std::{
    sync::{atomic::AtomicBool, mpsc::Receiver},
    time::{Duration, Instant},
};

const RATE: usize = 24_000;
const SAMPLES_PER_MS: usize = RATE / 1000;
const CHUNK: usize = 320 * SAMPLES_PER_MS;
const PAUSE: usize = 160 * SAMPLES_PER_MS;
const MAX_PAUSE: usize = 320 * SAMPLES_PER_MS;
const SHORT_REPLY_BUDGET: Duration = Duration::from_millis(2250);

#[derive(Default, PartialEq)]
enum Mode {
    #[default]
    Priming,
    Streaming,
    Phrases,
}

#[derive(Default)]
struct Buffer {
    mode: Mode,
    samples: usize,
    first_chunk: Option<Instant>,
    pcm: Vec<u8>,
    quiet: usize,
    // A pause may arrive before we know whether streaming is fast enough.
    boundary: Option<usize>,
    syllables: Option<usize>,
}

impl Buffer {
    fn next(
        &mut self,
        packets: &Receiver<Vec<u8>>,
        cancel: &AtomicBool,
        poll: &mut dyn FnMut() -> Result<bool>,
    ) -> Result<Option<Vec<u8>>> {
        loop {
            let packet = audio::receive(packets, cancel, || {
                if poll()? {
                    // Load rose after startup. Resume at phrase granularity
                    // instead of repeatedly restarting on tiny pipe reads.
                    self.mode = Mode::Phrases;
                }
                Ok(())
            })?;
            let Some(packet) = packet else {
                return Ok(self.finish());
            };
            if let Some(pcm) = self.push(&packet, Instant::now())? {
                return Ok(Some(pcm));
            }
        }
    }

    fn push(&mut self, data: &[u8], now: Instant) -> Result<Option<Vec<u8>>> {
        ensure!(
            !data.is_empty() && data.len().is_multiple_of(2),
            "千问语音数据不完整"
        );
        self.samples += data.len() / 2;
        ensure!(self.samples <= 180 * RATE, "千问语音过长");
        if self.mode == Mode::Priming && self.samples >= CHUNK {
            // Ignore model loading and prefill. Allow some scheduling jitter:
            // the next 640 ms of audio should take at most 500 ms to arrive.
            let first = *self.first_chunk.get_or_insert(now);
            if self.samples >= 3 * CHUNK {
                let elapsed = now.duration_since(first);
                self.mode = if elapsed <= Duration::from_millis(500) {
                    // Don't spend the startup budget when the reply is
                    // unlikely to finish in time. Stream it immediately.
                    if let Some(n) = self.syllables {
                        let measured = (2 * CHUNK) as f32 / RATE as f32;
                        let estimate = elapsed.mul_f32(n as f32 / (tempo::TARGET_CPS * measured));
                        if estimate > SHORT_REPLY_BUDGET {
                            self.syllables = None;
                        }
                    }
                    Mode::Streaming
                } else {
                    Mode::Phrases
                };
            }
        }

        for sample in data.chunks_exact(2) {
            // Only shorten sustained near-silence below -54 dBFS. Never
            // resample voiced audio or discard quiet individual consonants.
            if i16::from_le_bytes([sample[0], sample[1]]).unsigned_abs() < 64 {
                self.quiet += 1;
                if self.quiet > MAX_PAUSE {
                    continue;
                }
            } else {
                self.quiet = 0;
            }
            self.pcm.extend_from_slice(sample);
            if self.quiet == PAUSE && self.pcm.len() / 2 >= 2 * CHUNK {
                self.boundary = Some(self.pcm.len());
            }
        }
        // Allow a short reply to finish so its actual speed is known. Never
        // apply a whole-sentence correction to just the tail of a stream.
        if let Some(n) = self.syllables {
            if self.mode == Mode::Streaming
                && self
                    .first_chunk
                    .is_some_and(|at| now.duration_since(at) < SHORT_REPLY_BUDGET)
            {
                return Ok(None);
            }
            if self.mode == Mode::Phrases && n <= 16 && self.samples < 4 * RATE {
                return Ok(None);
            }
        }
        let ready = match self.mode {
            Mode::Streaming => self.take(),
            Mode::Phrases if let Some(end) = self.boundary.take() => {
                let tail = self.pcm.split_off(end);
                Some(std::mem::replace(&mut self.pcm, tail))
            }
            _ => None,
        };
        if ready.is_some() {
            self.syllables = None;
        }
        Ok(ready)
    }

    fn finish(&mut self) -> Option<Vec<u8>> {
        let pcm = self.take()?;
        match self.syllables.take() {
            Some(n) => Some(tempo::adjust(pcm, n)),
            None => Some(pcm),
        }
    }

    fn take(&mut self) -> Option<Vec<u8>> {
        self.boundary = None;
        (!self.pcm.is_empty()).then(|| std::mem::take(&mut self.pcm))
    }
}

pub(super) fn play(
    packets: Receiver<Vec<u8>>,
    text: &str,
    locale: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    let mut buffer = Buffer {
        syllables: tempo::syllables(text, locale),
        ..Buffer::default()
    };
    audio::play(
        |poll| buffer.next(&packets, cancel, poll),
        RATE as u32,
        cancel,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{atomic::Ordering, mpsc};

    fn voiced(n: usize) -> Vec<u8> {
        (-300_i16).to_le_bytes().repeat(n)
    }

    #[test]
    fn fast_synthesis_starts_early_even_after_slow_warmup() -> Result<()> {
        let mut b = Buffer::default();
        let start = Instant::now();
        let ready = start + Duration::from_secs(5);
        assert!(b.push(&voiced(1), start)?.is_none());
        assert!(b.push(&voiced(CHUNK - 1), ready)?.is_none());
        assert!(
            b.push(&voiced(CHUNK), ready + Duration::from_millis(100))?
                .is_none()
        );
        let now = ready + Duration::from_millis(200);
        assert_eq!(b.push(&voiced(CHUNK), now)?, Some(voiced(3 * CHUNK)));
        assert_eq!(b.push(&voiced(80), now)?, Some(voiced(80)));
        assert!(b.take().is_none());
        Ok(())
    }

    #[test]
    fn slow_synthesis_splits_at_a_pause_and_preserves_both_sides() -> Result<()> {
        let mut b = Buffer::default();
        let start = Instant::now();
        let later = start + Duration::from_secs(2);
        assert!(b.push(&voiced(CHUNK), start)?.is_none());
        assert!(b.push(&voiced(2 * CHUNK), later)?.is_none());
        assert!(b.push(&vec![0; 2 * (PAUSE - 1)], later)?.is_none());
        let packet = [vec![0; 2], voiced(70)].concat();
        let expected = [voiced(3 * CHUNK), vec![0; PAUSE * 2]].concat();
        assert_eq!(b.push(&packet, later)?, Some(expected));
        assert_eq!(b.take(), Some(voiced(70)));
        Ok(())
    }

    #[test]
    fn a_streamed_answer_never_corrects_just_the_tail() -> Result<()> {
        let mut b = Buffer {
            syllables: Some(32),
            ..Buffer::default()
        };
        let start = Instant::now();
        assert!(b.push(&voiced(CHUNK), start)?.is_none());
        let time = start + Duration::from_millis(400);
        assert_eq!(b.push(&voiced(2 * CHUNK), time)?, Some(voiced(3 * CHUNK)));
        assert!(b.syllables.is_none());
        assert_eq!(b.push(&voiced(200), time)?, Some(voiced(200)));
        assert!(b.finish().is_none());
        Ok(())
    }

    #[test]
    fn a_pause_during_priming_survives_the_switch_to_phrases() -> Result<()> {
        let mut b = Buffer::default();
        let start = Instant::now();
        let first = voiced(2 * CHUNK);
        let pause = vec![0; 2 * PAUSE];
        assert!(b.push(&first, start)?.is_none());
        assert!(b.push(&pause, start)?.is_none());
        let rest = voiced(CHUNK - PAUSE);
        assert_eq!(
            b.push(&rest, start + Duration::from_secs(1))?,
            Some([first, pause].concat())
        );
        assert_eq!(b.take(), Some(rest));
        Ok(())
    }

    #[test]
    fn only_sustained_silence_is_shortened_across_pipe_reads() -> Result<()> {
        let mut b = Buffer::default();
        let mut input = voiced(400);
        input.extend([0; 600]);
        input.extend(voiced(300));
        let expected = [input.clone(), vec![0; 2 * MAX_PAUSE], voiced(100)].concat();
        input.extend(vec![0; 2 * RATE]);
        input.extend(voiced(100));
        let mut out = Vec::new();
        for chunk in input.chunks(538) {
            out.extend(b.push(chunk, Instant::now())?.unwrap_or_default());
        }
        out.extend(b.take().unwrap_or_default());
        assert_eq!(out, expected);
        Ok(())
    }

    #[test]
    fn underrun_rebuffers_until_eof_and_cancellation_interrupts_priming() -> Result<()> {
        let cancel = AtomicBool::new(false);
        let (tx, rx) = mpsc::channel();
        let mut b = Buffer::default();
        tx.send(voiced(3 * CHUNK))?;
        assert_eq!(
            b.next(&rx, &cancel, &mut || Ok(false))?,
            Some(voiced(3 * CHUNK))
        );
        let mut sender = Some(tx);
        let tail = b.next(&rx, &cancel, &mut || {
            let tx = sender.take().unwrap();
            tx.send(voiced(100))?;
            tx.send(voiced(200))?;
            Ok(true)
        })?;
        assert_eq!(tail, Some(voiced(300)));
        let (tx, rx) = mpsc::channel();
        tx.send(voiced(123))?;
        let err = Buffer::default()
            .next(&rx, &cancel, &mut || {
                cancel.store(true, Ordering::Relaxed);
                Ok(false)
            })
            .unwrap_err();
        assert!(err.to_string().contains("取消"));
        Ok(())
    }
}
