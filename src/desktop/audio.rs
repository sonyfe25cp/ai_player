//! Shared WASAPI setup and interruptible playback of mono 16-bit PCM.
use anyhow::{Context, Result, bail, ensure};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::RPC_E_CHANGED_MODE,
    Media::Audio::{
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient, IAudioRenderClient, IMMDevice,
        IMMDeviceEnumerator, MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX, eMultimedia,
        eRender,
    },
    System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    },
};

pub(super) struct Apartment;

impl Apartment {
    pub(super) fn init() -> Result<Option<Self>> {
        let status = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if status == RPC_E_CHANGED_MODE {
            // The caller already owns an STA. Do not uninitialize its COM apartment.
            return Ok(None);
        }
        status.ok().context("无法初始化 Windows 音频组件")?;
        Ok(Some(Self))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

pub(super) fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .context("无法访问 Windows 音频设备列表")
}

pub(super) fn pcm_client(device: &IMMDevice, rate: u32) -> windows::core::Result<IAudioClient> {
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }?;
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 1,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: rate * 2,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            1_000_000, // 100 ms in 100 ns units
            0,
            &format,
            None,
        )?;
    }
    Ok(client)
}

pub(super) struct Running<'a>(pub(super) &'a IAudioClient);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let _ = unsafe { self.0.Stop() };
    }
}

pub(super) fn play_pcm(pcm: &[u8], rate: u32, cancel: &AtomicBool) -> Result<()> {
    let mut packet = Some(pcm);
    play(|| Ok(packet.take()), rate, cancel)
}

/// Each packet contains whole mono samples. Dropping all senders ends the stream.
pub(super) fn play_stream(
    packets: Receiver<Vec<u8>>,
    rate: u32,
    cancel: &AtomicBool,
) -> Result<()> {
    let receive = || {
        let start = Instant::now();
        loop {
            ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
            ensure!(
                start.elapsed() < Duration::from_secs(30),
                "等待语音数据超时"
            );
            match packets.recv_timeout(Duration::from_millis(20)) {
                Ok(packet) => return Ok(Some(packet)),
                Err(RecvTimeoutError::Disconnected) => return Ok(None),
                Err(RecvTimeoutError::Timeout) => continue,
            }
        }
    };
    play(receive, rate, cancel)
}

fn play<P: AsRef<[u8]>>(
    mut next: impl FnMut() -> Result<Option<P>>,
    rate: u32,
    cancel: &AtomicBool,
) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
    ensure!((8_000..=96_000).contains(&rate), "语音采样率异常");
    let mut remaining = 180 * rate as usize * 2;
    let mut read_packet = || -> Result<_> {
        let packet = next()?;
        if let Some(data) = &packet {
            let len = data.as_ref().len();
            ensure!(
                len != 0 && len.is_multiple_of(2) && len <= remaining,
                "语音长度异常"
            );
            remaining -= len;
        }
        Ok(packet)
    };
    let mut packet = read_packet()?;
    ensure!(packet.is_some(), "未收到可播放的语音");
    let mut offset = 0;
    let _apartment = Apartment::init()?;
    let device = unsafe { enumerator()?.GetDefaultAudioEndpoint(eRender, eMultimedia) }
        .context("未找到默认播放设备，请检查 Windows 声音设置")?;
    let client = pcm_client(&device, rate).context("无法打开默认播放设备，请检查声音设置")?;
    let output: IAudioRenderClient = unsafe { client.GetService() }.context("无法打开音频输出")?;
    let capacity = unsafe { client.GetBufferSize() }.context("无法获取音频缓冲区大小")?;
    ensure!(capacity > 0, "播放设备缓冲区为空");
    let mut running = None;
    let mut progress = Instant::now();
    loop {
        ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
        ensure!(
            progress.elapsed() < Duration::from_secs(3),
            "设备播放超时，请检查音频输出"
        );
        let queued = unsafe { client.GetCurrentPadding() }.context("播放设备已断开或不可用")?;
        if packet.is_none() && queued == 0 {
            return Ok(());
        }
        let pcm = packet.as_ref().map_or(&[][..], |p| &p.as_ref()[offset..]);
        let frames = capacity.saturating_sub(queued).min((pcm.len() / 2) as u32);
        if frames > 0 {
            let bytes = frames as usize * 2;
            let buffer = unsafe { output.GetBuffer(frames) }.context("无法写入播放设备")?;
            if buffer.is_null() {
                let _ = unsafe { output.ReleaseBuffer(0, 0) };
                bail!("播放设备返回了无效的音频缓冲区");
            }
            // WASAPI owns the packet until ReleaseBuffer. One frame is two bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(pcm.as_ptr(), buffer, bytes);
                output.ReleaseBuffer(frames, 0).context("音频输出失败")?;
            }
            if running.is_none() {
                ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
                unsafe { client.Start() }.context("无法开始播放，请检查默认播放设备")?;
                running = Some(Running(&client));
            }
            if bytes == pcm.len() {
                packet = read_packet()?;
                offset = 0;
            } else {
                offset += bytes;
            }
            // Time spent waiting on the producer isn't a device stall.
            progress = Instant::now();
        } else {
            thread::sleep(Duration::from_millis(10));
        }
    }
}

// WinRT emits RIFF chunks with a variable-length fmt header (often 18 bytes).
pub(super) fn wav_pcm(wav: &[u8]) -> Result<(&[u8], u32)> {
    ensure!(
        wav.len() >= 12 && wav.starts_with(b"RIFF") && &wav[8..12] == b"WAVE",
        "无效的 WAV 音频"
    );
    let mut chunks = &wav[12..];
    let mut rate = None;
    while chunks.len() >= 8 {
        let size = u32::from_le_bytes(chunks[4..8].try_into().unwrap()) as usize;
        let payload = &chunks[8..];
        ensure!(size <= payload.len(), "WAV 音频不完整");
        match &chunks[..4] {
            b"fmt " => {
                ensure!(
                    size >= 16 && payload[..4] == [1, 0, 1, 0] && payload[12..16] == [2, 0, 16, 0],
                    "仅支持 16 位单声道 PCM 音频"
                );
                rate = Some(u32::from_le_bytes(payload[4..8].try_into().unwrap()));
            }
            b"data" => return Ok((&payload[..size], rate.context("缺少 WAV 音频格式")?)),
            _ => {}
        }
        chunks = payload.get(size + size % 2..).context("WAV 音频不完整")?;
    }
    bail!("缺少 WAV 音频数据")
}

pub(super) fn play_wav(wav: &[u8], cancel: &AtomicBool) -> Result<()> {
    let (pcm, rate) = wav_pcm(wav)?;
    play_pcm(pcm, rate, cancel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn invalid_audio_is_rejected_before_opening_a_device() {
        let cancel = AtomicBool::new(false);
        assert!(play_pcm(&[], 24_000, &cancel).is_err());
        assert!(play_pcm(&[0], 24_000, &cancel).is_err());
        assert!(play_pcm(&[0; 2], 0, &cancel).is_err());
        assert!(play_wav(b"RIFF\x10\0\0\0WAVEfmt \xff\xff\xff\xff", &cancel).is_err());
        for packets in [vec![], vec![vec![]], vec![vec![0]]] {
            let (tx, rx) = mpsc::channel();
            for packet in packets {
                tx.send(packet).unwrap();
            }
            drop(tx);
            assert!(play_stream(rx, 24_000, &cancel).is_err());
        }
    }

    #[test]
    fn interrupt_while_waiting_for_first_packet() {
        let (_tx, rx) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(60));
                cancel.store(true, Ordering::Relaxed);
            });
            let start = Instant::now();
            let err = play_stream(rx, 24_000, &cancel).unwrap_err();
            assert!(err.to_string().contains("取消"));
            assert!(start.elapsed() < Duration::from_secs(1));
        });
    }

    #[test]
    fn reads_pcm_after_extended_format_and_padded_metadata() {
        let wav = b"RIFF\x34\0\0\0WAVEfmt \x12\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0\0\0JUNK\x01\0\0\0_\0data\x04\0\0\0\x01\0\x02\0";
        assert_eq!(wav_pcm(wav).unwrap(), (&[1, 0, 2, 0][..], 16_000));
        for end in 0..wav.len() {
            assert!(wav_pcm(&wav[..end]).is_err());
        }
    }

    #[test]
    #[ignore = "requires a Windows audio output device, sends silence only"]
    fn silent_playback_and_interrupt() -> Result<()> {
        let cancel = AtomicBool::new(false);
        for rate in [16_000, 24_000] {
            let start = Instant::now();
            play_pcm(&vec![0; rate as usize / 2], rate, &cancel)?;
            assert!(start.elapsed() >= Duration::from_millis(150));
        }
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(150));
                cancel.store(true, Ordering::Relaxed);
            });
            let start = Instant::now();
            let err = play_pcm(&vec![0; 4 * 48_000], 24_000, &cancel).unwrap_err();
            assert!(err.to_string().contains("取消"));
            assert!(start.elapsed() < Duration::from_secs(1));
        });
        Ok(())
    }

    #[test]
    #[ignore = "requires a Windows audio output device, sends silence only"]
    fn silent_stream_plays_before_eof_then_drains() -> Result<()> {
        let (tx, rx) = mpsc::sync_channel(0);
        let start = Instant::now();
        let producer = thread::spawn(move || {
            // Two half-second packets, with the second send blocked until the
            // first packet has been fed to the 100 ms output buffer.
            tx.send(vec![0; 24_000]).unwrap();
            tx.send(vec![0; 24_000]).unwrap();
            Instant::now()
        });
        play_stream(rx, 24_000, &AtomicBool::new(false))?;
        let eof = producer.join().unwrap();
        assert!(eof.duration_since(start) >= Duration::from_millis(200));
        assert!(eof.elapsed() >= Duration::from_millis(400));
        Ok(())
    }
}
