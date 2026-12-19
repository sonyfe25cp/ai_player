use super::{InputEvent, Job, Mode, Outcome, RATE, Route, tests::simulated_listener, transcribe};
use crate::desktop::{audio, echo::Echo, sensevoice, system_voice, voice};
use anyhow::{Result, ensure};
use azeroth_companion::orders::parse;
use std::sync::atomic::AtomicBool;

#[test]
fn both_listening_modes_use_the_selected_playback_device_without_a_voiceprint() -> Result<()> {
    let mut app = simulated_listener();
    assert!(matches!(app.input.route, Route::Default));
    for route in [Route::Default, Route::Device("video".into()), Route::Off] {
        app.input.route = route.clone();
        for mode in [Mode::Continuous, Mode::Question] {
            assert!(matches!(app.input.job(mode)?, Job::Transcribe(_, None, r) if r == route));
        }
        assert!(matches!(app.input.job(Mode::Test)?, Job::Test));
    }
    Ok(())
}

#[test]
fn a_changed_default_discards_the_phrase_and_a_broken_reference_stops_listening() {
    let ctx = super::egui::Context::default();
    let mut app = simulated_listener();
    app.input_event(&ctx, InputEvent::Playback("扬声器".into(), true));
    assert!(matches!(app.input.playback, Some((_, true))));
    app.input_event(&ctx, InputEvent::Preview("视频里的对白".into()));
    app.input_event(
        &ctx,
        InputEvent::Done(Err(super::playback_reference::OutputChanged.into())),
    );
    assert!(app.input.continuous && !app.voice_active());
    assert!(app.input.preview.is_empty());
    let mut app = simulated_listener();
    app.input_event(
        &ctx,
        InputEvent::Done(Err(anyhow::anyhow!("播放设备已断开"))),
    );
    assert!(!app.input.continuous);
    assert!(app.notice.contains("播放设备已断开"));
}

// Like a real resampled loopback stream, the first packet is short and
// subsequent packets arrive independently from microphone packets.
fn feed(
    echo: &mut Echo,
    render: &[i16],
    mic: &[i16],
    push: &mut dyn FnMut(&[i16]) -> bool,
) -> Result<()> {
    let time = |i: usize| 10_000_000 + i as u64 * 625;
    let mut sent = 0;
    for (i, packet) in mic.chunks(240).enumerate() {
        while sent < render.len() {
            let end = (sent + if sent == 0 { 129 } else { 160 }).min(render.len());
            if end > (i + 1) * 240 {
                break;
            }
            echo.render(time(sent), &render[sent..end]);
            sent = end;
        }
        if !echo.capture(time(i * 240), packet, push)? {
            break;
        }
    }
    Ok(())
}

#[test]
fn no_render_packets_pass_the_microphone_through_and_stop_on_request() -> Result<()> {
    let mic: Vec<_> = (-3500..3500).collect();
    let mut received = vec![];
    feed(&mut Echo::new(), &[], &mic, &mut |packet| {
        received.extend_from_slice(packet);
        received.len() < 3200
    })?;
    assert_eq!(received, mic[..3200]);
    Ok(())
}

#[test]
fn independently_packetized_playback_does_not_trigger_speech() -> Result<()> {
    let mut seed = 1u32;
    let video: Vec<_> = (0..RATE * 2)
        .map(|i| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let amplitude = if (i / 800) % 5 == 0 { 4 } else { 1 };
            ((seed >> 18) as i16 - 8192) / amplitude
        })
        .collect();
    let mut mic = vec![0; video.len()];
    for (a, b) in mic[960..].iter_mut().zip(&video) {
        *a = *b / 2;
    }
    let mut raw = super::Phrase::default();
    raw.append(&mic);
    assert!(raw.speech().is_ok());
    let mut filtered = super::Phrase::default();
    feed(&mut Echo::new(), &video, &mic, &mut |p| filtered.append(p))?;
    assert!(filtered.audio.len() > RATE);
    assert!(filtered.speech().is_err());
    Ok(())
}

#[test]
#[ignore = "requires local SenseVoice and two 16 kHz Chinese Windows voices, no audio devices"]
fn video_echo_is_rejected_but_the_players_question_survives() -> Result<()> {
    let cancel = AtomicBool::new(false);
    let voices: Vec<_> = system_voice::voices()?
        .into_iter()
        .filter(|v| v.language == "zh-CN")
        .collect();
    ensure!(voices.len() >= 2);
    let synth = |id: &str, text: &str| -> Result<Vec<i16>> {
        let wav = system_voice::synthesize(id, text, &cancel)?;
        let (pcm, rate) = audio::wav_pcm(&wav)?;
        ensure!(rate == RATE as u32);
        Ok(pcm
            .chunks_exact(2)
            .map(|v| i16::from_le_bytes([v[0], v[1]]))
            .collect())
    };
    let mut video = synth(&voices[0].id, "他们去了车站，向前走，然后停止操作。")?;
    let question = synth(&voices[1].id, "这个任务接下来怎么做？")?;
    let onset = RATE * 3 / 2;
    video.resize(video.len().max(onset + question.len()) + RATE * 3 / 2, 0);
    let mut mic = vec![0i16; video.len()];
    // Direct leakage at 60 ms and a weaker reflection 13 ms later.
    for (ms, divisor) in [(60, 2), (73, 10)] {
        for (dst, src) in mic[ms * RATE / 1000..].iter_mut().zip(&video) {
            *dst += src / divisor;
        }
    }
    let decoder = sensevoice::load("zh-CN")?;
    let leaked = |text: &str| {
        parse(text).is_some()
            || ["车站", "向前", "停止", "操作"]
                .iter()
                .any(|word| text.contains(word))
    };
    // Positive control: the simulated microphone really picks up the dialogue.
    assert!(leaked(&decoder(&mic)?));
    for (offset, question_at, headphones) in [
        (0, None, false),
        (0, Some(onset), false),
        (RATE / 2, None, false),
        (RATE / 2, Some(onset), false),
        (RATE / 2, Some(RATE / 2), false),
        (0, Some(0), true),
    ] {
        let mut input = mic.clone();
        if headphones {
            input.fill(0);
        }
        let player = question_at.is_some();
        if let Some(start) = question_at {
            for (dst, src) in input[start..].iter_mut().zip(&question) {
                *dst = dst.saturating_add(*src);
            }
        }
        let mut echo = Echo::new();
        let result = transcribe(
            &*decoder,
            None,
            false,
            &cancel,
            &AtomicBool::new(false),
            &|event| {
                if let InputEvent::Preview(text) | InputEvent::Paused(_, text) = event {
                    assert!(player && !leaked(&text), "unexpected preview: {text}");
                }
            },
            |push| feed(&mut echo, &video[offset..], &input[offset..], push),
        );
        match result {
            Err(e) if !player && e.is::<voice::UnclearSpeech>() => (),
            Err(e) => return Err(e),
            Ok(Outcome::Question(text)) => {
                assert!(
                    player && text.contains("任务") && text.contains("怎么") && !leaked(&text),
                    "start {question_at:?}, headphones {headphones}: {text}"
                );
            }
            _ => panic!("unexpected transcription outcome"),
        }
    }
    Ok(())
}
