//! A single --stream-by-line process. Only one request can be in flight.
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Child, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

// Qwen's 12.5 Hz codec emits 1,920 mono PCM16 samples per frame at 24 kHz.
const FRAME_BYTES: usize = 1_920 * 2;
const MAX_BYTES: usize = 180 * 24_000 * 2;

enum Event {
    Audio(Vec<u8>),
    Total(usize),
    Closed,
}

pub(super) struct Process {
    child: Child,
    pipes: Option<(SyncSender<String>, Receiver<Event>)>,
    workers: Vec<JoinHandle<()>>,
}

impl Process {
    pub(super) fn spawn(speaker: &str, style: usize, cpu_only: bool) -> Result<Self> {
        let child = super::command(speaker, style, cpu_only)?
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("无法启动千问语音，请检查离线音色包")?;
        let (input, lines) = mpsc::sync_channel::<String>(1);
        let (tx, events) = mpsc::sync_channel(16);
        let mut process = Self {
            child,
            pipes: Some((input, events)),
            workers: Vec::new(),
        };
        let mut stdin = process.child.stdin.take().context("无法写入千问语音")?;
        let stdout = process.child.stdout.take().context("无法读取千问音频")?;
        let stderr = process.child.stderr.take().context("无法读取千问状态")?;
        // Never let a blocked Windows pipe prevent the owner from canceling.
        process.worker(&tx, move |_| {
            for line in lines {
                stdin.write_all(line.as_bytes())?;
                stdin.flush()?;
            }
            Ok(())
        })?;
        process.worker(&tx, move |tx| drain_audio(stdout, tx))?;
        process.worker(&tx, move |tx| drain_status(stderr, tx))?;
        Ok(process)
    }

    fn worker(
        &mut self,
        tx: &SyncSender<Event>,
        run: impl FnOnce(&SyncSender<Event>) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        let tx = tx.clone();
        self.workers.push(thread::Builder::new().spawn(move || {
            // Diagnostics can contain the prompt. Forward only frame counts.
            let _ = run(&tx);
            let _ = tx.send(Event::Closed);
        })?);
        Ok(())
    }

    pub(super) fn alive(&mut self) -> bool {
        self.pipes.is_some()
            && !self.workers.iter().any(JoinHandle::is_finished)
            && matches!(self.child.try_wait(), Ok(None))
    }

    pub(super) fn generate(
        &mut self,
        text: &str,
        cancel: &AtomicBool,
        emit: impl FnMut(Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        let result = (|| {
            ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
            let (input, events) = self.pipes.as_ref().context("千问语音已关闭")?;
            let mut line = text.replace(['\r', '\n', '\0'], " ");
            ensure!(!line.trim().is_empty(), "千问语音文本为空");
            line.push('\n');
            input
                .try_send(line)
                .map_err(|_| anyhow::anyhow!("千问语音无法接收文本"))?;
            receive(events, cancel, emit)
        })();
        if result.is_err() {
            // There is no CLI cancel command or resynchronization marker.
            self.stop();
        }
        result
    }

    pub(super) fn terminate(&mut self) {
        let _ = self.child.kill();
    }

    fn stop(&mut self) {
        // Drop both channels before joining: a reader can be blocked sending a
        // packet to a full queue, and the writer can be waiting for new text.
        if self.pipes.take().is_none() {
            return;
        }
        self.terminate();
        let _ = self.child.wait();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.stop();
    }
}

fn drain_audio(mut pipe: impl Read, tx: &SyncSender<Event>) -> Result<()> {
    let mut buf = [0; 8192];
    loop {
        let mut n = pipe.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        // Pipe reads can split a PCM16 sample or even the RIFF header.
        if !n.is_multiple_of(2) {
            pipe.read_exact(&mut buf[n..=n])?;
            n += 1;
        }
        tx.send(Event::Audio(buf[..n].to_vec()))?;
    }
}

fn drain_status(pipe: impl Read, tx: &SyncSender<Event>) -> Result<()> {
    let mut reader = BufReader::new(pipe);
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = (&mut reader).take(16_384).read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(());
        }
        ensure!(n < 16_384, "千问语音状态过长");
        let Some(total) = line.strip_prefix(b"[Perf] Total ") else {
            continue;
        };
        let frames = std::str::from_utf8(total)?
            .split_once('(')
            .and_then(|(_, data)| data.split_once(" frames,"))
            .context("千问语音帧数缺失")?
            .0
            .parse::<usize>()?;
        ensure!(
            (1..=MAX_BYTES / FRAME_BYTES).contains(&frames),
            "千问语音长度异常"
        );
        tx.send(Event::Total(frames * FRAME_BYTES))?;
    }
}

fn receive(
    events: &Receiver<Event>,
    cancel: &AtomicBool,
    mut emit: impl FnMut(Vec<u8>) -> Result<()>,
) -> Result<()> {
    // The first WAV header is written at startup, later headers on receipt
    // of the next line. Both RIFF sizes are placeholders. stderr and stdout
    // can arrive in either order, so require the final count AND all samples.
    let start = Instant::now();
    let mut header = [0; 44];
    let mut filled = 0;
    let mut received = 0;
    let mut expected = None;
    loop {
        ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
        ensure!(
            start.elapsed() < Duration::from_secs(180),
            "千问语音合成超时"
        );
        match events.recv_timeout(Duration::from_millis(20)) {
            Ok(Event::Audio(mut data)) => {
                if filled < header.len() {
                    let take = (header.len() - filled).min(data.len());
                    header[filled..filled + take].copy_from_slice(&data[..take]);
                    filled += take;
                    data.drain(..take);
                    if filled == header.len() {
                        ensure!(super::valid_header(&header), "千问音频格式错误");
                    }
                }
                if !data.is_empty() {
                    ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
                    received += data.len();
                    ensure!(
                        received <= expected.unwrap_or(MAX_BYTES),
                        "千问语音长度异常"
                    );
                    emit(data)?;
                }
            }
            Ok(Event::Total(bytes)) => {
                ensure!(expected.is_none() && received <= bytes, "千问语音帧数异常");
                expected = Some(bytes);
            }
            Err(RecvTimeoutError::Timeout) => continue,
            Ok(Event::Closed) | Err(RecvTimeoutError::Disconnected) => {
                bail!("千问语音进程中断，请检查显存和离线音色包")
            }
        }
        if expected == Some(received) {
            ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const HEADER: &[u8; 44] = b"RIFF\xff\xff\xff\x7fWAVEfmt \x10\0\0\0\x01\0\x01\0\xc0\x5d\0\0\x80\xbb\0\0\x02\0\x10\0data\xff\xff\xff\x7f";
    const DONE: &[u8] = b"[Pipeline] Generation done : 1 frames\r\n[Perf] Total 71.4 ms (1 frames, 17.34 ms/frame AR, audio 0.08 s, RTF 0.893)\r\n";

    #[test]
    #[ignore = "requires installed Qwen3-TTS, no playback"]
    fn installed_engine_streams_distinct_lines_and_stops_on_cancel() -> Result<()> {
        let mut child = Process::spawn("serena", 0, false)?;
        let cancel = AtomicBool::new(false);
        let mut previous = Vec::new();
        for text in ["你好。", "先看一下任务日志。", "你的等级是三十五级。"] {
            let mut pcm = Vec::new();
            child.generate(text, &cancel, |packet| {
                pcm.extend(packet);
                Ok(())
            })?;
            assert!(child.alive() && pcm.len() >= FRAME_BYTES);
            assert_ne!(pcm, previous);
            previous = pcm;
        }
        let result = child.generate("我们再看一看这条路怎么走。", &cancel, |_| {
            cancel.store(true, Ordering::Relaxed);
            Ok(())
        });
        assert!(result.is_err() && cancel.load(Ordering::Relaxed));
        assert!(!child.alive());
        Ok(())
    }

    #[test]
    fn consecutive_lines_accept_either_pipe_order_and_split_samples() -> Result<()> {
        let (tx, events) = mpsc::sync_channel(16);
        let cancel = AtomicBool::new(false);
        for value in [1u8, 2] {
            let mut wave = HEADER.to_vec();
            wave.extend([value; FRAME_BYTES]);
            if value == 1 {
                drain_status(DONE, &tx)?;
            }
            // Odd-sized reads split both the header and the first sample.
            drain_audio((&wave[..13]).chain(&wave[13..45]).chain(&wave[45..]), &tx)?;
            if value == 2 {
                drain_status(DONE, &tx)?;
            }
        }
        for value in [1u8, 2] {
            let mut pcm = Vec::new();
            receive(&events, &cancel, |bytes| {
                assert!(bytes.len().is_multiple_of(2));
                pcm.extend(bytes);
                Ok(())
            })?;
            assert_eq!(pcm, vec![value; FRAME_BYTES]);
        }
        Ok(())
    }

    #[test]
    fn rejects_bad_counts_truncated_output_and_cancellation() -> Result<()> {
        let (tx, events) = mpsc::sync_channel(4);
        for count in ["0", "2251", "bad"] {
            let line = format!("[Perf] Total 1 ms ({count} frames, ignored)\n");
            assert!(drain_status(line.as_bytes(), &tx).is_err());
        }
        let cancel = AtomicBool::new(true);
        assert!(receive(&events, &cancel, |_| Ok(())).is_err());
        cancel.store(false, Ordering::Relaxed);
        drain_status(DONE, &tx)?;
        drain_audio(&HEADER[..], &tx)?;
        tx.send(Event::Closed)?;
        assert!(receive(&events, &cancel, |_| Ok(())).is_err());
        Ok(())
    }
}
