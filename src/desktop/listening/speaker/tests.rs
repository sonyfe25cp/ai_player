use super::*;
use crate::desktop::listening::{
    Job, Phrase,
    tests::{simulated_listener, syllables},
    transcribe,
};
use std::{sync::mpsc, time::Duration};

fn enrollment(extractor: &Extractor, pcm: &[i16]) -> Result<Vec<f32>> {
    let outcome = enroll(extractor, &AtomicBool::new(false), &|_| {}, |push| {
        for packet in pcm.chunks(197) {
            if !push(packet) {
                break;
            }
        }
        Ok(())
    })?;
    let Outcome::Enrolled(embedding) = outcome else {
        unreachable!()
    };
    Ok(embedding)
}

fn profile() -> Profile {
    Profile {
        enabled: true,
        strict: false,
        embedding: vec![1., 0.],
    }
}

fn fake_embedding(pcm: &[i16]) -> Result<Vec<f32>> {
    Ok(if pcm.iter().any(|&s| s > 0) {
        vec![1., 0.]
    } else {
        vec![0., 1.]
    })
}

#[test]
fn steady_background_does_not_trigger_or_keep_a_nearby_question_open() {
    let mut fan = Phrase::default();
    assert!(!fan.append(&vec![150; 7 * RATE]));
    assert!(fan.speech().is_err());
    let mut phrase = Phrase::default();
    let mut track = vec![150; RATE];
    track.extend(syllables(RATE).into_iter().map(|x| x * 10));
    track.extend(syllables(2 * RATE));
    for pcm in track.chunks(137) {
        if !phrase.append(pcm) {
            break;
        }
    }
    assert!(phrase.audio.len() < RATE * 7 / 2);
    let clip = phrase.foreground().unwrap();
    assert!(clip.len() <= RATE * 3 / 2 && clip.contains(&3000));
}

#[test]
fn enrollment_requires_consistent_speech_and_rejects_noise() -> Result<()> {
    let sample = syllables(6 * RATE);
    assert_eq!(enrollment(&fake_embedding, &sample)?, vec![1., 0.]);
    assert!(enrollment(&fake_embedding, &vec![0; 8 * RATE]).is_err());
    assert!(enrollment(&fake_embedding, &vec![500; 8 * RATE]).is_err());
    assert!(enrollment(&fake_embedding, &sample[..RATE]).is_err());
    let mut mixed = sample;
    for s in &mut mixed[3 * RATE..] {
        *s = -*s;
    }
    assert!(enrollment(&fake_embedding, &mixed).is_err());
    Ok(())
}

#[test]
fn enrollment_and_privacy_controls_fit_the_small_settings_window() {
    let ctx = egui::Context::default();
    crate::desktop::theme(&ctx);
    let mut app = simulated_listener();
    app.settings_open = true;
    app.settings_tab = crate::desktop::ui::SettingsTab::Input;
    app.input.speaker.extractor = Some(Arc::new(fake_embedding));
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(820., 600.));
    let check = |app: &mut App, labels: &[&str]| {
        let raw = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let _ = ctx.run(raw.clone(), |ctx| app.render(ctx));
        let output = ctx.run(raw, |ctx| app.render(ctx));
        for &label in labels {
            assert!(
                output.shapes.iter().any(|shape| {
                    let egui::Shape::Text(t) = &shape.shape else {
                        return false;
                    };
                    let rect = t.galley.rect.translate(t.pos.to_vec2());
                    t.galley.text() == label
                        && screen.contains_rect(rect)
                        && shape.clip_rect.contains_rect(rect)
                }),
                "未完整显示 {label}"
            );
        }
    };
    check(&mut app, &["录入我的声音 · 8 秒"]);
    app.input.mode = Mode::Enroll;
    check(&mut app, &[PROMPT, "取消录入"]);
    app.input.mode = Mode::Continuous;
    app.input.speaker.profile = Some(profile());
    check(
        &mut app,
        &["只听我的声音", "严格过滤", "重新录入", "删除声纹"],
    );
}

#[test]
fn protected_input_never_falls_back_to_an_unfiltered_job() {
    let mut app = simulated_listener();
    app.input.speaker.profile = Some(profile());
    assert!(!app.input.ready() && !app.input.can_transcribe());
    for mode in [Mode::Continuous, Mode::Question] {
        assert!(app.input.job(mode).is_err());
    }
    assert!(matches!(app.input.job(Mode::Test), Ok(Job::Test)));
    app.input.speaker.extractor = Some(Arc::new(fake_embedding));
    for mode in [Mode::Continuous, Mode::Question] {
        assert!(matches!(
            app.input.job(mode),
            Ok(Job::Transcribe(_, Some(_), _))
        ));
    }
    app.input.speaker.damaged = Some("损坏".into());
    assert!(!app.input.ready() && app.input.job(Mode::Question).is_err());
    assert!(matches!(app.input.job(Mode::Enroll), Ok(Job::Enroll(_))));
}

#[test]
fn rejected_audio_never_reaches_asr_preview_game_or_model() -> Result<()> {
    let (checked, rx) = mpsc::channel();
    let gate = Gate {
        extractor: Arc::new(move |_| {
            checked.send(()).unwrap();
            Ok(vec![0., 1.])
        }),
        profile: profile(),
    };
    let ctx = egui::Context::default();
    let mut app = simulated_listener();
    let (tx, events) = mpsc::channel();
    let outcome = transcribe(
        &|_| panic!("unverified audio reached SenseVoice"),
        Some(&gate),
        true,
        &AtomicBool::new(false),
        &AtomicBool::new(false),
        &|e| tx.send(e).unwrap(),
        |push| {
            assert!(push(&syllables(RATE)));
            rx.recv_timeout(Duration::from_secs(2))?;
            assert!(!push(&vec![0; RATE]));
            Ok(())
        },
    )?;
    assert!(matches!(outcome, Outcome::Filtered));
    for event in events.try_iter() {
        assert!(!matches!(
            event,
            InputEvent::Preview(_) | InputEvent::SpeechStarted | InputEvent::Paused(..)
        ));
        app.input_event(&ctx, event);
        assert!(!app.input.has_speech());
    }
    app.input_event(&ctx, InputEvent::Done(Ok(outcome)));
    assert!(app.input.ready());
    assert!(app.captions.is_empty() && app.history.is_empty() && app.request_id == 0);
    Ok(())
}

#[test]
fn an_early_command_endpoint_still_requires_a_final_speaker_match() -> Result<()> {
    let first = AtomicBool::new(true);
    let gate = Gate {
        extractor: Arc::new(move |_| {
            Ok(if first.swap(false, Ordering::Relaxed) {
                vec![1., 0.]
            } else {
                vec![0., 1.]
            })
        }),
        profile: profile(),
    };
    let (tx, events) = mpsc::channel();
    let outcome = transcribe(
        &|_| Ok("往前走".into()),
        Some(&gate),
        true,
        &AtomicBool::new(false),
        &AtomicBool::new(false),
        &|e| tx.send(e).unwrap(),
        |push| {
            assert!(push(&syllables(20 * WINDOW)));
            assert!(push(&vec![0; 14 * WINDOW]));
            loop {
                match events.recv_timeout(Duration::from_secs(2))? {
                    InputEvent::Preview(_) => break,
                    InputEvent::Paused(..) => {
                        panic!("speaker-filtered pause started speculative vision")
                    }
                    _ => (),
                }
            }
            assert!(!push(&vec![0; 16 * WINDOW]));
            Ok(())
        },
    )?;
    assert!(matches!(outcome, Outcome::Filtered));
    Ok(())
}

#[test]
fn a_matching_preview_cannot_authorize_someone_elses_follow_up() -> Result<()> {
    // The fake extractor reports a match on the whole clip. Only checking
    // the trailing window reveals the change of speaker.
    let gate = Gate {
        extractor: Arc::new(fake_embedding),
        profile: profile(),
    };
    let (tx, events) = mpsc::channel();
    let outcome = transcribe(
        &|pcm| {
            assert!(pcm.iter().all(|s| *s >= 0));
            Ok("我是什么职业".into())
        },
        Some(&gate),
        true,
        &AtomicBool::new(false),
        &AtomicBool::new(false),
        &|e| tx.send(e).unwrap(),
        |push| {
            assert!(push(&syllables(RATE)));
            while !matches!(
                events.recv_timeout(Duration::from_secs(2))?,
                InputEvent::Preview(_)
            ) {}
            assert!(push(
                &syllables(RATE).into_iter().map(|x| -x).collect::<Vec<_>>()
            ));
            assert!(!push(&vec![0; RATE]));
            Ok(())
        },
    )?;
    assert!(matches!(outcome, Outcome::Filtered));
    assert!(
        !events
            .try_iter()
            .any(|e| matches!(e, InputEvent::Paused(..)))
    );
    Ok(())
}

#[test]
fn busy_during_verification_and_cancelled_enrollment_preserve_consent() {
    let ctx = egui::Context::default();
    let mut app = simulated_listener();
    app.input_event(&ctx, InputEvent::Candidate);
    assert!(!app.input.has_speech());
    app.begin_request();
    app.end_request();
    app.input_event(&ctx, InputEvent::SpeechStarted);
    app.input_event(
        &ctx,
        InputEvent::Done(Ok(Outcome::Question("我的等级".into()))),
    );
    assert!(app.captions[0].0.contains("未发送"));
    assert_eq!(app.request_id, 0);
    let mut app = simulated_listener();
    app.input.mode = Mode::Enroll;
    app.cancel_input();
    app.input_event(&ctx, InputEvent::Done(Ok(Outcome::Enrolled(vec![]))));
    assert!(app.input.speaker.profile.is_none() && app.captions.is_empty());
}

#[test]
fn strict_filter_and_minimum_duration() -> Result<()> {
    let mut gate = Gate {
        extractor: Arc::new(|_| Ok(vec![0.60, 0.80])),
        profile: profile(),
    };
    assert!(!gate.accepts(&syllables(RATE / 4))?);
    assert!(gate.accepts(&syllables(RATE))?);
    gate.profile.strict = true;
    assert!(!gate.accepts(&syllables(RATE))?);
    Ok(())
}

#[test]
#[ignore = "requires local CAM++, SenseVoice and at least two 16 kHz Chinese Windows voices"]
fn installed_voices_with_background_dialogue() -> Result<()> {
    use crate::desktop::{audio, sensevoice, system_voice};
    let extractor = speaker_model::load()?;
    let decoder = sensevoice::load("zh-CN")?;
    let cancel = AtomicBool::new(false);
    let synth = |id: &str, text: &str| -> Result<Vec<i16>> {
        let wav = system_voice::synthesize(id, text, &cancel)?;
        let (bytes, rate) = audio::wav_pcm(&wav)?;
        ensure!(rate == RATE as u32);
        let pcm: Vec<_> = bytes
            .chunks_exact(2)
            .map(|v| i16::from_le_bytes([v[0], v[1]]))
            .collect();
        let mut windows = pcm.chunks_exact(RATE / 100);
        let first = windows.clone().position(|v| rms(v) >= 60).unwrap();
        let last = windows.rposition(|v| rms(v) >= 60).unwrap();
        Ok(
            pcm[first.saturating_sub(5) * RATE / 100..((last + 6) * RATE / 100).min(pcm.len())]
                .to_vec(),
        )
    };
    let voices: Vec<_> = system_voice::voices()?
        .into_iter()
        .filter(|v| v.language == "zh-CN")
        .collect();
    ensure!(voices.len() >= 2);
    for (i, owner) in voices.iter().enumerate() {
        let other = &voices[(i + 1) % voices.len()];
        let mut sample = synth(&owner.id, PROMPT)?;
        sample.resize(RATE * 8, 0);
        let gate = Gate {
            extractor: extractor.clone(),
            profile: Profile {
                embedding: enrollment(&*extractor, &sample)?,
                ..profile()
            },
        };
        let listen = |mut pcm: Vec<i16>| -> Result<Option<String>> {
            pcm.resize(pcm.len() + RATE, 0);
            let result = transcribe(
                &*decoder,
                Some(&gate),
                false,
                &cancel,
                &AtomicBool::new(false),
                &|_| {},
                |push| {
                    for packet in pcm.chunks(160) {
                        if !push(packet) {
                            break;
                        }
                    }
                    Ok(())
                },
            )?;
            match result {
                Outcome::Question(q) => Ok(Some(q)),
                Outcome::Filtered => Ok(None),
                _ => unreachable!(),
            }
        };
        let question = "这个任务接下来怎么做？";
        let q = synth(&owner.id, question)?;
        let order = synth(&other.id, "停止操作。")?;
        assert!(
            listen(synth(&owner.id, "停止操作。")?)?
                .unwrap()
                .contains("停止")
        );
        assert!(listen(q.clone())?.unwrap().contains("任务"));
        assert!(listen(synth(&other.id, question)?)?.is_none());
        assert!(listen(order.clone())?.is_none());
        assert!(listen([q.clone(), order].concat())?.is_none());
        let mut bg = synth(
            &other.id,
            "他们去了车站，听说最后一班车马上就要开了。小李正在门口等你，等到回家以后，一起看电视吧。",
        )?;
        assert!(listen(bg.clone())?.is_none());
        for s in &mut bg {
            *s /= 5
        }
        for (src, dest) in q.iter().zip(&mut bg[RATE * 2..]) {
            *dest = dest.saturating_add(*src)
        }
        let heard = listen(bg)?.context("未听到玩家问题")?;
        println!("{} / {}: {heard}", owner.name, other.name);
        assert!(heard.contains("任务") && !heard.contains("车站") && !heard.contains("电视"));
    }
    Ok(())
}

#[test]
fn playback_barge_in_requires_opt_in_reference_final_identity_and_current_speech() {
    use crate::desktop::Mood;
    use crate::desktop::listening::{Overlap, Route};

    let ctx = egui::Context::default();
    // Each synthetic branch has an enrolled gate, a default-route filter, and
    // a playback cancellation token. No real mic, speaker or model is opened.
    for (opt_in, reference, final_ok, current, revoke, command) in [
        (true, true, true, true, false, false),
        (false, true, true, true, false, false),
        (true, false, true, true, false, false),
        (true, true, false, true, false, false),
        (true, true, true, false, false, false),
        (true, true, true, true, true, false),
        (true, true, true, true, false, true),
    ] {
        let mut app = simulated_listener();
        app.input.speaker.profile = Some(profile());
        app.input.speaker.extractor = Some(Arc::new(fake_embedding));
        app.input.barge_in = opt_in;
        app.input.route = Route::Default;
        assert_eq!(app.can_overlap(), opt_in);
        app.mood = Mood::Speaking;
        app.speech_id = 9;
        let token = Arc::new(AtomicBool::new(false));
        app.speaking_cancel = Some(token.clone());
        app.input.overlap = Some(Overlap {
            speech_id: if current { 9 } else { 8 },
            reference_seen: false,
        });
        if reference {
            app.input_event(&ctx, InputEvent::Playback("默认设备".into(), true));
        }
        app.input_event(&ctx, InputEvent::Candidate);
        app.input_event(&ctx, InputEvent::SpeechStarted);
        app.input_event(&ctx, InputEvent::Preview("这个任务".into()));
        app.input_event(&ctx, InputEvent::SpeechEnded(std::time::Instant::now()));
        assert!(!token.load(Ordering::Relaxed));
        assert!(app.captions.is_empty());
        if revoke {
            app.input.route = Route::Off;
        }
        // A fake final gate outcome is enough to exercise dispatch; existing
        // transcribe tests separately verify whole-clip matching before ASR.
        let outcome = if final_ok {
            Outcome::Question(
                if command {
                    "往前走"
                } else {
                    "这个任务怎么做？"
                }
                .into(),
            )
        } else {
            Outcome::Filtered
        };
        app.input_event(&ctx, InputEvent::Done(Ok(outcome)));
        let accepted = opt_in && reference && final_ok && current && !revoke && !command;
        assert_eq!(token.load(Ordering::Relaxed), accepted);
        assert_eq!(!app.captions.is_empty(), accepted);
        assert!(!app.control.enabled());
        assert!(app.input.overlap.is_none());
    }
}

#[test]
fn overlap_needs_ready_speaker_default_route_and_no_preview() {
    use crate::desktop::listening::Route;
    let mut app = simulated_listener();
    app.input.barge_in = true;
    assert!(!app.can_overlap());
    app.input.speaker.profile = Some(profile());
    assert!(!app.can_overlap());
    app.input.speaker.extractor = Some(Arc::new(fake_embedding));
    assert!(app.can_overlap());
    app.input.route = Route::Device("unverified".into());
    assert!(!app.can_overlap());
    app.input.route = Route::Default;
    app.narrator.previewing = true;
    assert!(!app.can_overlap());
    app.narrator.previewing = false;
    app.stop_voice_input();
    assert!(!app.can_overlap() && !app.input.barge_in);
}
