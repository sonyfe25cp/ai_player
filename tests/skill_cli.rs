//! Exercise the shipped executable, including Windows paths, quoting, JSON
//! streams and exit codes. No live model, input device or game is involved.
use azeroth_companion::{
    assistant::pilot,
    game::{Plan, skills},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

fn run(args: &[&str], code: i32) -> String {
    let result = Command::new(env!("CARGO_BIN_EXE_wow"))
        .args(args)
        .output()
        .unwrap();
    let out = String::from_utf8(result.stdout).unwrap();
    let err = String::from_utf8(result.stderr).unwrap();
    assert_eq!(result.status.code(), Some(code), "{args:?}\n{out}\n{err}");
    if code == 1 {
        assert!(out.is_empty() && !err.is_empty());
        err
    } else {
        assert!(err.is_empty(), "{err}");
        out
    }
}

fn success(args: &[&str]) -> Value {
    serde_json::from_str(&run(args, 0)).unwrap()
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let path = env::temp_dir().join(format!("溪灯 CLI {} {label}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn init(&self, target: &str, name: &str) -> String {
        let created = success(&["skill", "init", target, name, self.0.to_str().unwrap()]);
        assert_eq!(created["target"], target);
        assert_eq!(created["name"], name);
        let path = created["path"].as_str().unwrap();
        assert_eq!(Path::new(path), self.0.join(name).join("SKILL.md"));
        path.to_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn template_round_trip_never_clobbers_an_edited_file() {
    let scratch = Scratch::new("交付");
    let root = scratch.0.to_str().unwrap();
    let target = "turn-in-quest";
    let show = success(&["skill", "show", target]);
    assert_eq!(show["source"], skills::builtin_source(target).unwrap());
    let path = scratch.init(target, "my-quest");
    let check = success(&["skill", "check", &path]);
    assert_eq!(check["valid"], true);
    assert_eq!(check["target"], target);
    assert_eq!(check["name"], "my-quest");
    assert_eq!(check["path"], path);
    let absolute = fs::canonicalize(&path).unwrap();
    assert_eq!(
        success(&["skill", "check", absolute.to_str().unwrap()])["valid"],
        true
    );
    run(&["skill", "check", r"\\server\share\SKILL.md"], 1);

    let source = "\u{feff}---\r\nname: my-quest\r\ndescription: 不应发给模型\r\ntarget: turn-in-quest\r\n---\r\n仔细核对任务名\r\n";
    fs::write(&path, source).unwrap();
    assert_eq!(success(&["skill", "check", &path])["body_chars"], 7);
    let plan = success(&["plan", "交任务《雾中回音》", "--skill", &path]);
    let guidance = plan["guidance"].as_str().unwrap();
    assert!(guidance.contains("仔细核对任务名") && !guidance.contains("不应发给模型"));
    assert!(!guidance.contains("# 交付任务"));
    assert_eq!(
        plan["applied_skills"],
        json!([{"target":target, "name":"my-quest"}])
    );
    assert!(run(&["skill", "init", target, "my-quest", root], 1).contains("覆盖"));
    assert_eq!(fs::read_to_string(&path).unwrap(), source);

    fs::write(&path, "缺少文件头").unwrap();
    assert!(run(&["skill", "check", &path], 1).contains("首行"));
    run(&["plan", "交任务", "--skill", &path], 1);
    for args in [
        ["skill", "init", target, "../bad", root],
        ["skill", "init", "unknown", "bad", root],
        ["skill", "init", target, "bad", r"\\server\share"],
    ] {
        run(&args, 1);
    }
    assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 1);
}

#[test]
fn plan_previews_only_the_current_scene_and_matching_class() {
    let scratch = Scratch::new("预览");
    let hunt = scratch.init("hunt-monster", "my-hunt");
    let mage = scratch.init("combat/mage", "my-mage");
    let quest = scratch.init("turn-in-quest", "my-quest");
    let mut selection = skills::Selection::default();
    for path in [&hunt, &mage, &quest] {
        let mut skill = skills::CustomSkill::read(Path::new(path)).unwrap();
        skill.body = format!("自定义策略 {}", skill.name);
        fs::write(path, skill.source()).unwrap();
        selection.insert(skill);
    }
    let goal = "击杀三只怪，然后回去交任务";
    let result = success(&[
        "plan", goal, "法师", "--skill", &hunt, "--skill", &mage, "--skill", &quest,
    ]);
    assert_eq!(
        result["guidance"],
        Plan::new(goal).guidance_with(Some("法师"), &selection)
    );
    assert_eq!(
        result["allowed_actions"],
        success(&["plan", goal])["allowed_actions"]
    );
    assert_eq!(
        result["applied_skills"],
        json!([
            {"name":"my-hunt","target":"hunt-monster"},
            {"name":"my-mage","target":"combat/mage"}
        ])
    );
    assert_eq!(result["unused_skills"][0]["name"], "my-quest");
    assert!(
        result["unused_skills"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("后续")
    );
    for args in [
        vec!["plan", goal, "--skill", &mage],
        vec!["plan", goal, "猎人", "--skill", &mage],
        vec!["plan", "交任务", "法师", "--skill", &mage],
        vec!["plan", "交任务", "--skill", &hunt],
    ] {
        let result = success(&args);
        assert_eq!(result["applied_skills"], json!([]));
        assert!(result["unused_skills"][0]["reason"].is_string());
        assert!(!result["guidance"].as_str().unwrap().contains("自定义策略"));
    }
    let duplicate = scratch.init("combat/mage", "another-mage");
    assert!(
        run(
            &["plan", "交任务", "--skill", &mage, "--skill", &duplicate],
            1
        )
        .contains("重复")
    );
    run(&["plan", goal, "--skill"], 1);
}

#[test]
fn all_action_examples_parse_and_availability_uses_the_plan() {
    let catalog = success(&["actions"]);
    assert!(catalog["skill"].is_null() && catalog["allowed_actions"].is_null());
    let mut names = BTreeSet::new();
    for action in catalog["actions"].as_array().unwrap() {
        let step = json!({"progress":"","step":action["example"]});
        let proposal = pilot::parse(&step.to_string()).unwrap();
        assert_eq!(proposal.action.name(), action["name"]);
        assert!(names.insert(proposal.action.name()));
        assert!(action["allowed"].is_null());
        for key in ["summary", "parameters", "when", "verify"] {
            assert!(!action[key].as_str().unwrap().is_empty());
        }
    }
    assert_eq!(names.len(), 19);
    assert!(names.contains("approach"));
    for goal in ["交任务", "击杀三只怪", "飞到湖畔镇"] {
        let catalog = success(&["actions", goal]);
        let allowed = Plan::new(goal).allowed_actions();
        assert_eq!(catalog["allowed_actions"], json!(allowed));
        for action in catalog["actions"].as_array().unwrap() {
            assert_eq!(
                action["allowed"],
                allowed.contains(&action["name"].as_str().unwrap())
            );
        }
    }
}

#[test]
fn approach_shortcut_checks_the_same_waypoint_and_grants_as_dry_run() {
    let step = r#"{"action":"approach","x":500,"y":420}"#;
    let output = success(&["approach", "--x", "500", "--y", "420"]);
    assert_eq!(output, success(&["dry-run", "走到路口", step]));
    assert_eq!(output["accepted"], true);
    assert_eq!(output["skill"], "navigate");
    assert_eq!(output["dry_run"], true);
    assert!(run(&["approach", "--help"], 0).contains("390–610"));
    for (x, y) in [("389", "420"), ("500", "531"), ("500.5", "420")] {
        run(&["approach", "--x", x, "--y", y], 1);
    }
    for goal in ["找狮鹫管理员", "打开地图"] {
        let blocked: Value = serde_json::from_str(&run(&["dry-run", goal, step], 2)).unwrap();
        assert_eq!(blocked["accepted"], false);
    }
}

#[test]
fn help_dry_run_and_replay_cover_the_development_workflow() {
    assert!(run(&["--help"], 0).contains("skill init"));
    assert_eq!(
        run(&["help", "skill", "init"], 0),
        run(&["skill", "init", "--help"], 0)
    );
    for command in ["plan", "actions", "dry-run", "observe", "replay", "verify"] {
        let page = run(&[command, "-h"], 0);
        assert!(page.contains(command) && page.contains("退出码"));
    }
    let blocked = run(&["dry-run", "交任务", r#"{"action":"attack"}"#], 2);
    let blocked: Value = serde_json::from_str(&blocked).unwrap();
    assert_eq!(blocked["accepted"], false);
    assert!(blocked["reason"].is_string());
    let case = "games/wow-forever/replays/01-turn-in-quest.json";
    assert_eq!(success(&["verify", case])["status"], "verified");
}
