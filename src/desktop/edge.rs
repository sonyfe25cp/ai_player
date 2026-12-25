//! The optional Edge helper receives only the utterance over stdin. MP3 and
//! decoded PCM stay in memory; the regular speech watchdog owns the child.
use super::{audio, settings_path, voice};
use anyhow::{Context, Result, ensure};
use std::{
    io::{ErrorKind, Read},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};
use symphonia::{
    core::{
        audio::RawSampleBuffer,
        codecs::Decoder,
        errors::Error,
        formats::FormatReader,
        io::{MediaSourceStream, ReadOnlySource},
    },
    default::{codecs::MpaDecoder, formats::MpaReader},
};

pub(super) const VOICES: &[(&str, &str)] = &[
    ("zh-CN-XiaoxiaoNeural", "晓晓  ·  亲切女声"),
    ("zh-CN-XiaoyiNeural", "晓伊  ·  活泼女声"),
    ("zh-CN-liaoning-XiaobeiNeural", "晓北  ·  东北口音"),
    ("zh-CN-shaanxi-XiaoniNeural", "晓妮  ·  陕西口音"),
    ("zh-TW-HsiaoChenNeural", "曉臻  ·  台湾华语"),
    ("zh-TW-HsiaoYuNeural", "曉雨  ·  台湾华语"),
    ("zh-HK-HiuGaaiNeural", "曉佳  ·  香港粤语"),
    ("zh-HK-HiuMaanNeural", "曉曼  ·  香港粤语"),
];

const SYNTHESIZE: &str = r#"
import asyncio, os, sys, urllib.parse, urllib.request
import edge_tts

proxy = None
try:
    p = urllib.parse.urlsplit(urllib.request.getproxies().get('https', ''))
    if (p.scheme == 'http' and p.hostname in ('127.0.0.1', 'localhost', '::1')
            and p.username is None and p.password is None and p.port):
        host = '[::1]' if p.hostname == '::1' else '127.0.0.1'
        proxy = f'http://{host}:{p.port}'
except ValueError:
    pass
# edge_tts enables aiohttp trust_env. Disable any implicit proxy fallback.
os.environ['no_proxy'] = '*'

async def main():
    text = sys.stdin.buffer.read().decode('utf-8')
    speech = edge_tts.Communicate(text, sys.argv[1], rate='-4%', proxy=proxy)
    async for chunk in speech.stream():
        if chunk['type'] == 'audio':
            sys.stdout.buffer.write(chunk['data'])
            sys.stdout.buffer.flush()

asyncio.run(main())
"#;

fn folder() -> Option<PathBuf> {
    Some(settings_path()?.with_file_name("edge-tts-7.4.2"))
}

pub(super) fn installed() -> bool {
    folder().is_some_and(|dir| {
        dir.join("python.exe").is_file() && dir.join("packages/edge_tts/__init__.py").is_file()
    })
}

pub(super) fn speak(speaker: &str, text: &str, cancel: &AtomicBool) -> Result<()> {
    let python = folder().context("找不到微软语音目录")?.join("python.exe");
    // Keep the audio consumer on this thread, including its WASAPI onset
    // callback. The decoder limits the total queued PCM to 180 seconds.
    let (tx, rx) = mpsc::channel();
    thread::scope(|scope| {
        let generator = scope.spawn(|| synthesize(&python, speaker, text, cancel, tx));
        let played = audio::play_stream(rx, 24_000, cancel);
        if played.is_err() && !generator.is_finished() {
            cancel.store(true, Ordering::Relaxed);
        }
        let result = generator
            .join()
            .map_err(|_| anyhow::anyhow!("微软语音进程已中断"))?;
        if !cancel.load(Ordering::Relaxed) {
            result?;
        }
        played
    })
}

fn synthesize(
    python: &Path,
    speaker: &str,
    text: &str,
    cancel: &AtomicBool,
    packets: mpsc::Sender<Vec<u8>>,
) -> Result<()> {
    ensure!(
        VOICES.iter().any(|v| v.0 == speaker),
        "请选择有效的微软音色"
    );
    ensure!(!text.trim().is_empty(), "朗读内容为空");
    let mut command = Command::new(python);
    command
        .args(["-I", "-B", "-X", "utf8", "-c", SYNTHESIZE, speaker])
        .creation_flags(0x08000000)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    voice::run_stream(
        command,
        Some(text.as_bytes()),
        cancel,
        45,
        "微软在线语音",
        |code| {
            ensure!(
                code == Some(0),
                "微软在线语音合成失败，请检查网络或切换本机音色。"
            );
            Ok(())
        },
        move |stdout| {
            // Edge delivers 48 kbps CBR. Bound both the pipe and decoded audio.
            const LIMIT: u64 = 180 * 6_000;
            decode(stdout.take(LIMIT + 1), cancel, packets)
        },
    )
}

fn decode(
    mp3: impl Read + Send + Sync + 'static,
    cancel: &AtomicBool,
    packets: mpsc::Sender<Vec<u8>>,
) -> Result<()> {
    let stream = MediaSourceStream::new(Box::new(ReadOnlySource::new(mp3)), Default::default());
    let mut reader = MpaReader::try_new(stream, &Default::default()).context("微软语音格式错误")?;
    let track = reader.default_track().context("未收到微软语音")?;
    let mut decoder = MpaDecoder::try_new(&track.codec_params, &Default::default())?;
    let mut pcm = Vec::new();
    let mut total = 0;
    let emit = |packet| {
        packets
            .send(packet)
            .map_err(|_| anyhow::anyhow!("播放已停止"))
    };
    loop {
        ensure!(!cancel.load(Ordering::Relaxed), "语音已取消");
        let packet = match reader.next_packet() {
            Ok(packet) => packet,
            Err(Error::IoError(e)) if e.kind() == ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e).context("微软音频读取失败"),
        };
        let frame = decoder.decode(&packet).context("微软音频解码失败")?;
        let spec = *frame.spec();
        ensure!(
            spec.rate == 24_000 && spec.channels.count() == 1,
            "微软语音格式错误"
        );
        let mut samples = RawSampleBuffer::<i16>::new(frame.capacity() as u64, spec);
        samples.copy_interleaved_ref(frame);
        pcm.extend_from_slice(samples.as_bytes());
        total += samples.as_bytes().len();
        ensure!(total <= 180 * 24_000 * 2, "微软语音过长");
        // About 192 ms of decoded audio absorbs short network pauses without
        // waiting for the rest of a multi-sentence answer.
        if pcm.len() >= 8 * 576 * 2 {
            emit(std::mem::take(&mut pcm))?;
        }
    }
    ensure!(total > 0, "未收到微软语音");
    if !pcm.is_empty() {
        emit(pcm)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn decode(input: Vec<u8>, cancel: &AtomicBool) -> Result<Vec<u8>> {
        let (tx, rx) = mpsc::channel();
        super::decode(Cursor::new(input), cancel, tx)?;
        Ok(rx.into_iter().flatten().collect())
    }

    #[test]
    fn first_audio_is_decoded_before_the_server_closes_the_stream() {
        use std::{
            io::Write,
            net::{TcpListener, TcpStream},
            time::Duration,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut sender = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let stream = listener.accept().unwrap().0;
        stream
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || super::decode(stream, &AtomicBool::new(false), tx));
        let mut frame = [0u8; 144];
        frame[..4].copy_from_slice(&[0xff, 0xf3, 0x64, 0xc0]);
        sender.write_all(&frame.repeat(24)).unwrap();
        let first = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(first.len(), 8 * 576 * 2);
        drop(sender);
        worker.join().unwrap().unwrap();
        assert_eq!(
            first.len() + rx.into_iter().map(|p| p.len()).sum::<usize>(),
            24 * 576 * 2
        );
    }

    #[test]
    fn decodes_mono_mp3_and_rejects_bad_audio() {
        // Three silent MPEG-2 Layer III frames at 48 kbps, 24 kHz mono.
        let mut frame = [0; 144];
        frame[..4].copy_from_slice(&[0xff, 0xf3, 0x64, 0xc0]);
        let cancel = AtomicBool::new(false);
        let pcm = decode(frame.repeat(3), &cancel).unwrap();
        assert_eq!(pcm, vec![0; 3 * 576 * 2]);
        assert!(decode(b"not audio".to_vec(), &cancel).is_err());
        assert!(decode(frame.repeat(3), &AtomicBool::new(true)).is_err());
        frame[3] = 0;
        assert!(decode(frame.repeat(3), &cancel).is_err());
    }

    #[test]
    #[ignore = "requires the Edge helper and sends a fixed sample to Microsoft, no playback"]
    fn online_samples_decode_without_playback() -> Result<()> {
        ensure!(installed(), "请先安装微软在线语音组件");
        let python = folder().unwrap().join("python.exe");
        for &(speaker, _) in VOICES {
            let (tx, rx) = mpsc::channel();
            synthesize(
                &python,
                speaker,
                "你好，我是溪灯。",
                &AtomicBool::new(false),
                tx,
            )?;
            let pcm: Vec<_> = rx.into_iter().flatten().collect();
            assert!(pcm.len() > 24_000 && pcm.iter().any(|&v| v != 0));
            println!("{speaker}: {} samples", pcm.len() / 2);
        }
        Ok(())
    }
}
