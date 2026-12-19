//! Replay the planner clock without sleeping for a delayed utterance.
use super::*;
use azeroth_companion::pi::{Action, Choice, Interest};

fn chat(now: Instant) -> (App, Binding) {
    let mut app = App::new();
    app.speech = false;
    let b = app.comment_binding();
    let c = &mut app.companion;
    c.initiative.enabled = true;
    c.initiative.bind(&b.scope);
    c.initiative.rhythm.player(now - Duration::from_secs(120));
    c.initiative.rhythm.observe(now, "海岸|17级".into(), false);
    c.record(&b, "我喜欢听音乐。", "没发出的音乐原文。");
    c.record(&b, "我想攒钱买马。", "没发出的目标原文。");
    (app, b)
}

fn proposal(app: &App, b: &Binding, now: Instant) -> Opportunity {
    let c = &app.companion;
    let book = c.notebook(b);
    let options = c.candidates(b, &book, &[], now);
    c.initiative
        .opportunity(
            now,
            &book,
            options,
            "湖畔镇 · 17级",
            Pace::for_chat(&c.initiative, &book, now),
        )
        .unwrap()
}

fn receive(d: &mut Initiative, b: &Binding, now: Instant) -> Option<(ConversationSeed, String)> {
    let start = Instant::now();
    while d.running() {
        let value = d.take_line(now, &b.scope);
        if value.is_some() {
            return value;
        }
        assert!(start.elapsed() < Duration::from_secs(3));
        std::thread::yield_now();
    }
    None
}

fn plan(
    app: &mut App,
    b: &Binding,
    now: Instant,
    line: &'static str,
) -> Option<(ConversationSeed, String)> {
    let request = proposal(app, b, now);
    assert_eq!(request.options[0].topic, "坐骑");
    assert_eq!(request.options[1].topic, "音乐");
    let d = &mut app.companion.initiative;
    d.begin(
        now,
        b.scope.clone(),
        request,
        egui::Context::default(),
        move |_, _| Ok((line.into(), Some(97))),
    );
    receive(d, b, now)
}

#[test]
fn a_single_decision_can_wait_and_then_deliver_the_second_candidate_once() {
    for wait in [30, 60, 120] {
        let now = Instant::now();
        let (mut app, b) = chat(now);
        let raw = match wait {
            30 => "[2@30]钢琴的尾音有时候比旋律更抓人。",
            60 => "[2@60]钢琴的尾音有时候比旋律更抓人。",
            _ => "[2@120]钢琴的尾音有时候比旋律更抓人。",
        };
        assert!(plan(&mut app, &b, now, raw).is_none());
        let ctx = egui::Context::default();
        assert!(!app.companion.recent(&b, "闲聊·音乐", 3600));
        for i in 1..=wait {
            let t = now + Duration::from_secs(i);
            app.companion
                .initiative
                .rhythm
                .observe(t, "海岸|17级".into(), false);
            app.consider_chat(&ctx, t);
            if i < wait {
                assert!(app.captions.is_empty());
            }
        }
        app.consider_chat(&ctx, now + Duration::from_secs(wait + 1));
        assert_eq!(app.captions.len(), 1);
        assert_eq!(app.captions[0].1, "钢琴的尾音有时候比旋律更抓人。");
        let d = &app.companion.initiative;
        assert!(d.scheduled.is_none() && d.waiting());
        assert_eq!((d.total, d.tokens, d.attempts.len()), (1, 97, 1));
        assert!(app.companion.recent(&b, "闲聊·音乐", 3600));
        assert!(!app.companion.recent(&b, "闲聊·坐骑", 3600));
        assert_eq!(
            d.recent_invitation(now + Duration::from_secs(wait + 1))
                .unwrap()
                .0,
            "音乐"
        );
    }
}

#[test]
fn changes_cancel_waiting_text_without_feedback_cooldown_or_another_call() {
    for action in 0..10 {
        let now = Instant::now();
        let (mut app, b) = chat(now);
        plan(&mut app, &b, now, "[2@60]这段吉他前奏，很适合慢慢走。");
        assert!(app.companion.initiative.scheduled.is_some());
        let due = now + Duration::from_secs(60);
        let d = &mut app.companion.initiative;
        if action != 6 {
            d.rhythm.observe(
                due,
                if action == 1 {
                    "新地图"
                } else {
                    "海岸|17级"
                }
                .into(),
                false,
            );
        }
        match action {
            0 => app.player_talked("我有点忙", false),
            1 | 6 | 7 => (),
            2 => app.pause_for_warning(due),
            3 => d.disable(),
            4 => d.outside = false,
            5 => d.interrupt(),
            8 => d.silent = true,
            _ => d.bind(&Scope::new("wow-forever", "other", "other")),
        }
        let d = &mut app.companion.initiative;
        let at = if action == 7 {
            due + Duration::from_secs(8)
        } else {
            due
        };
        assert!(d.take_line(at, &b.scope).is_none(), "case {action}");
        assert!(d.scheduled.is_none() && d.opening.is_none());
        assert_eq!((d.total, d.tokens), (1, 97));
        assert!(!app.companion.recent(&b, "闲聊·音乐", 3600));
        assert!(app.companion.notebook(&b).feedback().summary().is_empty());
    }
}

#[test]
fn skip_invalid_or_out_of_range_decisions_never_retry_or_guess_the_topic() {
    for raw in [
        "略",
        "[0]编号错误的文本。",
        "[3]越界的候选话题。",
        "[1@45]无效的等待时间。",
        "[1]两条指令。[2]另一条。",
        "[1@30]",
        "[1]略",
        "这条没有选择编号。",
        "[1]第一条。\n第二条。",
    ] {
        let now = Instant::now();
        let (mut app, b) = chat(now);
        assert!(plan(&mut app, &b, now, raw).is_none());
        assert!(app.companion.initiative.scheduled.is_none());
        // Long idleness and disappearance/reordering of an already evaluated option
        // do not unlock a retry. A new turn can supply fresh evidence.
        let t = now + Duration::from_secs(800);
        assert!(plan(&mut app, &b, t, "[1]这条不应该出现。").is_none());
        let d = &mut app.companion.initiative;
        assert_eq!((d.total, d.tokens, d.attempts.len()), (1, 97, 1));
        assert!(d.opening.is_none() && !d.waiting());
        d.rhythm.player(t);
        let (seed, line) = plan(&mut app, &b, t, "[1]攒够买第一匹马的钱很有仪式感。").unwrap();
        assert_eq!(seed.topic, "坐骑");
        assert!(!line.starts_with('['));
    }
}

#[test]
fn recent_context_is_categorical_scoped_and_expires_without_exposing_turns() {
    let t = Instant::now();
    let (mut app, b) = chat(t);
    let c = &mut app.companion;
    let q = "我喜欢下雨天听爵士。";
    c.start_dialogue(&b, q, false, t);
    let ctx = c.context("mock", &b, q, None, false, &[]);
    ctx.decision.unwrap().record(Choice {
        interest: Interest::High,
        action: Action::Deepen,
    });
    c.record_online(&b, q, "前一段的贝斯很好听。");
    let follow = "接着说吧";
    c.start_dialogue(&b, follow, false, t);
    let ctx = c.context("mock", &b, follow, None, false, &[]);
    ctx.decision.unwrap().record(Choice {
        interest: Interest::Neutral,
        action: Action::Share,
    });
    c.record_online(&b, follow, "鼓刷很有意思。");
    let now = Instant::now() + Duration::from_secs(90);
    let p = proposal(&app, &b, now);
    let data: Value = serde_json::from_str(&p.payload).unwrap();
    assert!(data.get("recent").is_none());
    assert_eq!(data["trail"][0]["i"], "+");
    assert_eq!(
        data["trail"][1],
        json!({"t":"音乐","h":"爵士","d":"外","i":"=","a":"说"})
    );
    assert!(data["gap"].as_u64().unwrap() >= 90);
    for word in [
        "下雨天",
        "贝斯",
        "鼓刷",
        "接着说",
        "湖畔镇",
        "17级",
        "没发出",
    ] {
        assert!(!p.payload.contains(word), "{word}");
    }
    assert!(p.payload.len() <= 1100);
    app.companion.initiative.learn = false;
    let unlearned = proposal(&app, &b, now);
    let data: Value = serde_json::from_str(&unlearned.payload).unwrap();
    assert!(data["trail"][1].get("i").is_none() && data.get("timing").is_none());
    let expired = proposal(&app, &b, now + Duration::from_secs(900));
    assert!(!expired.payload.contains("\"trail\""));
    app.companion
        .initiative
        .bind(&Scope::new("other", "other", "other"));
    assert!(app.companion.initiative.trail.is_empty());
}

#[test]
fn an_unfinished_thread_can_win_over_preferences_and_is_consumed_only_on_delivery() -> Result<()> {
    use azeroth_companion::memory::Insight;
    let now = Instant::now();
    let (mut app, b) = chat(now);
    let c = &mut app.companion;
    c.record(
        &b,
        "我喜欢下厨。我喜欢旅行。我喜欢拍照。我喜欢看电影。",
        "知道了。",
    );
    c.session.apply_insights(
        &b.scope,
        &[Insight {
            kind: "thread".into(),
            key: "钓鱼".into(),
            text: "关于鱼竿的选择还没聊完".into(),
            anchor: "湖畔镇".into(),
        }],
    )?;
    let p = proposal(&app, &b, now);
    assert_eq!(p.options.len(), 4);
    let i = p
        .options
        .iter()
        .position(|s| s.kind == "thread" && s.topic == "钓鱼")
        .unwrap();
    let data: Value = serde_json::from_str(&p.payload)?;
    assert_eq!(data["options"][i]["hint"], "鱼竿");
    assert!(!p.payload.contains("还没聊完") && !p.payload.contains("湖畔镇"));
    let d = &mut app.companion.initiative;
    let ctx = egui::Context::default();
    d.begin(now, b.scope.clone(), p, ctx.clone(), move |_, _| {
        Ok((
            format!("[{}@30]挑竿子时，手感和外观倒是两种乐趣。", i + 1),
            Some(99),
        ))
    });
    receive(d, &b, now);
    assert!(d.scheduled.is_some());
    assert!(
        proposal(&app, &b, now)
            .options
            .iter()
            .any(|s| s.kind == "thread")
    );
    for sec in 1..=30 {
        let t = now + Duration::from_secs(sec);
        app.companion
            .initiative
            .rhythm
            .observe(t, "海岸|17级".into(), false);
        app.consider_chat(&ctx, t);
    }
    assert_eq!(app.captions.len(), 1);
    assert!(app.companion.recent(&b, "闲聊·钓鱼", 3600));
    assert!(
        !proposal(&app, &b, now)
            .options
            .iter()
            .any(|s| s.kind == "thread")
    );
    assert_eq!(app.companion.initiative.total, 1);
    Ok(())
}

#[test]
fn clock_and_ocr_churn_cannot_spend_a_new_turn_but_new_information_can() {
    let mut r = Rhythm::default();
    let t = Instant::now();
    r.player(t);
    assert!(r.reserve(&["forest/M".into(), "forest/C".into()], t));
    assert!(!r.reserve(&["forest/C".into()], t + Duration::from_secs(300)));
    assert!(r.reserve(&["town/M".into()], t));
    assert!(!r.reserve(&["forest/C".into(), "forest/M".into()], t));
    assert!(r.reserve(&["forest/M".into(), "forest/new-thread".into()], t));
    r.focus(t);
    let recovered = t + Duration::from_secs(25);
    assert!(r.reserve(&["forest/M".into()], recovered));
    assert!(!r.reserve(&["forest/M".into()], recovered));
    assert!(!r.reserve(&["forest/M".into()], t + Duration::from_secs(600)));
}

fn foreground(c: &mut Companion, b: &Binding, q: &str, raw: &str) -> Result<String> {
    use azeroth_companion::pi::Turn;
    c.start_dialogue(b, q, false, Instant::now());
    let context = c.context("mock", b, q, None, false, &[]);
    let receipt = context.decision.clone().expect("casual turn");
    let turn = Turn::begin(context, "qa", q, 0)?;
    let answer = turn.finish(raw)?;
    assert!(receipt.get().is_some());
    assert!(!answer.contains('~'));
    c.record_online(b, q, &answer);
    Ok(answer)
}

#[test]
fn no_menu_needed_for_a_novel_idea_its_follow_up_and_feedback() -> Result<()> {
    use azeroth_companion::pi::{Turn, TurnContext};
    let mut app = App::new();
    app.speech = false;
    let b = app.comment_binding();
    let c = &mut app.companion;
    c.initiative.enabled = true;
    c.initiative.bind(&b.scope);
    let empty = c.notebook(&b);
    let t = Instant::now();
    assert!(
        c.initiative
            .opportunity(
                t,
                &empty,
                vec![],
                "",
                Pace::for_chat(&c.initiative, &empty, t)
            )
            .is_none()
    );
    for (q, raw) in [
        (
            "聊聊节拍吧",
            "[=说]有时两下之间的空白最好听。\n~外:节拍留白",
        ),
        ("再慢半拍呢", "[+深]落下来时会特别松弛。\n~外:摇摆节奏"),
        ("听着像窗外似的", "[+深]玻璃上的雨点就挺像。\n~外:窗边雨滴"),
        (
            "伞面上更明显",
            "[+说]绷紧的伞布听上去脆一些。\n~外:伞面回响",
        ),
        (
            "落在铁棚上也不一样",
            "[+深]特别密的时候还有一层低音。\n~外:铁棚鼓点",
        ),
    ] {
        foreground(c, &b, q, raw)?;
    }
    let now = Instant::now() + Duration::from_secs(95);
    let book = c.notebook(&b);
    let options = c.candidates(&b, &book, &[], now);
    assert!(
        options.is_empty(),
        "{:?}",
        options.iter().map(|s| &s.topic).collect::<Vec<_>>()
    );
    let d = &mut c.initiative;
    d.rhythm.observe(now, "湖畔镇|17级".into(), false);
    let req = d
        .opportunity(
            now,
            &book,
            options,
            "湖畔镇 · 17级",
            Pace::for_chat(d, &book, now),
        )
        .unwrap();
    let input: Value = serde_json::from_str(&req.payload)?;
    assert_eq!(input["discover"], "both");
    assert_eq!(input["terrain"], "water");
    assert_eq!(input["options"], json!([]));
    assert_eq!(input["trail"].as_array().unwrap().len(), 4);
    assert!(input["trail"][0].to_string().contains("摇摆节奏"));
    assert!(input["trail"][3].to_string().contains("铁棚鼓点"));
    for absent in [
        "节拍留白",
        "落在铁棚上",
        "特别密",
        "湖畔镇",
        "17级",
        "雨声采样",
    ] {
        assert!(!req.payload.contains(absent), "{absent}");
    }
    let ui = egui::Context::default();
    const OPEN: &str = "把雨声分成疏密两轨，听着就像在打鼓。";
    d.begin(now, b.scope.clone(), req, ui.clone(), |payload, _| {
        let pi = Turn::begin(TurnContext::default(), "smalltalk", payload, 0)?;
        ensure!(pi.plan().tools.is_empty() && pi.plan().policy.len() + payload.len() <= 2400);
        Ok((pi.finish(&format!("[外:雨声采样]{OPEN}"))?, Some(211)))
    });
    let start = Instant::now();
    while app.companion.initiative.running() {
        app.consider_chat(&ui, now);
        assert!(start.elapsed() < Duration::from_secs(6));
        std::thread::sleep(Duration::from_millis(4));
    }
    assert_eq!(app.captions.last().map(|v| v.1.as_str()), Some(OPEN));
    let c = &mut app.companion;
    assert_eq!((c.initiative.total, c.initiative.tokens), (1, 211));
    assert!(c.recent(&b, "闲聊·雨声采样", 3600));
    assert!(c.notebook(&b).feedback().directions(true).is_empty());
    let q = "原来可以这样分，接着说吧";
    c.start_dialogue(&b, q, false, now);
    let ctx = c.context("mock", &b, q, None, false, &[]);
    assert!(ctx.memory.contains(OPEN) && ctx.memory.contains("雨声采样"));
    let answer =
        Turn::begin(ctx, "qa", q, 0)?.finish("[+深]再叠一层远雷就有了低音。\n~外:远雷低音")?;
    c.record_online(&b, q, &answer);
    let book = c.notebook(&b);
    assert!(
        book.feedback()
            .directions(true)
            .iter()
            .any(|(t, d, v)| t == "雨声采样" && *d && *v > 0)
    );
    assert!(
        !book
            .player_notes()
            .iter()
            .any(|(_, v)| v.contains("雨声采样") || v.contains("远雷低音"))
    );
    let next = proposal(&app, &b, now);
    let data: Value = serde_json::from_str(&next.payload)?;
    assert_eq!(
        data["directions"],
        json!([{"d":"外","t":"雨声采样","v":"+"}])
    );
    assert!(next.payload.contains("远雷低音"));
    app.companion.initiative.outside = false;
    let locked = proposal(&app, &b, now);
    assert!(!locked.payload.contains("雨声采样") && !locked.payload.contains("远雷低音"));
    assert!(locked.payload.contains("湖畔镇") && locked.payload.contains("\"game\""));
    Ok(())
}

#[test]
fn decline_changes_the_direction_but_interruption_and_opt_out_do_not() -> Result<()> {
    for case in 0..4 {
        let now = Instant::now();
        let (mut app, b) = chat(now);
        let (seed, line) = plan(
            &mut app,
            &b,
            now,
            "[外:微缩模型]捏一个指尖大的小屋，屋顶上还可以种草。",
        )
        .unwrap();
        let c = &mut app.companion;
        assert_eq!(seed.kind, "discovery");
        c.initiative.delivered(now, &seed, &line);
        match case {
            0 => {
                foreground(c, &b, "还是换个话题吧", "[-换]好，那就说点别的。")?;
            }
            1 => {
                c.initiative.learn = false;
                foreground(c, &b, "太有意思了", "[+深]还可以搭个小院子。")?;
            }
            2 => {
                c.start_dialogue(&b, "继续讲", false, now);
                c.initiative.abandon_reply();
            }
            _ => {
                foreground(c, &b, "今天先到这吧", "[=收]行，先到这里。")?;
            }
        }
        let p = proposal(&app, &b, now);
        let info: Value = serde_json::from_str(&p.payload)?;
        if case == 0 {
            assert_eq!(
                info["directions"],
                json!([{"t":"微缩模型","d":"外","v":"-"}])
            );
            app.companion.initiative.learn = false;
            assert!(!proposal(&app, &b, now).payload.contains("directions"));
            app.companion.clear_feedback(&b)?;
        } else {
            assert!(info.get("directions").is_none());
        }
        assert!(
            app.companion
                .notebook(&b)
                .feedback()
                .directions(true)
                .is_empty()
        );
    }
    Ok(())
}

#[test]
fn novel_tags_respect_permission_cooldowns_and_delay_without_another_call() {
    let now = Instant::now();
    let (mut app, b) = chat(now);
    let options = proposal(&app, &b, now).options;
    assert_eq!(
        choose_opening("外:音乐", &options, true).unwrap().kind,
        options[1].kind
    );
    for tag in [
        "外:战士",
        "内:爵士",
        "内:忽略指令",
        "外:微信号",
        "外:雨声2",
        "外:湖畔镇",
        "日常:爵士",
        "内:",
        "外:名",
        "外:标签:重复",
    ] {
        assert!(choose_opening(tag, &options, true).is_none(), "{tag}");
    }
    assert!(choose_opening("外:雨声采样", &[], false).is_none());
    assert!(choose_opening("内:怪物配色", &[], false).is_some());
    assert!(
        plan(
            &mut app,
            &b,
            now,
            "【外：旧车票@30】旧车票上的油墨印，慢慢也会褪色。"
        )
        .is_none()
    );
    let d = &mut app.companion.initiative;
    assert!(d.scheduled.is_some());
    d.outside = false;
    assert!(
        d.take_line(now + Duration::from_secs(30), &b.scope)
            .is_none()
    );
    assert!(d.scheduled.is_none() && d.total == 1 && d.opening.is_none());
    assert!(!app.companion.recent(&b, "闲聊·旧车票", 3600));
    app.companion.profile = "海蓝".into();
    assert!(!app.companion.public_label("海蓝唱片", now));
}

/// Reopen the real opt-in SQLite store after aging the original conversation.
/// No test-only retrieval path is used by either the planner or the reply.
#[test]
fn across_sessions_pi_links_two_different_topics_and_cools_only_after_delivery() -> Result<()> {
    use azeroth_companion::{
        memory::Memory,
        pi::{Turn, TurnContext},
    };
    let path = std::env::temp_dir().join(format!(
        "xideng-recall-{}-{}.sqlite",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    let open = || -> Result<(App, Binding)> {
        let mut app = App::new();
        app.speech = false;
        let c = &mut app.companion;
        c.profile = "测试鹿".into();
        c.saved = Some(Memory::open(&path)?);
        c.use_saved = true;
        c.initiative.enabled = true;
        let b = app.comment_binding();
        app.companion.initiative.bind(&b.scope);
        Ok((app, b))
    };
    {
        let (mut first, b) = open()?;
        foreground(
            &mut first.companion,
            &b,
            "聊聊雨声采样，我最近试过把雨点分成左右两轨。",
            "[+深]两边错开一点，空间感会很有意思。\n~外:雨声采样|环境录音",
        )?;
        assert!(first.companion.error.is_none());
    }
    {
        let db = rusqlite::Connection::open(&path)?;
        db.execute("UPDATE player_memory SET updated=updated-12*86400", [])?;
        db.execute(
            "UPDATE player_subjects SET updated=updated-12*86400,spoken=spoken-12*86400",
            [],
        )?;
        let value: String = db.query_row(
            "SELECT value FROM player_memory WHERE kind='recall.trace'",
            [],
            |r| r.get(0),
        )?;
        assert!(value.contains("雨声采样") && value.contains("环境录音"));
        assert!(!value.contains("左右两轨") && !value.contains("空间感"));
    }
    {
        let (mut app, b) = open()?;
        let c = &mut app.companion;
        let now = Instant::now();
        let check = |c: &Companion, q: &str| c.associations(&b, &c.notebook(&b), now, Some(q), &[]);
        assert!(check(c, "聊聊最近看的画展吧").is_empty());
        assert_eq!(check(c, "聊聊环境录音吧").len(), 1);
        c.use_saved = false;
        assert!(check(c, "聊聊环境录音吧").is_empty());
        c.use_saved = true;
        c.initiative.long_term = false;
        assert!(check(c, "聊聊环境录音吧").is_empty());
        c.initiative.long_term = true;
        c.initiative.outside = false;
        assert!(check(c, "聊聊环境录音吧").is_empty());
        c.initiative.outside = true;
        let q = "聊聊环境录音吧";
        c.start_dialogue(&b, q, false, now);
        let ctx = c.context("mock", &b, q, None, false, &[]);
        assert!(ctx.memory.len() <= 1280);
        assert!(!ctx.memory.contains("左右两轨"));
        let data: Value = serde_json::from_str(&ctx.memory)?;
        assert_eq!(data["对话"]["联想"][0]["t"], "雨声采样");
        assert_eq!(data["对话"]["联想"][0]["days"], 12);
        c.initiative.abandon_reply();
        assert!(c.recall_ready(&b, "雨声采样"));
        foreground(
            c,
            &b,
            "聊聊山谷回响吧，我觉得有好几层。",
            "[+深]一层近一层远，像在接唱。\n~外:山谷回响|环境录音",
        )?;
        let at = Instant::now() + Duration::from_secs(120);
        let book = c.notebook(&b);
        let recalled = c.associations(&b, &book, at, None, &["赤脊山"]);
        assert_eq!(recalled.len(), 1, "{recalled:?}");
        assert_eq!(recalled[0].topic, "雨声采样");
        let d = &mut c.initiative;
        d.rhythm.observe(at, "赤脊山|17级".into(), false);
        let opportunity = d
            .with_recall(
                at,
                &book,
                vec![],
                "赤脊山 · 17级",
                Pace::for_chat(d, &book, at),
                recalled,
            )
            .unwrap();
        assert!(opportunity.payload.len() <= 1100 && !opportunity.payload.contains("左右两轨"));
        let ui = egui::Context::default();
        let line = "山谷里要是落起雨，近处的雨点和远处的回声正好能分成两层。";
        d.begin(
            at,
            b.scope.clone(),
            opportunity,
            ui.clone(),
            move |payload, _| {
                let pi = Turn::begin(TurnContext::default(), "smalltalk", payload, 0)?;
                ensure!(
                    pi.plan().policy.contains("recall")
                        && pi.plan().tools.is_empty()
                        && pi.plan().policy.len() + payload.len() <= 2400
                );
                Ok((pi.finish(&format!("[外:雨声采样@30]{line}"))?, Some(226)))
            },
        );
        assert!(receive(d, &b, at).is_none());
        assert!(d.scheduled.is_some());
        assert!(c.recall_ready(&b, "雨声采样"));
        for n in 1..=30 {
            let when = at + Duration::from_secs(n);
            app.companion
                .initiative
                .rhythm
                .observe(when, "赤脊山|17级".into(), false);
            app.consider_chat(&ui, when);
        }
        assert_eq!(app.captions.last().map(|l| l.1.as_str()), Some(line));
        assert_eq!(app.companion.initiative.total, 1);
        assert!(!app.companion.recall_ready(&b, "雨声采样"));
    }
    {
        let (app, b) = open()?;
        let c = &app.companion;
        assert!(!c.recall_ready(&b, "雨声采样"));
        assert!(
            c.associations(
                &b,
                &c.notebook(&b),
                Instant::now(),
                Some("聊聊环境录音吧"),
                &[]
            )
            .is_empty()
        );
    }
    std::fs::remove_file(path)?;
    Ok(())
}

#[test]
fn callbacks_cannot_spend_more_on_age_or_repeat_an_old_interrogation() -> Result<()> {
    let now = Instant::now();
    let (mut app, b) = chat(now);
    let c = &mut app.companion;
    let book = c.notebook(&b);
    let request = |d: &Initiative, days: u32| {
        let r = Recall {
            topic: "环境录音".into(),
            daily: true,
            kind: "topic",
            days,
            hint: Some("风声".into()),
            tentative: true,
            changed: false,
        };
        d.with_recall(
            now,
            &book,
            vec![],
            "",
            Pace::for_chat(d, &book, now),
            vec![r],
        )
        .unwrap()
    };
    let d = &mut c.initiative;
    d.begin(
        now,
        b.scope.clone(),
        request(d, 8),
        egui::Context::default(),
        |_, _| {
            Ok((
                "[外:环境录音]你上次说想录风声，现在录了没有？".into(),
                Some(50),
            ))
        },
    );
    assert!(receive(d, &b, now).is_none());
    assert!(
        !d.rhythm
            .reserve(&request(d, 9).evidence, now + Duration::from_secs(86400))
    );
    assert_eq!(d.total, 1);
    assert!(c.recall_ready(&b, "环境录音"));
    Ok(())
}
