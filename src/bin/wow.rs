//! Local inspection and replay only. This target has no desktop input adapter.
use anyhow::{Context, Result, bail, ensure};
use azeroth_companion::{
    assistant::pilot,
    game::{Observation, Plan, combat_timing, replay, rogue_hud, skills, study},
    orders::goal,
};
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, File},
    io::{Read, Write},
    path::Path,
    process::ExitCode,
};

#[path = "wow/actions.rs"]
mod actions;
#[path = "wow/help.rs"]
mod help;

fn local_path(path: &str) -> Result<&Path> {
    // Do not follow UNC paths, Win32 device namespaces or URLs from arguments.
    ensure!(
        !path.is_empty()
            && !matches!(path.as_bytes(), [b'/' | b'\\', b'/' | b'\\', ..])
            && !path.contains("://"),
        "请使用本地文件路径"
    );
    Ok(Path::new(path))
}

fn read_local(path: &str, limit: u64) -> Result<String> {
    let path = local_path(path)?;
    let meta = path
        .metadata()
        .with_context(|| format!("无法检查文件 {}", path.display()))?;
    ensure!(
        meta.is_file() && meta.len() <= limit,
        "需要不超过 {limit} 字节的普通文件"
    );
    let mut input = String::new();
    File::open(path)?
        .take(limit + 1)
        .read_to_string(&mut input)?;
    ensure!(input.len() as u64 <= limit, "文件过大");
    if input.starts_with('\u{feff}') {
        input.remove(0);
    }
    Ok(input)
}

fn sample(path: &str) -> Result<Observation> {
    let input = read_local(path, 64 * 1024)?;
    let obs: Observation = serde_json::from_str(&input).context("观测文件无效")?;
    obs.validate()?;
    Ok(obs)
}

fn stages(text: &str) -> Result<Vec<&'static str>> {
    ensure!(text.chars().count() <= 500, "目标最多 500 字");
    let stages = goal::plan(text);
    ensure!(
        !stages.is_empty(),
        "请提供明确的多步游戏目标，例如“回去交任务”"
    );
    Ok(stages.iter().map(skills::id).collect())
}

fn init_skill(target: &str, name: &str, root: &str) -> Result<Value> {
    // The shared template validates the target and the directory component
    // before we touch the filesystem. create_new also guards against races.
    let source = skills::template(target, name)?;
    let directory = local_path(root)?.join(name);
    fs::create_dir_all(&directory)
        .with_context(|| format!("无法创建目录 {}", directory.display()))?;
    let path = directory.join("SKILL.md");
    let mut file = File::create_new(&path)
        .with_context(|| format!("无法新建 {}，不会覆盖已有文件", path.display()))?;
    file.write_all(source.as_bytes())
        .context("写入 Skill 模板失败")?;
    Ok(json!({"target":target, "name":name, "path":path}))
}

fn read_skill(path: &str) -> Result<skills::CustomSkill> {
    skills::CustomSkill::read(Path::new(path)).with_context(|| format!("无法加载 Skill {path}"))
}

fn preview(goal: &str, mut args: &[&str]) -> Result<Value> {
    let stages = stages(goal)?;
    let class = match args {
        [class, rest @ ..] if !class.starts_with('-') => {
            ensure!(
                skills::combat_id(class).is_some(),
                "未知职业，请用 wow skills 查看职业清单"
            );
            args = rest;
            Some(*class)
        }
        _ => None,
    };
    let plan = Plan::new(goal);
    let scene = skills::id(plan.current());
    let fighting = matches!(plan.current(), goal::Stage::Hunt);
    let combat = class.and_then(skills::combat_id);
    let mut selection = skills::Selection::default();
    let mut applied = Vec::new();
    let mut unused = Vec::new();
    while !args.is_empty() {
        let ["--skill", path, rest @ ..] = args else {
            bail!("请使用 wow plan <目标> [职业] [--skill <SKILL.md>]…");
        };
        ensure!(!path.starts_with("--"), "--skill 后需要本地 SKILL.md 路径");
        let skill = read_skill(path)?;
        ensure!(
            selection.get(&skill.target).is_none(),
            "不能为同一 target「{}」重复加载 Skill",
            skill.target
        );
        let target = skill.target.as_str();
        let mut entry = json!({"target":target,"name":skill.name});
        if target == scene || (fighting && combat == Some(target)) {
            applied.push(entry);
        } else {
            let reason = if target.starts_with("combat/") {
                if !fighting {
                    "仅在击杀阶段加载职业策略"
                } else if class.is_none() {
                    "缺少职业，请在目标后指定职业"
                } else {
                    "与指定职业不匹配"
                }
            } else if stages.contains(&target) {
                "仅在后续阶段使用，本次预览只显示第一阶段"
            } else {
                "与本次目标的场景不匹配"
            };
            entry["reason"] = json!(reason);
            unused.push(entry);
        }
        selection.insert(skill);
        args = rest;
    }
    Ok(json!({
        "stages":stages, "skill":scene, "label":plan.label(),
        "allowed_actions":plan.allowed_actions(),
        "guidance":plan.guidance_with(class, &selection),
        "applied_skills":applied, "unused_skills":unused,
    }))
}

fn dry_run(goal: &str, input: &str, file: Option<&str>) -> Result<Value> {
    stages(goal)?;
    let mut plan = Plan::new(goal);
    if let Some(path) = file {
        plan.observe(sample(path)?);
    }
    let source;
    let text = if let Some(path) = input.strip_prefix('@') {
        source = read_local(path, 8192)?;
        &source
    } else {
        input
    };
    ensure!(text.len() <= 8192, "动作参数过长");
    // Frame a bare step without round-tripping it through Value. Doing so
    // would silently drop duplicate keys before the strict desktop parser.
    let mut step: Value = serde_json::from_str(text).context("动作 JSON 无效")?;
    let proposal = if step.get("step").is_some() {
        step = step["step"].take();
        pilot::parse(text)?
    } else {
        pilot::parse(&format!(r#"{{"progress":"","step":{text}}}"#))?
    };
    let result = plan.validate(&proposal.action);
    Ok(json!({
        "dry_run": true,
        "skill": skills::id(plan.current()),
        "step": step,
        "allowed_actions": plan.allowed_actions(),
        "accepted": result.is_ok(),
        "reason": result.err(),
    }))
}

fn replay_one(path: &str) -> Result<Value> {
    replay::run(&read_local(path, 1024 * 1024)?).with_context(|| format!("回放无效 {path}"))
}

fn run(args: &[&str]) -> Result<Value> {
    match args {
        ["study-profiles"] => Ok(
            json!({"mode":"read_only", "profiles":study::PROFILES, "scenarios":study::SCENARIOS}),
        ),
        ["study-replay", path] => Ok(serde_json::to_value(study::from_json(&read_local(
            path,
            4 * 1024 * 1024,
        )?)?)?),
        ["skills"] => {
            let combat: Vec<_> = skills::CLASSES
                .iter()
                .map(|class| json!({"class":class,"id":skills::combat_id(class)}))
                .collect();
            Ok(json!({"scenes":skills::SCENES, "combat":combat}))
        }
        ["skill", "init", target, name, directory] => init_skill(target, name, directory),
        ["skill", "show", target] => {
            let source =
                skills::builtin_source(target).context("未知 target，请用 wow skills 查看清单")?;
            Ok(json!({"target":target,"source":source}))
        }
        ["skill", "check", path] => {
            let skill = read_skill(path)?;
            Ok(json!({
                "valid":true, "path":path, "target":skill.target, "name":skill.name,
                "description":skill.description, "body_chars":skill.body.chars().count(),
            }))
        }
        ["plan", goal, rest @ ..] => preview(goal, rest),
        ["actions"] => Ok(actions::catalog(None)),
        ["actions", goal] => {
            stages(goal)?;
            Ok(actions::catalog(Some(&Plan::new(goal))))
        }
        ["observe", path] => Ok(serde_json::to_value(sample(path)?)?),
        ["player", "status", path] => {
            let s = sample(path)?;
            Ok(
                json!({"seq":s.seq,"class":s.class,"player_level":s.player_level,"health_percent":s.health_percent,"mana_percent":s.mana_percent,"dead":s.dead,
                "zone":s.zone,"airborne":s.airborne,"resurrect":s.resurrect}),
            )
        }
        ["target", "inspect", path] => {
            let s = sample(path)?;
            Ok(json!({"seq":s.seq,"target":s.target,"kill":s.kill}))
        }
        ["quest", "inspect", path] => {
            let s = sample(path)?;
            Ok(json!({"seq":s.seq,"tracker":s.tracker,"dialog":s.dialog,
                "quest_completed":s.quest_completed,"reward_choice":s.reward_choice}))
        }
        ["dry-run", goal, step, rest @ ..] if rest.len() <= 1 => {
            dry_run(goal, step, rest.first().copied())
        }
        ["replay" | "verify", path] => replay_one(path),
        ["combat-timing", path] => Ok(serde_json::to_value(combat_timing::from_json(
            &read_local(path, 1024 * 1024)?,
        )?)?),
        ["combat-timing", "--workshop", path] => Ok(serde_json::to_value(
            combat_timing::from_workshop(&read_local(path, 1024 * 1024)?)?,
        )?),
        ["rogue-hud", path] => {
            let root = local_path(path)?.parent().context("缺少回放目录")?;
            Ok(serde_json::to_value(rogue_hud::replay::run(
                &read_local(path, 1024 * 1024)?,
                root,
            )?)?)
        }
        ["replay", files @ ..] if (2..=32).contains(&files.len()) => files
            .iter()
            .map(|f| replay_one(f))
            .collect::<Result<Vec<_>>>()
            .map(Value::Array),
        ["quest", "complete", "--title", title] => dry_run(
            "交任务",
            &json!({"action":"dialog","title":title,"button":"complete"}).to_string(),
            None,
        ),
        ["interact"] => dry_run("交任务", r#"{"action":"interact"}"#, None),
        [
            "flight",
            "select",
            "--destination",
            name,
            "--x",
            x,
            "--y",
            y,
        ] => dry_run(
            &format!("飞到{name}"),
            &json!({"action":"flight","destination":name,
                "x":x.parse::<u16>()?, "y":y.parse::<u16>()?})
            .to_string(),
            None,
        ),
        ["cast", "--slot", slot] => dry_run(
            "去附近杀怪",
            &json!({"action":"cast","slot":slot.parse::<u8>()?}).to_string(),
            None,
        ),
        ["approach", "--x", x, "--y", y] => dry_run(
            "走到路口",
            &json!({"action":"approach","x":x.parse::<u16>()?, "y":y.parse::<u16>()?}).to_string(),
            None,
        ),
        ["move", direction, "--ms", ms] => {
            let key = match *direction {
                "forward" | "W" => "W",
                "back" | "S" => "S",
                "left" | "A" => "A",
                "right" | "D" => "D",
                "strafe-left" | "Q" => "Q",
                "strafe-right" | "E" => "E",
                _ => bail!(
                    "可用方向为 forward、back、left、right、strafe-left、strafe-right 或 WASDQE 的单个键"
                ),
            };
            dry_run(
                "走到路口",
                &json!({"action":"move","key":key,"ms":ms.parse::<u64>()?}).to_string(),
                None,
            )
        }
        _ => bail!("命令或参数无效，请运行 wow --help 查看用法"),
    }
}

fn main() -> Result<ExitCode> {
    let args: Vec<_> = env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    if let Some(topic) = help::topic(&args) {
        help::print(topic)?;
        return Ok(ExitCode::SUCCESS);
    }
    let output = run(&args)?;
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(
        if output["dry_run"] == true && output["accepted"] == false {
            ExitCode::from(2)
        } else {
            ExitCode::SUCCESS
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_study_cli_reads_all_three_scenarios_and_nine_profiles() -> Result<()> {
        let profiles = run(&["study-profiles"])?;
        assert_eq!(profiles["mode"], "read_only");
        assert_eq!(profiles["profiles"].as_array().unwrap().len(), 9);
        assert_eq!(profiles["scenarios"].as_array().unwrap().len(), 3);
        for scenario in ["quest", "farming", "battleground"] {
            let path = format!("games/wow-forever/study/{scenario}.json");
            let report = run(&["study-replay", &path])?;
            assert_eq!(report["scenario"], scenario);
            assert_eq!(report["observed_outcomes"], 1);
            assert_eq!(report["input_dispatch"], false);
            assert_eq!(report["rejected_samples"], 0);
        }
        assert!(run(&["study-replay", "https://example.invalid/trace.json"]).is_err());
        Ok(())
    }

    #[test]
    fn plan_keeps_the_order_and_only_selects_the_current_skill() -> Result<()> {
        let plan = run(&["plan", "帮我击杀三只怪，然后回去交任务", "法师"])?;
        assert_eq!(plan["stages"], json!(["hunt-monster", "turn-in-quest"]));
        assert!(plan["guidance"].as_str().unwrap().contains("法师战斗"));
        assert!(run(&["plan", "怎么交任务？"]).is_err());
        assert!(run(&["plan", "去打怪", "未知职业"]).is_err());
        Ok(())
    }

    #[test]
    fn offline_checks_share_the_single_action_parser_and_stage_guards() -> Result<()> {
        let step = r#"{"action":"dialog","title":"示例任务","button":"complete"}"#;
        assert_eq!(
            run(&["dry-run", "交任务", step])?,
            run(&["quest", "complete", "--title", "示例任务"])?
        );
        let blocked = run(&[
            "dry-run",
            "交任务",
            r#"{"progress":"","step":{"action":"attack"}}"#,
        ])?;
        assert_eq!(blocked["accepted"], false);
        assert!(run(&["dry-run", "交任务", r#"{"action":"wait","action":"stop"}"#]).is_err());
        assert!(run(&["move", "forward", "--ms", "801"]).is_err());
        assert!(run(&["cast", "--slot", "0"]).is_err());
        let flight = run(&[
            "flight",
            "select",
            "--destination",
            "湖畔镇",
            "--x",
            "300",
            "--y",
            "400",
        ])?;
        assert_eq!(flight["accepted"], true);
        assert_eq!(flight["skill"], "take-flight");
        assert!(run(&["verify", "a", "b"]).is_err());
        Ok(())
    }

    #[test]
    fn files_must_be_local_and_bounded() {
        for path in [
            r"\\server\share\file",
            "//server/share",
            "https://example.invalid",
        ] {
            assert_eq!(
                read_local(path, 100).unwrap_err().to_string(),
                "请使用本地文件路径"
            );
        }
        assert!(read_local(file!(), 16).is_err());
    }
}
