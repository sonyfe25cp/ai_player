use super::*;
use azeroth_companion::{
    memory::{Insight, Memory, Notebook},
    model,
};
use serde_json::{Value, json};

fn active() -> Reflection {
    Reflection {
        enabled: true,
        ..Default::default()
    }
}

fn pair(r: &mut Reflection, role: &Scope, now: Instant) {
    r.observe(role, "人太多了，绕过这条主路吧。", "去小路看看。", now);
    r.observe(role, "这条没人走的小道有意思。", "还发现了旧路标。", now);
}

fn guess() -> Value {
    json!({"kind":"preference", "key":"探索偏好","text":"可能更享受清静的小路","anchor":"湖畔镇","evidence":[1,2]})
}

#[test]
fn unfinished_thread_beats_an_unrelated_lookup_and_dismissal_is_scoped() -> Result<()> {
    let mut c = Companion::new();
    c.profile = "测试账号一".into();
    c.saved = Some(Memory::in_memory()?);
    c.use_saved = true;
    c.reflection.enabled = true;
    let b = c.binding(model::GAME, "问答");
    c.record_online(&b, "这次大家到齐以后再挑位置吧。", "好");
    c.record_online(&b, "风景好一点对拍照更合适。", "那就留到下次。");
    let input = batch(&c.reflection, c.notebook(&b));
    let update=input.validate(&json!({"changes":[
        {"kind":"thread","key":"公会合照","text":"还没定好拍照地点","anchor":"湖畔镇","evidence":[2]}, guess()
    ]}).to_string())?;
    c.accept_reflection(&b, update)?;
    c.record_online(&b, "死亡矿井在哪里？", "在西部荒野。");
    let book = c.notebook(&b);
    let query = "接着上次没聊完的说。";
    assert_eq!(book.resumed(query).as_deref(), Some("公会合照"));
    let data: Value = serde_json::from_str(&book.context(query, &[]))?;
    assert_eq!(data["可续话题"]["主题"], "公会合照");
    c.show_notes(&b);
    let item = c
        .notes
        .as_ref()
        .unwrap()
        .guesses
        .iter()
        .find(|i| i.kind == "thread")
        .unwrap()
        .clone();
    c.dismiss(&b, item)?;
    assert!(c.reflection.turns.is_empty());
    assert_eq!(c.notes.as_ref().unwrap().guesses.len(), 1);
    c.clear_session();
    c.use_saved = true;
    let remaining = c.notebook(&b).insights();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].kind, "preference");
    Ok(())
}

#[test]
fn recent_role_messages_are_not_sent_twice_and_older_excerpts_stay_available() {
    let mut c = Companion::new();
    let b = c.binding(model::GAME, "A");
    c.record(&b, "还记得之前那条路吗", "旧路线提示");
    let recent = crate::desktop::Turn {
        question: "山那边的景色呢".into(),
        answer: "最新景色".repeat(60),
    };
    c.record(&b, &recent.question, &recent.answer);
    let context = c.context("A", &b, "继续说刚才的事", None, false, &[recent]);
    assert!(context.memory.contains("旧路线提示"));
    assert!(!context.memory.contains("最新景色"));
    assert!(
        c.notebook(&b)
            .context("继续说刚才的事", &[])
            .contains("最新景色")
    );
}

fn batch(r: &Reflection, book: Notebook) -> Batch {
    Batch::new(r.turns.iter().cloned().collect(), r.submitted, book)
}

#[test]
fn only_a_real_unresolved_reply_in_an_authorized_batch_can_earn_credit() -> Result<()> {
    const Q: &str = "我小时候自己还攒过一整抽屉磁带";
    let mut c = Companion::new();
    let b = c.binding(model::GAME, "A");
    c.replay_opening(&b, Q);
    assert!(c.reflection.turns.is_empty());
    let review = |c: &Companion| c.initiative.review_for_batch(&b.scope, &c.notebook(&b));
    assert!(review(&c).is_none());
    c.reflection.enabled = true;
    c.record_online(&b, "你觉得这条路怎么样？", "路上有一座桥。");
    c.replay_opening(&b, Q);
    assert_eq!(review(&c), Some((2, "音乐")));
    assert_eq!(c.reflection.attempts, 0);
    let mut input = batch(&c.reflection, c.notebook(&b));
    let result = r#"{"changes":[],"engaged":2}"#;
    assert!(input.validate(result).is_err());
    input.attach_review(review(&c));
    let encoded = input.encode()?;
    assert!(encoded.contains(r#""invitation":"音乐""#));
    assert!(!encoded.contains("爵士") && !encoded.contains("民谣") && !encoded.contains("Settled"));
    for bad in [
        r#"{"changes":[],"engaged":1}"#,
        r#"{"changes":[],"engaged":3}"#,
        r#"{"changes":[],"engaged":"2"}"#,
    ] {
        assert!(input.validate(bad).is_err());
    }
    let turn = azeroth_companion::pi::Turn::begin(Default::default(), "reflect", &encoded, 0)?;
    assert!(turn.plan().policy.contains("engaged") && turn.plan().supplement.is_empty());
    let out = turn.finish(result)?;
    c.accept_reflection(&b, input.validate(&out)?)?;
    c.accept_reflection(&b, input.validate(&out)?)?;
    assert_eq!(c.notebook(&b).feedback().topic_score("闲聊·音乐"), 8);
    assert!(review(&c).is_none());
    c.clear_feedback(&b)?;
    c.accept_reflection(&b, input.validate(&out)?)?;
    assert!(c.notebook(&b).feedback().summary().is_empty());
    c.record_online(&b, "接着走吧。", "嗯。");
    c.replay_opening(&b, Q);
    let pending = review(&c);
    assert_eq!(pending, Some((4, "音乐")));
    let mut old = batch(&c.reflection, c.notebook(&b));
    old.attach_review(pending);
    c.clear_feedback(&b)?;
    c.accept_reflection(&b, old.validate(r#"{"changes":[],"engaged":4}"#)?)?;
    assert!(c.notebook(&b).feedback().summary().is_empty());
    Ok(())
}

#[test]
fn only_completed_authorized_turns_are_considered_and_forgetting_aborts_a_batch() {
    let mut r = Reflection::default();
    let role = Scope::new(model::GAME, "甲", "A");
    let now = Instant::now();
    pair(&mut r, &role, now);
    assert!(r.turns.is_empty());
    r.enabled = true;
    for (q, a) in [
        ("敏感内容", "账号 abc"),
        ("验证码 234", "好的"),
        ("【溪灯事件】换图", "收到"),
        ("没说完", ""),
        ("自动提醒", "略"),
    ] {
        r.observe(&role, q, a, now);
    }
    assert!(r.turns.is_empty());
    r.observe(&role, "先走小路吧！", "好", now);
    r.observe(&role, "先走小路吧。", "嗯", now);
    assert_eq!(r.turns.len(), 1);
    assert!(r.delay(now + HOUR).is_none());
    r.observe(&role, "忘掉我说过的偏好。", "好", now);
    assert!(r.turns.is_empty());
    pair(&mut r, &role, now);
    let other = Scope::new(model::GAME, "甲", "B");
    r.observe(&other, "新接入", "好", now);
    assert_eq!(r.turns.len(), 1);
    assert_eq!(r.scope.as_ref(), Some(&other));
    r.observe(&other, "隔了半小时的话", "好", now + MAX_AGE);
    assert_eq!(r.turns.len(), 1);
}

#[test]
fn idle_debounce_sliding_limit_and_no_retry_even_after_failure() {
    let mut r = active();
    let role = Scope::new(model::GAME, "甲", "A");
    let now = Instant::now();
    pair(&mut r, &role, now);
    assert_eq!(r.delay(now), Some(Duration::from_secs(45)));
    r.observe(&role, "第三句", "答", now);
    r.observe(&role, "第四句", "答", now);
    assert_eq!(r.delay(now), Some(Duration::from_secs(12)));
    let launch = now + Duration::from_secs(12);
    assert_eq!(r.delay(launch), Some(Duration::ZERO));
    let sample = batch(&r, Notebook::default());
    r.launch(launch, sample, egui::Context::default(), |_, _| {
        anyhow::bail!("sensitive error")
    });
    assert_eq!(r.delay(launch + HOUR), None);
    let start = Instant::now();
    while r.job.is_some() {
        assert!(r.poll().is_none());
        assert!(start.elapsed() < Duration::from_secs(3));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!r.status.contains("sensitive"));
    assert_eq!(r.delay(launch + HOUR), None);
    r.observe(&role, "那段路有只狼", "嗯", launch);
    assert_eq!(r.delay(launch), Some(COOL_DOWN));
    r.hourly_limit = 1;
    assert_eq!(r.delay(launch), Some(HOUR));
    r.disable();
    r.enabled = true;
    pair(&mut r, &role, launch);
    assert_eq!(r.delay(launch), Some(HOUR));
    assert_eq!(r.attempts, 1);
}

#[test]
fn evidence_is_fresh_distinct_and_an_invalid_batch_cannot_write_anything() -> Result<()> {
    let mut r = active();
    let role = Scope::new(model::GAME, "甲", "A");
    pair(&mut r, &role, Instant::now());
    let input = batch(&r, Notebook::default());
    let full = |item: Value| json!({"changes":[item]}).to_string();
    assert_eq!(input.validate(&full(guess()))?.changes.len(), 1);
    for invalid in [
        json!([1, 1]),
        json!([1, 9]),
        json!([-1, 2]),
        json!(["1", 2]),
    ] {
        let mut item = guess();
        item["evidence"] = invalid;
        assert!(input.validate(&full(item)).is_err());
    }
    let mut weak = guess();
    weak["evidence"] = json!([2]);
    assert!(input.validate(&full(weak))?.changes.is_empty());
    let mut bad = guess();
    bad["kind"] = json!("fact");
    assert!(
        input
            .validate(&json!({"changes":[guess(),bad]}).to_string())
            .is_err()
    );
    assert!(
        input
            .validate(&json!({"changes":[guess(),guess()]}).to_string())
            .is_err()
    );
    assert!(input.validate(r#"{"changes":[],"tools":[]}"#).is_err());
    assert!(input.validate("只记住我说的").is_err());
    r.submitted = 2;
    r.observe(&role, "还有风景吗？", "有", Instant::now());
    assert!(
        batch(&r, Notebook::default())
            .validate(&full(guess()))?
            .changes
            .is_empty()
    );
    Ok(())
}

#[test]
fn bounds_include_json_escaping_and_no_other_profile_enters_the_model() -> Result<()> {
    let mut c = Companion::new();
    c.profile = "测试角色".into();
    let b = c.binding(model::GAME, "甲");
    let saved = Memory::in_memory()?;
    saved.record_turn(&b.scope, "我喜欢单刷", "知道了")?;
    c.saved = Some(saved);
    c.reflection.enabled = true;
    for i in 0..9 {
        c.record_online(
            &b,
            &format!("{i}{}", "\"\"🦀".repeat(140)),
            &"回声".repeat(95),
        );
    }
    assert_eq!(c.reflection.turns.len(), 6);
    let packet = batch(&c.reflection, c.notebook(&b)).encode()?;
    assert!(packet.len() <= 4400 && !packet.contains("单刷") && !packet.contains("测试角色"));
    let rows: Value = serde_json::from_str(&packet)?;
    assert!(rows["turns"].as_array().unwrap().len() >= 2);
    assert_eq!(rows["turns"].as_array().unwrap().last().unwrap()["id"], 9);
    c.use_saved = true;
    assert!(
        batch(&c.reflection, c.notebook(&b))
            .encode()?
            .contains("单刷")
    );
    let other = c.binding(model::GAME, "乙");
    assert!(c.notebook(&other).notes().is_empty());
    Ok(())
}

#[test]
fn a_later_change_between_two_other_turns_can_redirect_but_never_fabricate_a_fact() -> Result<()> {
    let mut c = Companion::new();
    c.reflection.enabled = true;
    let b = c.binding(model::GAME, "A");
    for question in [
        "附近有人吗",
        "我今晚想去赤脊山",
        "那就走西边这条吧",
        "背包空了",
    ] {
        c.record_online(&b, question, "好");
    }
    let input = batch(&c.reflection, c.notebook(&b));
    let revise = |evidence: Value| {
        json!({"changes":[{"kind":"goal","key":"计划","text":"或许改道西部荒野","anchor":"西部荒野","evidence":evidence}]}).to_string()
    };
    assert!(input.validate(&revise(json!([1, 2])))?.changes.is_empty());
    let update = input.validate(&revise(json!([3])))?;
    c.accept_reflection(&b, update)?;
    let book = c.notebook(&b);
    assert!(book.fact("计划").is_none());
    assert!(book.context("", &["西部荒野"]).contains("或许改道"));
    c.record_online(&b, "我准备去闪金镇。", "明白");
    assert_eq!(c.notebook(&b).fact("计划"), Some("我准备去闪金镇"));
    assert!(c.notebook(&b).insights().is_empty());
    Ok(())
}

#[test]
fn delayed_worker_cannot_write_after_new_speech_deletion_or_a_model_switch() -> Result<()> {
    for action in 0..5 {
        let mut c = Companion::new();
        c.reflection.enabled = true;
        let b = c.binding(model::GAME, "A");
        pair(&mut c.reflection, &b.scope, Instant::now());
        let input = batch(&c.reflection, c.notebook(&b));
        let (tx, rx) = mpsc::channel();
        c.reflection.launch(
            Instant::now(),
            input,
            egui::Context::default(),
            move |_, _| {
                rx.recv_timeout(Duration::from_secs(3))?;
                Ok((json!({"changes":[guess()]}).to_string(), Some(100)))
            },
        );
        assert!(c.reflection.poll().is_none());
        match action {
            0 => c.record_online(&b, "我更喜欢和大家走大路。", "收到"),
            1 => c.clear_session(),
            2 => c.revoke_model(),
            3 => c.reflection.disable(),
            _ => c.prioritize_question(),
        }
        assert!(
            c.reflection
                .job
                .as_ref()
                .unwrap()
                .cancelled
                .load(Ordering::Acquire)
        );
        tx.send(())?;
        let start = Instant::now();
        while c.reflection.job.is_some() {
            assert!(c.reflection.poll().is_none());
            assert!(start.elapsed() < Duration::from_secs(3));
            std::thread::sleep(Duration::from_millis(3));
        }
        assert!(c.notebook(&b).insights().is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn desktop_idle_tick_runs_real_pi_without_blocking_and_only_the_relevant_scene_recalls_it()
-> Result<()> {
    use crate::desktop::providers::Models;
    use axum::{Json, Router, routing::post};
    use tokio::{net::TcpListener, sync::mpsc::unbounded_channel, time::timeout};
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut app = App::new();
    app.models = Models::new(true);
    app.settings = assistant::Settings {
        endpoint: format!("http://{}", listener.local_addr()?),
        model: "合成测试".into(),
        key: String::new(),
    };
    let (tx, mut requests) = unbounded_channel();
    let gateway = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(request): Json<Value>| {
            let tx = tx.clone();
            async move {
                tx.send(request).unwrap();
                Json(
                    json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant",
              "content":json!({"changes":[guess()],"engaged":3}).to_string()}}],"usage":{"total_tokens":167}}),
                )
            }
        }),
    );
    let task = tokio::spawn(async move { axum::serve(listener, gateway).await.unwrap() });
    let ui = egui::Context::default();
    app.companion.profile = "测试档案".into();
    app.companion.saved = Some(Memory::in_memory()?);
    app.companion.reflection.enabled = true;
    let b = app.comment_binding();
    app.companion
        .record_online(&b, "人太多了，绕过这条主路吧。", "去小路看看。");
    app.companion
        .record_online(&b, "这条没人走的小道有意思。", "还发现了旧路标。");
    app.companion
        .replay_opening(&b, "我小时候自己还攒过一整抽屉磁带");
    app.companion.reflection.last = Some(Instant::now() - Duration::from_secs(60));
    app.mood = Mood::Speaking;
    app.poll_reflection(&ui);
    assert_eq!(app.companion.reflection.attempts, 0);
    app.mood = Mood::Idle;
    app.poll_reflection(&ui);
    assert!(app.companion.reflection.job.is_some());
    let request = timeout(Duration::from_secs(6), requests.recv())
        .await?
        .unwrap();
    assert!(
        request["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("evidence")
    );
    assert!(!request.to_string().contains("测试档案"));
    let body = request["messages"][1]["content"].as_str().unwrap();
    assert!(body.contains(r#""invitation":"音乐""#));
    assert!(!body.contains("爵士") && !body.contains("民谣") && !body.contains("Settled"));
    assert_eq!(request["max_tokens"], 384);
    assert!(request["messages"][0]["content"].as_str().unwrap().len() + body.len() <= 6000);
    timeout(Duration::from_secs(6), async {
        while app.companion.reflection.job.is_some() {
            app.poll_reflection(&ui);
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
    })
    .await?;
    for _ in 0..10 {
        app.poll_reflection(&ui);
    }
    assert_eq!(app.companion.reflection.attempts, 1);
    assert_eq!(app.companion.reflection.tokens, 167);
    assert!(requests.try_recv().is_err());
    let book = app.companion.notebook(&b);
    assert_eq!(book.feedback().topic_score("音乐"), 8);
    assert!(book.context("", &["赤脊山"]).contains("清静的小路"));
    assert!(!book.context("", &["铁炉堡"]).contains("清静的小路"));
    app.companion.clear_session();
    assert!(app.companion.notebook(&b).insights().is_empty());
    app.companion.use_saved = true;
    assert!(
        matches!(app.companion.notebook(&b).insights().as_slice(),[Insight { key,.. }] if key=="探索偏好")
    );
    task.abort();
    Ok(())
}
