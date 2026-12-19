//! Synthetic observations only. No game window, Pi process or network is used.
use anyhow::{Context, Result};
use azeroth_companion::game::{replay, skills};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

const CASES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/games/wow-forever/replays");

#[test]
fn bundled_replays_match_their_outcomes_and_log_every_event() -> Result<()> {
    let mut outcomes = BTreeMap::new();
    let mut scenes = BTreeSet::new();
    for entry in fs::read_dir(CASES)? {
        let path = entry?.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let input = fs::read_to_string(&path)?;
        let case: Value = serde_json::from_str(&input)?;
        let expected = case["expected"]
            .as_str()
            .context("missing expected status")?;
        let events = case["events"].as_array().context("missing events")?;
        let report = replay::run(&input).with_context(|| path.display().to_string())?;
        assert_eq!(report["status"], expected, "{path:?}");
        let log = report["events"].as_array().context("missing log")?;
        assert_eq!(log.len(), events.len(), "{path:?}");
        let mut seq = 0;
        let mut steps = 0;
        let mut before = None;
        for (input, output) in events.iter().zip(log) {
            if let Some(sample) = input.get("observe") {
                seq += 1;
                assert_eq!(sample["seq"], seq, "{path:?}");
                before = Some(sample);
            } else if let Some(step) = input.get("step") {
                let sample = before
                    .take()
                    .with_context(|| format!("{path:?} 缺少动作前的新观测"))?;
                assert_eq!(output["event"], step["action"], "{path:?}");
                if step["action"] == "dialog" {
                    assert_eq!(sample["dialog"], step["title"], "{path:?}");
                }
                steps += 1;
            }
            assert_eq!(output["seq"], seq, "{path:?}");
            scenes.insert(
                output["skill"]
                    .as_str()
                    .context("missing skill")?
                    .to_owned(),
            );
        }
        assert_eq!(report["steps"], steps, "{path:?}");
        assert_eq!(report["frames_through"], seq, "{path:?}");
        *outcomes.entry(expected.to_owned()).or_insert(0) += 1;
    }
    for (status, required) in [
        ("verified", 6),
        ("blocked", 3),
        ("uncertain", 2),
        ("failed", 1),
    ] {
        assert!(
            outcomes.get(status).copied().unwrap_or_default() >= required,
            "{outcomes:?}"
        );
    }
    assert!(
        skills::SCENES.iter().all(|name| scenes.contains(*name)),
        "{scenes:?}"
    );
    Ok(())
}

#[test]
fn three_stages_end_in_order_with_independent_evidence() -> Result<()> {
    let input = fs::read_to_string(Path::new(CASES).join("10-hunt-turn-in-flight.json"))?;
    let report = replay::run(&input)?;
    assert_eq!(report["verified_stages"], 3);
    let done: Vec<_> = report["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["event"] == "done")
        .map(|e| {
            assert_eq!(e["result"]["status"], "verified");
            e["skill"].as_str().unwrap()
        })
        .collect();
    assert_eq!(done, ["hunt-monster", "turn-in-quest", "take-flight"]);
    Ok(())
}
