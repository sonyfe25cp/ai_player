//! Exercise the real Pi worker and HTTP transport with a loopback gateway.
//! Recording a simulated dispatch never touches a game window or input device.
use axum::{Json, Router, routing::post};
use azeroth_companion::{
    assistant::{
        Settings,
        pilot::{self, Action, DialogButton},
    },
    game::{Observation, Plan, Status, skills},
    orders::goal::Stage,
};
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::mpsc};

const GOAL: &str = "去交任务「雾中回音」，然后去附近杀怪";
const TITLE: &str = "雾中回音";

#[tokio::test]
async fn quest_click_requires_fresh_matching_evidence_before_the_hunt() {
    let (tx, mut requests) = mpsc::unbounded_channel();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| {
            let tx = tx.clone();
            async move {
                let text = &body["messages"][1]["content"][0]["text"];
                let task: Value = serde_json::from_str(text.as_str().unwrap()).unwrap();
                let state: Value = serde_json::from_str(task["state"].as_str().unwrap()).unwrap();
                let step = match state["observation"]["seq"].as_u64().unwrap() {
                    1 | 5 => json!({"action":"dialog","title":TITLE,"button":"complete"}),
                    2 => json!({"action":"done","reason":"已点击完成"}),
                    3 => json!({"action":"wait"}),
                    6 => json!({"action":"target"}),
                    _ => panic!("unexpected frame"),
                };
                tx.send((body, task, state)).unwrap();
                // The model's progress claim must never count as a receipt.
                let text = json!({"progress":"任务已经交付","step":step}).to_string();
                Json(json!({"choices":[{"message":{"content":text}}]}))
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let settings = Settings {
        endpoint: format!("http://{}", listener.local_addr().unwrap()),
        model: "offline-pilot".into(),
        ..Settings::default()
    };
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    tokio::task::spawn_blocking(move || {
        let mut selected = skills::Selection::default();
        let example = skills::CustomSkill::parse(include_str!(
            "../games/wow-forever/examples/careful-turn-in/SKILL.md"
        ))
        .unwrap();
        selected.insert(example.clone());
        let mut ask = |plan: &Plan| {
            let state = json!({
                "skill": skills::id(plan.current()),
                "allowed_actions": plan.allowed_actions(),
                "observation": plan.observation(),
                "result": plan.result(),
                "当前阶段与操作顺序": plan.guidance_with(None, &selected),
            });
            let decision =
                pilot::decide(&settings, GOAL, &state.to_string(), &[], &[1, 2, 3], false);
            let (body, task, received) = requests.try_recv().unwrap();
            assert_eq!(task["goal"], GOAL);
            assert_eq!(received, state);
            let guidance = received["当前阶段与操作顺序"].as_str().unwrap();
            assert_eq!(
                guidance.contains(&example.body),
                plan.current() == &Stage::TurnIn
            );
            assert!(!guidance.contains(&example.name));
            assert!(
                !body["messages"][0]
                    .to_string()
                    .contains("只交当前面板里的指定任务")
            );
            let parts = body["messages"][1]["content"].as_array().unwrap();
            assert_eq!(parts.len(), 2);
            assert_eq!(parts[1]["image_url"]["url"], "data:image/jpeg;base64,AQID");
            assert!(requests.try_recv().is_err(), "same frame was replayed");
            decision
        };
        let mut plan = Plan::new(GOAL);
        assert_eq!(plan.current(), &Stage::TurnIn);
        assert!(plan.allowed_actions().contains(&"dialog"));
        assert!(!plan.allowed_actions().contains(&"target"));
        plan.observe(Observation {
            seq: 1,
            dialog: Some(TITLE.into()),
            ..Observation::default()
        });
        let click = ask(&plan).unwrap().action;
        assert_eq!(
            click,
            Action::Dialog {
                title: TITLE.into(),
                button: DialogButton::Complete
            }
        );
        plan.validate(&click).unwrap();
        plan.record(&click);
        assert_eq!(plan.result().unwrap().status, Status::Dispatched);
        assert!(plan.confirmed().is_none());
        assert!(!plan.advance());

        // The dialog vanished. Neither a second click nor the gateway's
        // premature done is allowed, even if the model claims success.
        plan.observe(Observation {
            seq: 2,
            ..Observation::default()
        });
        assert_eq!(plan.result().unwrap().status, Status::Uncertain);
        assert!(plan.validate(&click).is_err());
        assert!(
            plan.validate(&Action::Done {
                reason: "已点击完成".into()
            })
            .is_err()
        );
        assert!(ask(&plan).is_err());
        let receipt = |seq, name: &str| Observation {
            seq,
            quest_completed: Some(name.into()),
            ..Observation::default()
        };
        plan.observe(receipt(3, "另一个任务"));
        plan.observe(receipt(3, TITLE)); // A duplicate frame cannot replace its evidence.
        assert!(plan.confirmed().is_none());
        assert!(!plan.advance());
        let wait = ask(&plan).unwrap().action;
        assert_eq!(wait, Action::Wait);
        plan.validate(&wait).unwrap();
        plan.record(&wait);

        // Local evidence closes the stage without asking for another model pass.
        plan.observe(receipt(4, TITLE));
        assert_eq!(plan.result().unwrap().status, Status::Verified);
        let evidence = plan.confirmed().unwrap();
        assert!(evidence.contains(TITLE));
        plan.validate(&Action::Done {
            reason: evidence.into(),
        })
        .unwrap();
        assert!(plan.advance());
        assert_eq!(plan.current(), &Stage::Hunt);
        assert!(plan.confirmed().is_none() && plan.result().is_none());
        assert!(plan.allowed_actions().contains(&"target"));
        assert!(!plan.allowed_actions().contains(&"dialog"));
        plan.observe(Observation {
            seq: 5,
            ..Observation::default()
        });
        assert!(
            ask(&plan).is_err(),
            "Pi accepted the old stage's dialog action"
        );
        plan.observe(Observation {
            seq: 6,
            ..Observation::default()
        });
        let target = ask(&plan).unwrap().action;
        assert_eq!(target, Action::Target);
        plan.validate(&target).unwrap();
    })
    .await
    .unwrap();
    server.abort();
}
