use super::*;
use crate::desktop::{capture, providers,question_images};
use azeroth_companion::cc_switch;
use anyhow::Context;
use image::{Rgba,RgbaImage};

#[test]
#[ignore]
fn samples()->Result<()> {
    use crate::desktop::{qwen,edge};
    use std::io::Write;
    let question="先别急，咱们看看任务日志。还差两只小怪，打完就能回去交任务啦。";
    let r=qwen::Resident::prepare("serena",0,&egui::Context::default());
    let decoder=sensevoice::load("zh-CN")?;
    let cancel=AtomicBool::new(false);
    let (tx,rx)=mpsc::sync_channel(1024);
    r.stream(question,&cancel,tx)?;
    let q:Vec<u8>=rx.into_iter().flatten().collect();
    let (tx,rx)=mpsc::channel();
    let python=std::path::PathBuf::from(std::env::var("LOCALAPPDATA")?).join("Xideng/edge-tts-7.4.2/python.exe");
    edge::synthesize(&python,"zh-CN-XiaoxiaoNeural",question,&cancel,tx)?;
    let e:Vec<u8>=rx.into_iter().flatten().collect();
    for (name,pcm) in [("千问苏瑶",q),("微软晓晓",e)] {
        let mut sample=vec![0i16;4800];
        for frame in pcm.chunks_exact(6) {
            let x=|n:usize|i16::from_le_bytes([frame[n],frame[n+1]]);
            sample.extend([x(0),((x(2) as i32+x(4) as i32)/2)as i16]);
        }
        sample.resize(sample.len()+8000,0);
        println!("{name} {:.2}s clip={} {}",pcm.len() as f64/48000.,sample.iter().filter(|v|v.unsigned_abs()>=32767).count(),decoder(&sample)?);
        let mut f=std::fs::OpenOptions::new().write(true).create_new(true).open(format!("dist/音色试听/0.14-{name}.wav"))?;
        f.write_all(b"RIFF")?;f.write_all(&(36+pcm.len() as u32).to_le_bytes())?;
        f.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x01\0\xc0\x5d\0\0\x80\xbb\0\0\x02\0\x10\0data")?;
        f.write_all(&(pcm.len() as u32).to_le_bytes())?;f.write_all(&pcm)?;
    }
    Ok(())
}

fn masked(source:&capture::Session, app:&App)->Result<RgbaImage>{
    let frame=source.question_frame().context("没有游戏画面")?;
    ensure!(frame.original.dimensions()==(1922,1112) && question_images::locate(&frame.original,&app.options)==Some(question_images::Focus::Player),"没有玩家框");
    ensure!(source.question_guard()(frame.video.time),"游戏已隐藏");
    let mut im=(*frame.original).clone();
    for (x,y,pixel) in im.enumerate_pixels_mut(){
        if (x<444 && y<994) || (x<495 && y>855 && y<994) || (x<840 && y<764) || (x>1510 && y>280 && y<970) {
            *pixel=Rgba([12,14,18,255]);
        }
    }
    Ok(im)
}

#[test]
#[ignore]
fn compare() -> Result<()> {
    let modes=std::env::var("XIDENG_LIVE_PAIR")?;
    let ctx=egui::Context::default();
    let mut app=App::new();
    let profiles=cc_switch::discover()?;
    let profile=profiles.iter().find(|p|p.name=="polar" && p.source()=="Codex" && p.model=="gpt-5.6-sol" && p.protocol()=="Responses" && !p.insecure).context("HTTPS polar")?;
    let url=reqwest::Url::parse(&profile.endpoint)?;
    ensure!(url.scheme()=="https" && url.host_str().is_some_and(|s|s.ends_with(".polardbaigateway.singapore.rds.aliyuncs.com")) && url.port()==Some(8543) && url.path()=="/openai/v1/responses","配置已变");
    app.settings=cc_switch::resolve_in(&cc_switch::directory()?,profile,false)?;
    app.models=providers::Models::new(true);
    let windows=capture::windows()?;
    let choice=windows.iter().find(|w|w.id==459474 && w.title=="魔兽世界").context("游戏已变")?;
    let source=capture::Session::start(choice,app.options.clone())?;
    let t=Instant::now();
    app.narrator.bench_select(true,&ctx);
    let decoder=sensevoice::load("zh-CN")?;
    let phrases=["我现在几级？","我现在是什么职业？根据资源条和技能栏说明依据，再给一条单人练级建议。"];
    let samples=phrases.iter().map(|q|voice::synthetic_sample(q)).collect::<Result<Vec<_>>>()?;
    while !app.hybrid.ready() || !app.narrator.bench_select(true,&ctx) {
        app.hybrid.poll(&ctx);
        ensure!(t.elapsed()<Duration::from_secs(25),"本机模型未就绪");
        thread::sleep(Duration::from_millis(15));
    }
    println!("ready {:?}",t.elapsed());
    for mode in modes.split_whitespace() {
        let local=mode.starts_with('q');
        let i=usize::from(mode.ends_with('2'));
        ensure!(app.narrator.bench_select(local,&ctx),"音色未加载");
        let mut pcm=samples[i].clone();
        pcm.resize(pcm.len()+RATE+2*WINDOW,0);
        app.history.clear();
        app.captions.clear();
        app.input=Input::default();
        app.input.mode=Mode::Question;
        app.listening_cancel=Some(Arc::new(AtomicBool::new(false)));
        app.mood=Mood::Listening;
        let start=Instant::now();
        let (tx,rx)=mpsc::channel();
        let mut ended=None;
        let mut early=false;
        let mut consume=|event:InputEvent| -> Result<()> {
            if let InputEvent::Paused(_,ref text)=event{
                if text.contains("几级")||text.contains("职业"){
                    app.session=Some(capture::Session::synthetic_image(masked(&source,&app)?,Duration::ZERO));
                }
            }
            if let InputEvent::SpeechEnded(time)=event{ended=Some(time);}
            app.input_event(&ctx,event);
            early|=app.input.early.is_some();
            Ok(())
        };
        let outcome=transcribe(&*decoder,&AtomicBool::new(false),&AtomicBool::new(false),&|event|tx.send(event).unwrap(),|push|{
            for (n,chunk) in pcm.chunks(WINDOW).enumerate(){
                thread::sleep((start+Duration::from_millis((n as u64+1)*20)).saturating_duration_since(Instant::now()));
                for e in rx.try_iter(){consume(e)?;}
                if !push(chunk){break;}
            }
            Ok(())
        })?;
        for e in rx.try_iter(){consume(e)?;}
        let Outcome::Question(ref text)=outcome else{unreachable!()};
        let end=ended.context("无语音")?;
        println!("{mode} ASR {:?} early={early} {text}",end.elapsed());
        ensure!(text==phrases[i],"转写偏差");
        let latest=masked(&source,&app)?;
        match &app.session {
            Some(s)=>s.bench_image(latest),
            None=> app.session=Some(capture::Session::synthetic_image(latest,Duration::ZERO)),
        };
        let last=app.speech_id;
        app.input_event(&ctx,InputEvent::Done(Ok(outcome)));
        let _guard=app.session.take();
        ensure!(app.pending_answer.is_some(),"未发送");
        let mut did_speak=false;
        let mut heard=false;
        let mut completed=false;
        loop {
            app.poll(&ctx);
            if !did_speak && app.speech_id!=last {
                let answer=app.pending_answer.as_ref().and_then(|p|p.preliminary.as_ref().map(|d|d.1.clone())).or_else(||app.captions.last().map(|d|d.1.clone())).unwrap_or_default();
                println!("{mode} TTS {:?} {}",end.elapsed(),answer.chars().take(82).collect::<String>());did_speak=true;
            }
            if !heard && let Some(elapsed)=app.first_audio {
                println!("{mode} HEARD {:?}",elapsed);heard=true;
            }
            if !completed && app.pending_answer.is_none(){
                completed=true;
                println!("{mode} answer {:?} {} {}",end.elapsed(),app.notice.replace(&app.settings.key,"[redacted]"),app.history.last().map(|t| t.answer.replace(&app.settings.key,"[redacted]").chars().take(75).collect::<String>()).unwrap_or_default());
            }
            if heard && i==1 && app.first_audio.is_some_and(|d|end.elapsed()>d+Duration::from_secs(5)) {
                if app.speaking_cancel.is_some(){app.stop_speech();}
                app.speech=false;
            }
            if completed && app.speaking_worker.is_none(){break;}
            ensure!(end.elapsed()<Duration::from_secs(50),"timed out");
            thread::sleep(Duration::from_millis(4));
        }
        ensure!(heard,"未测到首音");
        app.speech=true;
    }
    Ok(())
}
