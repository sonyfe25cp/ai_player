//! Regression cases for policy boundaries that cannot be delegated to a model.
use azeroth_companion::{
    assistant::pilot::{Action, DialogButton},
    game::{Counter, Experience, Observation, Plan, Status, replay},
    orders::goal::Stage,
};

fn sample(seq: u64) -> Observation {
    Observation {
        seq,
        ..Default::default()
    }
}
fn complete(title: &str) -> Action {
    Action::Dialog {
        title: title.into(),
        button: DialogButton::Complete,
    }
}

#[test]
fn approach_is_a_bounded_ground_action_and_never_a_completion_receipt() {
    let step = Action::Approach { x: 500, y: 420 };
    for goal in [
        "走到桥头",
        "移动到目标附近",
        "靠近目标",
        "往前走到路口再左转",
        "跑尸",
        "去交任务",
        "飞到湖畔镇",
        "去附近杀怪",
    ] {
        let mut plan = Plan::new(goal);
        plan.validate(&step).unwrap();
        assert!(plan.validate(&Action::Approach { x: 389, y: 420 }).is_err());
        assert!(plan.validate(&Action::Approach { x: 500, y: 531 }).is_err());
        plan.record(&step);
        assert_eq!(plan.result().unwrap().status, Status::Dispatched);
        plan.observe(sample(1));
        assert_eq!(plan.result().unwrap().status, Status::Uncertain);
        assert!(plan.confirmed().is_none());
    }
    for goal in [
        "打开地图",
        "找狮鹫管理员",
        "去接任务",
        "往前走两步",
        "帮我向后退",
    ] {
        assert!(Plan::new(goal).validate(&step).is_err(), "{goal}");
    }
    let mut trip = Plan::new("去坐飞机");
    trip.record(&Action::FlightReady);
    assert!(trip.validate(&step).is_err());
    for frame in [
        Observation {
            dialog: Some("雾中回音".into()),
            ..sample(1)
        },
        Observation {
            airborne: Some(true),
            ..sample(1)
        },
        Observation {
            reward_choice: true,
            ..sample(1)
        },
        Observation {
            resurrect: true,
            ..sample(1)
        },
    ] {
        let mut plan = Plan::new("走到桥头");
        plan.observe(frame);
        assert!(plan.validate(&step).is_err());
    }
}

#[test]
fn navigation_brakes_on_first_match_and_only_confirms_two_fresh_readings() {
    let step = Action::Approach { x: 500, y: 420 };
    let zone = |seq| Observation {
        zone: Some("湖畔镇".into()),
        ..sample(seq)
    };
    let mut plan = Plan::new("前往湖畔镇，然后去交任务");
    plan.record(&step);
    plan.observe(zone(1));
    assert!(plan.arrival_pending());
    assert_eq!(plan.allowed_actions(), ["stop", "wait"]);
    assert!(plan.validate(&step).is_err());
    assert!(
        plan.validate(&Action::Move {
            key: "W".into(),
            ms: 400
        })
        .is_err()
    );
    assert!(!plan.advance());
    plan.observe(zone(1));
    assert!(plan.arrival_pending());
    plan.observe(sample(2));
    assert!(!plan.arrival_pending());
    plan.validate(&step).unwrap();
    plan.observe(zone(3));
    assert!(plan.arrival_pending());
    plan.observe(zone(4));
    assert!(!plan.arrival_pending());
    assert!(plan.advance());
    assert!(!plan.arrival_pending());

    let mut blocked = Plan::new("走到湖畔镇");
    blocked.observe(zone(1));
    blocked.observe(Observation {
        dead: Some(true),
        ..zone(2)
    });
    assert!(!blocked.arrival_pending());
    assert_eq!(blocked.allowed_actions(), ["stop"]);
}

#[test]
fn only_requested_titles_can_receive_a_click_and_old_notices_cannot_verify_it() {
    let title = "悬赏：黑石氏族";
    let click = complete(title);
    for goal in [
        "去交任务悬赏：黑石氏族",
        "交任务「悬赏：黑石氏族」",
        "交任务《悬赏：黑石氏族》",
    ] {
        let mut p = Plan::new(goal);
        assert!(p.turning_in());
        assert!(p.validate(&complete("悬赏：黑石氏族的首领")).is_err());
        let receipt = |seq| Observation {
            quest_completed: Some("悬赏:黑石氏族".into()),
            ..sample(seq)
        };
        p.observe(receipt(2));
        p.validate(&click).unwrap();
        p.record(&click);
        p.observe(receipt(3));
        assert!(p.confirmed().is_none());
        assert!(!p.allowed_actions().contains(&"dialog"));
        assert_eq!(p.result().unwrap().status, Status::Uncertain);
    }
    let mut p = Plan::new("回去交任务");
    p.observe(Observation {
        dialog: Some("另一项任务".into()),
        ..sample(1)
    });
    assert!(p.validate(&click).is_err());
}

#[test]
fn unrelated_instructions_cannot_acquire_quest_or_combat_privileges() {
    for goal in ["打开地图", "打开任务日志", "走到桥头", "去跑尸"] {
        let p = Plan::new(goal);
        for action in [
            complete("雾中回音"),
            Action::Attack,
            Action::Cast { slot: 1 },
        ] {
            assert!(p.validate(&action).is_err(), "{goal} {action:?}");
        }
    }
    let p = Plan::new("去接任务");
    assert!(p.validate(&complete("雾中回音")).is_err());
    assert!(
        p.validate(&Action::Dialog {
            title: "雾中回音".into(),
            button: DialogButton::Accept
        })
        .is_ok()
    );
}

#[test]
fn prohibited_fares_and_negative_destinations_are_never_confirmed() {
    for limit in [
        "别付钱",
        "不许花钱",
        "只看不坐",
        "不要支付",
        "最多花五银",
        "禁止付费",
    ] {
        let p = Plan::new(&format!("坐飞机去湖畔镇，{limit}"));
        assert!(!p.allowed_actions().contains(&"flight"), "{limit}");
    }
    let mut p = Plan::new("前往湖畔镇但别去暴风城，然后附近杀怪");
    for seq in [1, 2] {
        p.observe(Observation {
            zone: Some("暴风城".into()),
            ..sample(seq)
        });
    }
    assert!(p.confirmed().is_none());
    assert!(!p.advance());
}

#[test]
fn attack_requires_the_named_monster_and_delayed_counter_does_not_double_credit() {
    let mut p = Plan::new("击杀两只黑石勇士，再去交任务");
    p.observe(Observation {
        target: Some("黑石猎人".into()),
        ..sample(1)
    });
    assert!(p.validate(&Action::Attack).is_err());
    let frame = |seq, count, banner| Observation {
        target: Some("黑石勇士".into()),
        tracker: vec![Counter {
            name: "黑石勇士".into(),
            current: count,
            total: 10,
        }],
        kill: if banner {
            Some("黑石勇士".into())
        } else {
            None
        },
        ..sample(seq)
    };
    p.observe(frame(2, 4, false));
    p.validate(&Action::Attack).unwrap();
    p.record(&Action::Attack);
    p.observe(frame(3, 4, true));
    p.observe(frame(4, 4, false));
    p.record(&Action::Attack);
    p.observe(frame(5, 5, false));
    p.observe(frame(6, 4, false));
    p.observe(frame(7, 5, false));
    assert!(p.confirmed().is_none());
    p.observe(frame(8, 6, true));
    assert!(p.advance());
    assert!(p.turning_in());
}

#[test]
fn single_hatecrest_hunt_accepts_known_relatives_and_reports_the_actual_kill() {
    let mut plan = Plan::new("杀掉憎世战士");
    plan.observe(Observation {
        target: Some("憎世御浪者".into()),
        ..sample(1)
    });
    plan.validate(&Action::Attack).unwrap();
    assert!(!plan.matches_hunt_target("憎世玩家"));
    plan.record(&Action::Attack);
    plan.observe(Observation {
        target: Some("憎世御浪者".into()),
        kill: Some("憎世御浪者".into()),
        ..sample(2)
    });
    assert!(plan.confirmed().unwrap().contains("憎世御浪者"));

    let mut count = Plan::new("杀掉两只憎世战士");
    count.observe(Observation {
        target: Some("憎世御浪者".into()),
        ..sample(1)
    });
    assert!(count.validate(&Action::Attack).is_err());
}

#[test]
fn a_named_attack_can_finish_on_two_empty_target_health_readings() {
    let mut plan = Plan::new("杀掉憎世战士");
    let frame = |seq, health| Observation {
        target: Some("憎世战士".into()),
        target_health_percent: Some(health),
        ..sample(seq)
    };
    plan.observe(frame(1, 90));
    plan.validate(&Action::Attack).unwrap();
    plan.record(&Action::Attack);
    plan.observe(frame(2, 0));
    assert!(plan.confirmed().is_none());
    assert!(!plan.allowed_actions().contains(&"attack"));
    plan.observe(frame(3, 0));
    assert!(plan.confirmed().is_some());

    let mut missed = Plan::new("杀掉憎世战士");
    missed.observe(frame(1, 90));
    missed.record(&Action::Attack);
    missed.observe(sample(2));
    missed.observe(frame(3, 0));
    missed.observe(frame(4, 0));
    assert!(missed.confirmed().is_none());
}

#[test]
fn each_stage_gets_its_own_failure_hint_without_storing_untrusted_text() {
    let mut p = Plan::new("去交任务");
    p.record(&complete("不可保留的原始任务名"));
    p.observe(sample(1));
    let mut stats = Experience::default();
    stats.record(Status::Uncertain, 3, 800, p.result());
    assert!(stats.hint(&Stage::TurnIn).contains("禁止盲目重交"));
    assert!(!serde_json::to_string(&stats).unwrap().contains("不可保留"));
    stats.record(Status::Verified, 1, 500, None);
    assert!(stats.hint(&Stage::TurnIn).is_empty());
    assert_eq!(
        (
            stats.verified,
            stats.uncertain,
            stats.decisions,
            stats.elapsed_ms
        ),
        (1, 1, 4, 1300)
    );
}

#[test]
fn replay_cannot_normalize_duplicate_keys_or_dispatch_twice_on_one_frame() {
    for events in [
        r#"{"observe":{"seq":1}},{"step":{"action":"attack","action":"wait"}}"#,
        r#"{"observe":{"seq":1}},{"step":{"action":"wait"}},{"step":{"action":"wait"}}"#,
        r#"{"observe":{"seq":2}},{"observe":{"seq":1}}"#,
    ] {
        let text = format!(r#"{{"goal":"去交任务","events":[{events}]}}"#);
        assert!(replay::run(&text).is_err());
    }
}

#[test]
fn a_total_goal_checks_two_matching_counts_and_never_attacks_after_reaching_it() {
    let mut p = Plan::new("击杀总计五只黑石勇士");
    let frame = |seq, count| Observation {
        target: Some("黑石勇士".into()),
        tracker: vec![Counter {
            name: "黑石勇士".into(),
            current: count,
            total: 10,
        }],
        ..sample(seq)
    };
    p.observe(frame(1, 4));
    p.validate(&Action::Attack).unwrap();
    p.record(&Action::Attack);
    p.observe(frame(2, 5));
    assert!(p.validate(&Action::Attack).is_err());
    assert!(p.confirmed().is_none());
    p.observe(frame(3, 5));
    assert!(p.confirmed().is_some());
}

#[test]
fn recoverable_range_errors_allow_repositioning_but_never_replay_an_attack() {
    let mut p = Plan::new("去附近杀怪");
    for retry in 0..3 {
        p.observe(Observation {
            target: Some("灰狼".into()),
            ..sample(2 * retry + 1)
        });
        p.validate(&Action::Attack).unwrap();
        p.record(&Action::Attack);
        p.observe(Observation {
            error: Some("距离太远".into()),
            ..sample(2 * retry + 2)
        });
        assert!(p.validate(&Action::Attack).is_err());
        assert_eq!(p.result().unwrap().retryable, retry < 2);
        assert!(p.validate(&Action::Approach { x: 500, y: 420 }).is_err());
        let reposition = Action::Move {
            key: "W".into(),
            ms: 200,
        };
        if retry < 2 {
            p.validate(&reposition).unwrap();
            p.record(&reposition);
        } else {
            assert!(p.validate(&reposition).is_err());
            assert!(p.result().unwrap().terminal_error());
        }
    }
}

#[test]
fn death_stops_an_active_hunt_and_resurrection_returns_control_to_the_player() {
    let mut p = Plan::new("去附近杀怪");
    p.observe(Observation {
        dead: Some(true),
        ..sample(1)
    });
    assert_eq!(p.allowed_actions(), ["stop"]);
    let mut p = Plan::new("跑尸，再去附近杀怪");
    p.observe(Observation {
        dead: Some(true),
        resurrect: true,
        ..sample(1)
    });
    assert!(p.confirmed().is_some());
    assert!(!p.advance());
}
