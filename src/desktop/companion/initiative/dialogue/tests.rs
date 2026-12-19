use super::super::{App, egui, tests::open};
use super::*;
use azeroth_companion::model;

const INTRO: &str = "路上听歌，你更喜欢爵士还是民谣？";

fn step(c: &mut Companion, b: &Binding, now: Instant, q: &str, a: &str) -> Value {
    decide(c, b, now, q, a, Action::Share)
}

fn decide(c: &mut Companion, b: &Binding, now: Instant, q: &str, a: &str, action: Action) -> Value {
    c.start_dialogue(b, q, false, now);
    let context = c.context("test", b, q, None, true, &[]);
    assert!(context.dialogue.is_some(), "expected chat for {q}");
    assert!(context.voice && !context.tools_enabled && context.observed.is_null());
    assert!(context.memory.len() <= BUDGET);
    let data: Value = serde_json::from_str(&context.memory).unwrap();
    assert_eq!(data["对话"]["自主"], true);
    assert!(data["对话"].get("方式").is_none() && data["对话"].get("可问").is_none());
    context.decision.unwrap().record(Choice {
        interest: Interest::High,
        action,
    });
    c.record_online(b, q, a);
    if !a.is_empty() {
        c.remember(a);
    }
    data["对话"].clone()
}

#[test]
fn carries_the_player_anchor_and_the_immediate_exchange_but_asks_sparingly() {
    let mut c = Companion::new();
    let b = c.binding(model::GAME, "test");
    let t = Instant::now();
    c.record(&b, "我喜欢听钢琴曲。", "嗯。");
    c.record(&b, "我想攒钱买马。", "这周慢慢攒。");
    open(&mut c, &b, t, INTRO);
    let first = step(
        &mut c,
        &b,
        t,
        "嗯，我喜欢爵士里的即兴。",
        "我偏爱贝斯偶尔抢在鼓点前面的那半拍。",
    );
    assert_eq!(first["溪灯开场"], INTRO);
    assert!(first.get("少问").is_none());
    assert!(first["相关记忆"].as_str().unwrap().contains("钢琴"));
    assert!(!first.to_string().contains("买马"));
    let second = step(&mut c, &b, t, "为什么？", "那半拍像给下一句留了个空位。");
    assert_eq!(second["上轮意愿估计"], "积极");
    assert!(second["上轮"]["溪灯"].as_str().unwrap().contains("贝斯"));
    let third = decide(
        &mut c,
        &b,
        t,
        "我小时候听到这里总忍不住打拍子。",
        "节奏一下就把人带进去了。你最先跟上的是哪种声音？",
        Action::Ask,
    );
    assert_eq!(third["轮次"], 3);
    let fourth = step(
        &mut c,
        &b,
        t,
        "是军鼓，我记得特别清楚。",
        "军鼓一落，整段就站稳了。",
    );
    assert_eq!(fourth["刚追问过"], true);
    assert_eq!(fourth["玩家早先说过"], "嗯，我喜欢爵士里的即兴。");
    let fifth = step(&mut c, &b, t, "那你呢？", "我更偏爱鼓刷轻扫的沙沙声。");
    assert!(fifth.get("刚追问过").is_none());
    assert_eq!(fifth["轮次"], 5);
    assert!(fifth.to_string().contains("军鼓"));
    assert_eq!(c.notebook(&b).feedback().topic_score("音乐"), 8);
    assert!(c.initiative.attempts.is_empty());
}

#[test]
fn switching_topics_and_ending_leave_no_stale_chat_or_automatic_prompt() {
    let mut c = Companion::new();
    let b = c.binding(model::GAME, "A");
    let t = Instant::now();
    step(&mut c, &b, t, "聊聊爵士乐吧。", "很喜欢其中的切分节奏。");
    let shift = decide(
        &mut c,
        &b,
        t,
        "不聊这个了，换个话题聊聊摄影。",
        "逆光时的剪影很有层次。",
        Action::Shift,
    );
    // The model sees the original thread until it chooses the shift.
    assert_eq!(shift["主题"], "音乐");
    assert!(shift.to_string().contains("爵士"));
    let again = step(&mut c, &b, t, "你怎么看？", "我喜欢保留暗部的细节。");
    assert_eq!(again["主题"], "拍照");
    assert!(!again.to_string().contains("切分"));
    decide(
        &mut c,
        &b,
        t,
        "先聊到这儿吧。",
        "好，先玩。",
        Action::Finish,
    );
    assert!(c.initiative.flow.holding(t + Duration::from_secs(120)));
    c.start_dialogue(&b, "然后呢", false, t);
    assert!(c.dialogue_context("A", &b, "然后呢", false).is_none());
    assert!(
        !c.context("A", &b, "", None, false, &[])
            .memory
            .contains("逆光")
    );
}

#[test]
fn active_chat_never_masks_game_tasks_or_reuses_an_unfinished_turn() {
    let mut c = Companion::new();
    let b = c.binding(model::GAME, "test");
    let other = c.binding(model::GAME, "other");
    let t = Instant::now();
    for (q, attached) in [
        ("我现在几级？", false),
        ("死亡矿井怎么走？", false),
        ("当前什么职业", false),
        ("我的武器伤害是多少", false),
        ("看看任务追踪", false),
        ("还记得我的计划吗？", false),
        ("然后呢", true),
        ("验证码 1234", false),
        ("这件装备哪个更适合我？", false),
    ] {
        step(&mut c, &b, t, "聊聊音乐。", "听着鼓点很放松。");
        c.start_dialogue(&b, q, attached, t);
        assert!(c.dialogue_context("test", &b, q, false).is_none(), "{q}");
        assert!(!c.text_chat_reply(q));
    }
    step(&mut c, &b, t, "聊聊音乐", "听着鼓点很放松。");
    let q = "为什么？";
    c.start_dialogue(&b, q, false, t);
    assert!(c.dialogue_context("test", &other, q, false).is_none());
    assert!(
        c.dialogue_context("test", &b, "【溪灯事件】换图", false)
            .is_none()
    );
    c.abandon_chat_reply();
    c.record_online(&b, q, "未获授权的迟到回答");
    let valid = step(&mut c, &b, t, "那你呢？", "我喜欢一点低音。");
    assert_eq!(valid["轮次"], 2);
    assert!(!valid.to_string().contains("迟到回答"));
    let last = c.initiative.flow.current.as_ref().unwrap().last;
    c.start_dialogue(&b, q, false, last + LIFE);
    assert!(c.dialogue_context("test", &b, q, false).is_none());
    c.clear_session();
    assert!(c.initiative.flow.current.is_none());
}

#[test]
fn bounded_history_honors_no_questions_even_when_the_player_shares_details() {
    let mut c = Companion::new();
    let b = c.binding(model::GAME, "A");
    let now = Instant::now();
    step(
        &mut c,
        &b,
        now,
        "聊聊音乐，别总是问我。",
        "听音乐时，我会留意空拍。",
    );
    for i in 0..10 {
        let line = format!("我其实很喜欢第{i}段{}", "钢琴\"".repeat(34));
        let data = step(&mut c, &b, now, &line, &"鼓点也很轻。".repeat(30));
        assert_eq!(data["少问"], true);
        assert_eq!(data["轮次"], i + 2);
        assert!(data["上轮"].is_object());
    }
    assert!(c.initiative.flow.current.as_ref().unwrap().turns.len() <= 2);
}

#[test]
fn explicit_preference_can_disable_and_restore_followups() {
    let mut c = Companion::new();
    let b = c.binding(model::GAME, "A");
    let now = Instant::now();
    step(&mut c, &b, now, "别总以反问结尾。", "好，留点空白。");
    assert_eq!(c.notebook(&b).fact("闲聊追问"), Some("避免追问"));
    step(&mut c, &b, now, "可以适当追问。", "好，顺着话题来。");
    assert_eq!(c.notebook(&b).fact("闲聊追问"), Some("可以适当追问"));
}

#[test]
fn same_short_reply_can_go_either_way_and_busy_play_does_not_penalize_a_topic() {
    for (interest, action, busy, expected) in [
        (Interest::High, Action::Deepen, false, 8),
        (Interest::Neutral, Action::Share, false, 0),
        (Interest::Low, Action::Quiet, false, -3),
        (Interest::Low, Action::Quiet, true, 0),
        (Interest::High, Action::Shift, false, 0),
    ] {
        let mut c = Companion::new();
        let b = c.binding(model::GAME, "A");
        let now = Instant::now();
        open(&mut c, &b, now, INTRO);
        c.initiative
            .rhythm
            .observe(now, "不应上传的地图|17级".into(), busy);
        c.start_dialogue(&b, "嗯", false, now);
        let context = c.context("A", &b, "嗯", None, false, &[]);
        assert!(context.memory.contains(INTRO) && !context.memory.contains("17级"));
        assert!(!context.memory.contains("方式") && !context.memory.contains("收尾"));
        assert_eq!(context.memory.contains("可能正忙"), busy);
        context
            .decision
            .unwrap()
            .record(Choice { interest, action });
        let silent = action == Action::Quiet;
        c.record_online(
            &b,
            "嗯",
            if silent {
                ""
            } else {
                "空拍也是节奏的一部分。"
            },
        );
        assert_eq!(c.notebook(&b).feedback().topic_score("闲聊·音乐"), expected);
        assert_eq!(
            c.initiative
                .flow
                .current
                .as_ref()
                .unwrap()
                .paused_after
                .is_some(),
            silent
        );
        assert_eq!(
            c.initiative.flow.holding(now + Duration::from_secs(150)),
            silent
        );
    }
}

#[test]
fn cancelled_receipt_cannot_resolve_a_repeat_and_quiet_preferences_do_not_create_a_reply() {
    let mut c = Companion::new();
    let b = c.binding(model::GAME, "A");
    let now = Instant::now();
    let q = "别总以反问结尾。";
    c.start_dialogue(&b, q, false, now);
    let old = c.context("A", &b, q, None, false, &[]).decision.unwrap();
    c.abandon_chat_reply();
    c.start_dialogue(&b, q, false, now);
    let fresh = c.context("A", &b, q, None, false, &[]).decision.unwrap();
    old.record(Choice {
        interest: Interest::High,
        action: Action::Ask,
    });
    assert_eq!(fresh.get(), None);
    fresh.record(Choice {
        interest: Interest::Low,
        action: Action::Quiet,
    });
    c.record_online(&b, q, "");
    assert_eq!(c.notebook(&b).fact("闲聊追问"), Some("避免追问"));
    assert!(c.initiative.flow.current.is_none());
    let memory = c.notebook(&b).context("上次聊了什么？", &[]);
    assert!(!memory.contains(q) && !memory.contains("[-静]"));
}

#[test]
fn activity_is_a_short_lived_observation_even_between_two_identical_remarks() {
    let mut c = Companion::new();
    let b = c.binding(model::GAME, "A");
    let now = Instant::now();
    c.initiative.bind(&b.scope);
    for i in 0..=50 {
        c.initiative
            .rhythm
            .observe(now + Duration::from_secs(i), "山谷".into(), false);
    }
    let q = "聊聊老歌";
    for (s, expected) in [(50, "画面稳定"), (51, "刚换场景"), (70, "未知")] {
        let t = now + Duration::from_secs(s);
        if s == 51 {
            c.initiative.rhythm.observe(t, "平原".into(), false);
        }
        c.start_dialogue(&b, q, false, t);
        let context = c.context("A", &b, q, None, false, &[]);
        assert!(context.memory.contains(expected));
        assert!(!context.memory.contains("山谷") && !context.memory.contains("平原"));
        c.abandon_chat_reply();
    }
}

#[test]
fn an_optional_second_thought_needs_no_request_and_can_be_interrupted() {
    for action in 0..5 {
        let mut app = App::new();
        app.speech = false;
        let b = app.comment_binding();
        let now = Instant::now();
        let c = &mut app.companion;
        open(c, &b, now, INTRO);
        c.initiative.rhythm.observe(now, "平原".into(), false);
        step(c, &b, now, "我更爱爵士。", "那段切分很特别。");
        let q = "能再展开说说吗？";
        c.start_dialogue(&b, q, false, now);
        let data = c.dialogue_context("A", &b, q, false).unwrap();
        assert!(data.memory.contains("可补充"));
        data.decision.unwrap().record(Choice {
            interest: Interest::High,
            action: Action::Deepen,
        });
        let mut line = "那个重音来得比预期早了一点。\n就像走路时忽然多迈了半步。".to_owned();
        c.split_dialogue(&b, q, &mut line, now);
        assert_eq!(line, "那个重音来得比预期早了一点。");
        c.record_online(&b, q, &line);
        c.remember(&line);
        let ctx = egui::Context::default();
        app.poll_detail(&ctx, now + Duration::from_secs(1), false);
        assert!(app.captions.is_empty());
        match action {
            1 => app.player_talked("我也这么觉得", false),
            2 => app.pause_for_warning(now),
            3 => app.companion.initiative.reset(),
            _ => {}
        }
        app.poll_detail(&ctx, now + Duration::from_secs(3), action == 4);
        app.poll_detail(&ctx, now + Duration::from_secs(4), false);
        assert_eq!(app.captions.len(), usize::from(action == 0));
        assert_eq!(app.companion.initiative.total, 0);
        let c = &mut app.companion;
        c.start_dialogue(&b, "你呢？", false, now + Duration::from_secs(5));
        let data = c.context("A", &b, "你呢？", None, false, &[]);
        assert_eq!(data.memory.contains("多迈了半步"), action == 0);
    }
}
