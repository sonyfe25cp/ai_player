use super::*;
use crate::desktop::providers::Models;
use azeroth_companion::{
    memory::Memory,
    model,
    pi::{Action, Choice, Interest},
};

fn sample(r: &mut Rhythm, start: Instant, from: u64, to: u64, key: &str) {
    for i in from..=to {
        r.observe(start + Duration::from_secs(i), key.into(), false);
    }
}

const MUSIC: &str = "闲聊·音乐";
const INVITE: &str = "旅途上你更喜欢爵士还是民谣？";

impl Companion {
    pub(in crate::desktop::companion) fn replay_opening(&mut self, b: &Binding, q: &str) {
        let now = Instant::now();
        open(self, b, now, INVITE);
        self.start_dialogue(b, q, false, now);
        self.record_online(b, q, "磁带转动的声音，听着也很亲切。");
    }
}

pub(super) fn open(c: &mut Companion, b: &Binding, when: Instant, line: &str) {
    let d = &mut c.initiative;
    d.enabled = true;
    d.bind(&b.scope);
    d.spoke(when, line);
    d.delivered(
        when,
        &ConversationSeed {
            topic: "音乐".into(),
            key: MUSIC.into(),
            off_game: true,
            tentative: false,
            priority: 61,
            kind: "interest",
            hint: None,
            nearby: false,
            reason: "音乐".into(),
        },
        line,
    );
}

#[test]
fn first_completed_reply_is_scoped_deduplicated_and_resettable() -> Result<()> {
    let mut c = Companion::new();
    c.profile = "测试档案".into();
    c.saved = Some(Memory::in_memory()?);
    let b = c.binding(model::GAME, "A");
    let other = c.binding(model::GAME, "B");
    let t = Instant::now();
    let q = "嗯，我很喜欢爵士。";
    open(&mut c, &b, t, INVITE);
    c.initiative.interrupt(); // push-to-talk interrupts playback
    c.start_dialogue(&b, q, false, t);
    let ctx =
        |c: &Companion, b: &Binding, query: &str| c.context("A", b, query, None, true, &[]).memory;
    assert!(ctx(&c, &b, q).contains(INVITE));
    c.context("A", &b, q, None, true, &[])
        .decision
        .unwrap()
        .record(Choice {
            interest: Interest::High,
            action: Action::Deepen,
        });
    assert!(!ctx(&c, &b, "").contains(INVITE));
    assert!(!ctx(&c, &b, "下一步去哪里？").contains(INVITE));
    assert!(!ctx(&c, &other, q).contains(INVITE));
    assert_eq!(c.notebook(&b).feedback().topic_score(MUSIC), 0);
    c.record_online(&b, q, "我也很喜欢即兴那部分。");
    c.complete_reply(&b, q, "重放", None);
    assert!(!ctx(&c, &b, q).contains(INVITE));
    c.use_saved = true;
    assert_eq!(c.notebook(&b).feedback().topic_score(MUSIC), 8);
    assert_eq!(c.notebook(&other).feedback().topic_score(MUSIC), 0);
    c.clear_session();
    assert_eq!(c.notebook(&b).feedback().topic_score(MUSIC), 0);
    c.use_saved = true;
    assert_eq!(c.notebook(&b).feedback().topic_score(MUSIC), 8);
    c.show_notes(&b);
    assert!(c.notes.as_ref().unwrap().feedback.join("").contains("音乐"));
    c.clear_feedback(&b)?;
    assert!(c.notebook(&b).feedback().summary().is_empty());
    assert!(
        c.notebook(&b)
            .context("上次聊的是什么？", &[])
            .contains("爵士")
    );
    Ok(())
}

#[test]
fn only_a_stable_uninterrupted_question_earns_one_weak_silence_signal() {
    let start = Instant::now();
    let at = |n| start + Duration::from_secs(n);
    for action in 0..10 {
        let mut c = Companion::new();
        let b = c.binding(model::GAME, "A");
        let line = if action == 1 {
            "一听前奏就想起那段路。"
        } else {
            INVITE
        };
        open(&mut c, &b, start, line);
        let d = &mut c.initiative;
        if action != 2 {
            sample(&mut d.rhythm, start, 0, 180, "山谷");
        }
        match action {
            0..=2 => (),
            3 => d.suspend_silence(),
            4 => d.disable(),
            5 => d.bind(&Scope::new(model::GAME, "别的角色", "A")),
            6 => {
                d.submit(at(5), &b.scope, "继续说");
                d.abandon_reply();
            }
            7 => d.submit(at(8), &b.scope, "这个任务怎么做？"),
            8 => d.learn = false,
            _ => d.rhythm.focus(at(179)),
        }
        c.expire_opening(&b, at(179));
        assert!(c.notebook(&b).feedback().summary().is_empty());
        c.expire_opening(&b, at(180));
        c.expire_opening(&b, at(185));
        let book = c.notebook(&b);
        assert_eq!(book.feedback().topic_score(MUSIC), 0);
        if action == 0 {
            assert_eq!(book.feedback().moment_score(ChatMoment::Settled), -2);
            assert_eq!(book.feedback().pace(), 1);
            assert!(c.initiative.waiting());
        } else {
            assert!(book.feedback().summary().is_empty(), "case {action}");
        }
    }
}

#[test]
fn short_replies_reduce_frequency_and_engagement_can_restore_it() {
    let mut c = Companion::new();
    let b = c.binding(model::GAME, "A");
    let start = Instant::now();
    let pace = |c: &Companion| Pace::for_chat(&c.initiative, &c.notebook(&b), start);
    for (q, interest, cap, gap) in [
        ("嗯。", Interest::Low, 2, 600),
        ("知道了", Interest::Low, 1, 1800),
        ("展开说说吧", Interest::High, 4, 180),
    ] {
        open(&mut c, &b, start, INVITE);
        c.start_dialogue(&b, q, false, start);
        let ctx = c.context("A", &b, q, None, false, &[]);
        assert!(ctx.memory.contains("自主") && !ctx.memory.contains("接话方式"));
        ctx.decision.unwrap().record(Choice {
            interest,
            action: Action::Share,
        });
        c.record_online(&b, q, "好呀。");
        let p = pace(&c);
        assert_eq!((p.limit, p.gap.as_secs()), (cap, gap));
        assert!(c.initiative.attempts.is_empty());
    }
    open(&mut c, &b, start, INVITE);
    c.start_dialogue(&b, "换个话题吧", false, start);
    c.context("A", &b, "换个话题吧", None, false, &[])
        .decision
        .unwrap()
        .record(Choice {
            interest: Interest::Low,
            action: Action::Shift,
        });
    c.record_online(&b, "换个话题吧", "好。");
    assert!(c.notebook(&b).feedback().topic_score(MUSIC) < -8);
    c.initiative.learn = false;
    assert_eq!(pace(&c).limit, 4);
    c.initiative.limit = 1;
    assert_eq!(pace(&c).limit, 1);
}

#[test]
fn learned_interests_are_evidence_for_pi_without_removing_other_options() -> Result<()> {
    let mut c = Companion::new();
    let b = c.binding(model::GAME, "A");
    let start = Instant::now();
    let at = |n| start + Duration::from_secs(n);
    c.initiative.bind(&b.scope);
    c.initiative.rhythm.player(start);
    c.record(&b, "我喜欢听音乐。", "好。");
    c.record(&b, "我喜欢喝咖啡。", "好。");
    let pick = |c: &Companion| c.candidates(&b, &c.notebook(&b), &[], start);
    assert_eq!(pick(&c).len(), 2);
    let other = "闲聊·美食";
    for id in ["1", "2", "3"] {
        c.session.record_feedback(
            &b.scope,
            id,
            other,
            ChatMoment::Exploring,
            ChatReaction::Engaged,
        )?;
    }
    let book = c.notebook(&b);
    let packet = c
        .initiative
        .opportunity(
            start,
            &book,
            pick(&c),
            "",
            Pace::for_chat(&c.initiative, &book, start),
        )
        .unwrap();
    let input: Value = serde_json::from_str(&packet.payload)?;
    let options = input["options"].as_array().unwrap();
    assert_eq!(options.len(), 2);
    assert!(
        options
            .iter()
            .any(|o| o["topic"] == "美食" && o["liked"] == "positive")
    );
    assert!(
        options
            .iter()
            .any(|o| o["topic"] == "音乐" && o.get("liked").is_none())
    );
    c.initiative.outside = false;
    assert!(pick(&c).is_empty());
    c.initiative.outside = true;
    let r = &mut c.initiative.rhythm;
    sample(r, start, 0, 96, "森林");
    assert_eq!(r.moment(at(96)), ChatMoment::AfterTalk);
    sample(r, start, 97, 160, "平原");
    assert_eq!(r.moment(at(160)), ChatMoment::Exploring);
    sample(r, start, 161, 420, "平原");
    assert_eq!(r.moment(at(420)), ChatMoment::Settled);
    let book = c.notebook(&b);
    let p = |n| Pace::for_chat(&c.initiative, &book, at(n));
    assert!(p(160).score > 0);
    assert_eq!(p(420).score, 0);
    c.session.record_feedback(
        &b.scope,
        "4",
        other,
        ChatMoment::Settled,
        ChatReaction::Brief,
    )?;
    let slow = Pace::for_chat(&c.initiative, &c.notebook(&b), at(420));
    assert!(
        c.initiative
            .rhythm
            .ready(at(420), Some(start), 1, 4)
            .is_ok()
    );
    assert!(
        c.initiative
            .rhythm
            .ready_at_pace(at(420), Some(start), 1, slow)
            .is_err()
    );
    Ok(())
}

#[test]
fn settled_scene_focus_voice_and_an_unanswered_opening_have_separate_gates() {
    let mut r = Rhythm::default();
    let start = Instant::now();
    let at = |n| start + Duration::from_secs(n);
    r.player(start);
    sample(&mut r, start, 0, 46, "森林");
    assert!(r.ready(at(30), None, 0, 4).is_err());
    assert!(r.ready(at(46), None, 0, 4).is_ok());
    sample(&mut r, start, 47, 76, "森林");
    assert!(r.ready(at(76), None, 0, 4).is_ok());
    r.focus(at(76));
    sample(&mut r, start, 77, 91, "森林");
    assert!(r.ready(at(91), None, 0, 4).is_err());
    r.busy(at(92));
    sample(&mut r, start, 92, 170, "森林");
    assert!(r.ready(at(170), None, 0, 4).is_ok());
    assert!(r.reserve(&["森林/音乐".into()], at(170)));
    sample(&mut r, start, 171, 640, "森林");
    assert!(
        !r.reserve(&["森林/音乐".into()], at(640)),
        "略或失败不按时钟重试"
    );
    sample(&mut r, start, 641, 690, "城镇");
    assert!(r.ready(at(690), Some(at(170)), 1, 4).is_ok());
    r.spoke(at(690), "平时也听民谣吗？");
    sample(&mut r, start, 691, 970, "城镇");
    assert!(r.ready(at(970), Some(at(690)), 2, 4).is_err());
    r.player(at(971));
    sample(&mut r, start, 971, 1050, "城镇");
    assert!(r.ready(at(1050), Some(at(690)), 2, 4).is_ok());
    assert!(r.ready(at(1050), Some(at(1000)), 2, 4).is_err());
    assert!(r.ready(at(1050), Some(at(690)), 4, 4).is_err());
    assert!(r.ready(at(1080), None, 0, 4).is_err(), "采集过期不能开口");
}

#[test]
fn camera_motion_alone_cannot_reopen_a_known_scene() {
    let now = Instant::now();
    let mut r = Rhythm::default();
    sample(&mut r, now, 0, 7, "地图一|17级");
    assert!(r.may_compare(now + Duration::from_secs(7)));
    r.visual = Some((now + Duration::from_secs(7), r.scene.clone()));
    sample(&mut r, now, 8, 630, "地图一|17级");
    assert!(!r.may_compare(now + Duration::from_secs(630)));
    assert!(!r.playing(now + Duration::from_secs(630)));
    sample(&mut r, now, 631, 639, "地图二|17级");
    assert!(r.may_compare(now + Duration::from_secs(639)));
    assert!(r.playing(now + Duration::from_secs(639)));
    r.focus(now + Duration::from_secs(639));
    assert!(!r.may_compare(now + Duration::from_secs(640)));
}

#[test]
fn topic_scope_quiet_and_unhelpful_text_are_enforced() {
    let now = Instant::now();
    let mut c = Companion::new();
    let b = c.binding(model::GAME, "A");
    c.initiative.bind(&b.scope);
    c.initiative.rhythm.player(now);
    c.record(&b, "我喜欢听音乐。", "好呀。");
    assert!(!c.notebook(&b).context("", &["西部荒野"]).contains("听音乐"));
    let pick = |c: &Companion| {
        c.candidates(&b, &c.notebook(&b), &[], now)
            .into_iter()
            .next()
    };
    assert!(pick(&c).unwrap().off_game);
    c.initiative.outside = false;
    assert!(pick(&c).is_none());
    c.initiative.outside = true;
    c.record(&b, "只聊游戏。", "好。");
    assert!(pick(&c).is_none());
    c.record(&b, "可以聊点游戏外的。", "好。");
    assert!(pick(&c).is_some());
    c.record(&b, "别主动聊天了。", "我先安静。");
    assert!(pick(&c).is_none());
    c.record(&b, "可以主动说话了。", "好。");
    assert!(pick(&c).is_some());
    for line in [
        "略。",
        "你现在在赤脊山。",
        "下一步打算干什么？",
        "先聊什么？之后去哪？",
        "联系方式是什么",
        "{工具结果}",
        "先看这里\n再说一句",
    ] {
        assert!(!quality(line, true), "{line}");
    }
    assert!(!quality("现实里也经常跑步吗？", false));
    assert!(quality("这段吉他前奏，一响就有在路上的感觉。", true));
}

#[test]
fn foreground_wins_over_late_lines_and_unspoken_topics_spend_no_cooldown() -> Result<()> {
    for action in 0..5 {
        let mut c = Companion::new();
        let b = c.binding(model::GAME, "A");
        let book = c.notebook(&b);
        let d = &mut c.initiative;
        d.enabled = true;
        d.bind(&b.scope);
        let seed = music_seed();
        let key = seed.key.clone();
        let (tx, rx) = mpsc::channel();
        let now = Instant::now();
        d.begin(
            now,
            b.scope.clone(),
            d.opportunity(
                now,
                &book,
                vec![seed],
                "赤脊山",
                Pace::for_chat(d, &book, now),
            )
            .unwrap(),
            egui::Context::default(),
            move |_, _| {
                rx.recv_timeout(Duration::from_secs(2))?;
                Ok(("[1]小路一拐弯，就能撞见一整片晚霞。".into(), Some(12)))
            },
        );
        match action {
            0 => d.cancel(),
            1 => d.disable(),
            2 => d.bind(&Scope::new(model::GAME, "另一个角色", "A")),
            3 => d.outside = false,
            _ => d.silent = true,
        }
        let _ = tx.send(());
        while d.running() {
            assert!(d.take_line(Instant::now(), &b.scope).is_none());
            assert!(now.elapsed() < Duration::from_secs(3));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(d.attempts.len(), 1);
        assert!(!c.recent(&b, &key, 3600));
    }
    Ok(())
}

#[tokio::test]
async fn real_pi_uses_one_lean_request_and_a_short_answer_can_refer_to_the_opening() -> Result<()> {
    use axum::{Json, Router, routing::post};
    use tokio::{net::TcpListener, sync::mpsc::unbounded_channel, time::timeout};
    let server = TcpListener::bind("127.0.0.1:0").await?;
    let mut app = App::new();
    app.speech = false;
    app.models = Models::new(true);
    app.settings = assistant::Settings {
        endpoint: format!("http://{}", server.local_addr()?),
        model: "mock".into(),
        key: String::new(),
    };
    let (tx, mut rx) = unbounded_channel();
    const LINE: &str = "有些老歌，只要前奏一响，就能把人带回很久以前。";
    let gateway=Router::new().route("/v1/chat/completions",post(move|Json(body):Json<Value>|{
        let tx=tx.clone();
        async move {
            let text = if body["max_tokens"] == 96 { "[2]有些老歌，只要前奏一响，就能把人带回很久以前。" }
                else if body.to_string().contains("等我打完这波") { "[-静]" }
                else { "[+深]爵士的即兴好像在轮流接话。" };
            tx.send(body).unwrap();
            Json(json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":text}}],"usage":{"total_tokens":312}}))
        }
    }));
    let task = tokio::spawn(async move { axum::serve(server, gateway).await.unwrap() });
    let ui = egui::Context::default();
    app.companion.profile = "不传角色名".into();
    app.companion.saved = Some(Memory::in_memory()?);
    let b = app.comment_binding();
    let now = Instant::now();
    let past = now - Duration::from_secs(120);
    app.companion
        .record(&b, "我喜欢听音乐。", "之前那一句不应出现在闲聊请求里。");
    app.companion
        .record(&b, "我想攒钱买马。", "未授权的原始回答。");
    let d = &mut app.companion.initiative;
    d.bind(&b.scope);
    d.rhythm.player(past);
    sample(&mut d.rhythm, past, 0, 120, "赤脊山|17级");
    app.consider_chat(&ui, now);
    assert!(!app.companion.initiative.running(), "未开启不能发送闲聊");
    app.companion.initiative.enabled = true;
    app.consider_chat(&ui, now);
    assert!(app.companion.initiative.running());
    let body = timeout(Duration::from_secs(6), rx.recv()).await?.unwrap();
    let data: Value = serde_json::from_str(body["messages"][1]["content"].as_str().unwrap())?;
    assert_eq!(data["options"][0]["kind"], "goal");
    assert_eq!(data["options"][1]["off_game"], true);
    assert_eq!(data["options"][1]["topic"], "音乐");
    assert!(data.get("scene").is_none());
    assert_eq!(body["max_tokens"], 96);
    for word in [
        "不传角色名",
        "我喜欢听音乐。",
        "之前那一句",
        "赤脊山",
        "image_url",
    ] {
        assert!(!body.to_string().contains(word));
    }
    timeout(Duration::from_secs(5), async {
        while app.companion.initiative.running() {
            app.consider_chat(&ui, Instant::now());
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
    })
    .await?;
    assert_eq!(app.captions.last().map(|v| v.1.as_str()), Some(LINE));
    assert!(app.companion.recent(&b, "闲聊·音乐", 3600));
    assert!(!app.companion.recent(&b, "闲聊·坐骑", 3600));
    assert_eq!(app.companion.initiative.tokens, 312);
    assert!(app.companion.initiative.waiting());
    assert!(app.history.is_empty());
    assert!(
        !app.companion
            .notebook(&b)
            .context("还记得吗", &[])
            .contains(LINE)
    );
    app.player_talked("是啊", false);
    let ctx = |b: &Binding, q: &str| app.companion.context("mock", b, q, None, false, &[]).memory;
    assert!(ctx(&b, "是啊").contains(LINE));
    assert!(!ctx(&b, "").contains(LINE));
    let other = app.companion.binding(model::GAME, "B");
    assert!(!ctx(&other, "是啊").contains(LINE));
    app.companion.remember("接着聊聊那首歌。");
    assert!(
        !app.companion
            .context("mock", &b, "是啊", None, false, &[])
            .memory
            .contains(LINE)
    );
    assert!(rx.try_recv().is_err());

    // A committed response can use the existing foreground call to continue
    // an off-game conversation, even with automatic screenshots enabled.
    open(&mut app.companion, &b, Instant::now(), INVITE);
    app.auto_attach = true;
    app.companion.tools = true;
    app.session = Some(crate::desktop::Session::synthetic_image(
        image::RgbaImage::new(480, 272),
        Duration::ZERO,
    ));
    app.ask(&ui, "展开说说吧".into(), None);
    let _capture = app.session.take();
    let reply = timeout(Duration::from_secs(6), rx.recv()).await?.unwrap();
    let prompt = reply.to_string();
    assert!(prompt.contains("深入一层") && prompt.contains(INVITE));
    assert!(!prompt.contains("image_url") && reply.get("tools").is_none());
    timeout(Duration::from_secs(6), async {
        while app.pending_answer.is_some() {
            app.poll(&ui);
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
    })
    .await?;
    assert_eq!(app.companion.notebook(&b).feedback().topic_score(MUSIC), 8);
    assert_eq!(app.captions.last().unwrap().1, "爵士的即兴好像在轮流接话。");
    let count = app.captions.len();
    app.pause_for_warning(Instant::now());
    app.ask(&ui, "等我打完这波".into(), None);
    let body = timeout(Duration::from_secs(6), rx.recv()).await?.unwrap();
    assert_eq!(body["max_tokens"], 160);
    let prompt = body.to_string();
    assert!(
        prompt.contains("近期有血蓝预警")
            && prompt.contains("轮流接话")
            && !prompt.contains("[+深]爵士")
    );
    timeout(Duration::from_secs(6), async {
        while app.pending_answer.is_some() {
            app.poll(&ui);
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
    })
    .await?;
    assert_eq!(app.captions.len(), count + 1);
    assert_eq!(app.captions.last().unwrap().1, "等我打完这波");
    assert!(app.history.is_empty() && app.pending_caption.is_none());
    assert!(app.notice.contains("保持安静"));
    assert!(app.companion.initiative.flow.holding(Instant::now()));
    app.player_talked("接着讲", false);
    let resume = app
        .companion
        .context("mock", &b, "接着讲", None, false, &[])
        .memory;
    assert!(resume.contains("轮流接话") && resume.contains("等我打完这波"));
    assert!(!resume.contains("[-静]") && !resume.contains("暂时保持安静"));
    assert!(rx.try_recv().is_err());
    task.abort();
    Ok(())
}
