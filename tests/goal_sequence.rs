//! Simulate the player's complete spoken order. No window or input device.
use azeroth_companion::{
    assistant::pilot::{Action, DialogButton},
    game::{Observation, Plan},
    orders::goal::{Stage, destination_reply},
};

fn dispatch(plan: &mut Plan, action: Action) {
    plan.validate(&action).unwrap();
    plan.record(&action);
}

fn route(name: &str) -> Action {
    Action::Flight {
        destination: name.into(),
        x: 350,
        y: 440,
    }
}

fn sample(seq: u64) -> Observation {
    Observation {
        seq,
        ..Default::default()
    }
}

#[test]
fn hunt_hand_in_and_fly_share_one_order_but_require_separate_results() {
    let mut plan = Plan::new("先去附近杀怪，然后去叫交任务，最后去坐飞机");
    let npc = Action::Npc { x: 400, y: 430 };
    assert_eq!(plan.current(), &Stage::Hunt);
    assert!(plan.validate(&npc).is_err());
    dispatch(&mut plan, Action::Target);
    plan.observe(Observation {
        target: Some("灰狼".into()),
        ..sample(1)
    });
    dispatch(&mut plan, Action::Attack);
    plan.observe(sample(2));
    assert!(!plan.advance(), "target loss is not a kill");
    plan.observe(Observation {
        kill: Some("灰狼".into()),
        ..sample(3)
    });
    assert!(plan.advance() && plan.turning_in());
    assert!(plan.validate(&Action::Attack).is_err());
    dispatch(&mut plan, npc.clone());
    let task = |button| Action::Dialog {
        title: "雾中回音".into(),
        button,
    };
    assert!(plan.validate(&task(DialogButton::Accept)).is_err());
    dispatch(&mut plan, task(DialogButton::Quest));
    plan.observe(Observation {
        dialog: Some("雾中回音".into()),
        ..sample(4)
    });
    dispatch(&mut plan, task(DialogButton::Continue));
    dispatch(&mut plan, task(DialogButton::Complete));
    assert!(plan.validate(&task(DialogButton::Complete)).is_err());
    plan.observe(Observation {
        quest_completed: Some("另一项任务".into()),
        ..sample(5)
    });
    assert!(!plan.advance());
    plan.observe(Observation {
        quest_completed: Some("雾中回音".into()),
        ..sample(6)
    });
    assert!(plan.advance() && plan.needs_destination());
    dispatch(&mut plan, npc);
    dispatch(&mut plan, Action::FlightService);
    dispatch(&mut plan, Action::FlightReady);
    assert!(plan.paused());
    assert!(plan.validate(&route("湖畔镇")).is_err());
    plan.set_destination(destination_reply("就去湖畔镇。").unwrap());
    assert!(!plan.paused());
    assert!(plan.validate(&route("暴风城")).is_err());
    dispatch(&mut plan, route("湖畔镇"));
    assert!(plan.validate(&route("湖畔镇")).is_err());
    assert!(plan.validate(&Action::Interact).is_err());
    plan.observe(Observation {
        airborne: Some(true),
        ..sample(7)
    });
    assert!(plan.confirmed().is_none());
    plan.observe(Observation {
        airborne: Some(false),
        zone: Some("湖畔镇".into()),
        ..sample(8)
    });
    assert!(plan.confirmed().is_some());
    assert!(!plan.advance());
}

#[test]
fn station_name_never_overrides_an_explicit_no_fare_instruction() {
    for text in [
        "坐飞机去湖畔镇，别花钱",
        "去坐飞机，不要扣游戏币",
        "去坐飞机，只看航线",
    ] {
        let mut plan = Plan::new(text);
        plan.set_destination("湖畔镇".into());
        assert!(plan.validate(&route("湖畔镇")).is_err(), "{text}");
    }
}
