//! Offline synthetic benchmark entry point; never connects to game or model.
fn main() -> anyhow::Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args == ["--help"] {
        println!(
            "xideng-arena [capture-provenance|authorized-sandbox|combat-timing|rogue-hud|long-session|study-five-hour|sandbox-long-sequence|sandbox-session [apply|no-change|reject]]\nRuns deterministic synthetic scenarios. No game inputs or models.\nsandbox-session commands: approve blue|green TTL, observe, propose blue|green, submit, verify, tick MS, cancel, status, quit."
        );
        return Ok(());
    }
    if args == ["combat-timing"] {
        let report = azeroth_companion::game::combat_timing::arena::compare()?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if args == ["rogue-hud"] {
        let report = azeroth_companion::game::rogue_hud::arena::run()?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if args.first().is_some_and(|name| name == "sandbox-session") {
        use azeroth_companion::sandbox::FixtureEffect;
        let effect = match &args[1..] {
            [] => FixtureEffect::Apply,
            [name] if name == "apply" => FixtureEffect::Apply,
            [name] if name == "no-change" => FixtureEffect::NoChange,
            [name] if name == "reject" => FixtureEffect::Reject,
            _ => anyhow::bail!("unknown sandbox fixture"),
        };
        azeroth_companion::sandbox_session::run_session(
            std::io::stdin().lock(),
            std::io::stdout().lock(),
            effect,
        )?;
        return Ok(());
    }
    if args == ["sandbox-long-sequence"] {
        let report = azeroth_companion::sandbox::long_sequence::run()
            .map_err(|error| anyhow::anyhow!("synthetic long sequence rejected: {error:?}"))?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        anyhow::ensure!(
            report.boards == 30
                && report.independently_verified == 27
                && report.unknown == 3
                && report.stale_rejected == 1
                && report.post_deadline_rejected == 1
                && report.verified_after_outage
                && !report.input_dispatch,
            "synthetic sandbox sequence regression"
        );
        return Ok(());
    }
    if args == ["study-five-hour"] {
        let report = azeroth_companion::game::study::five_hour_fixture()?;
        let faults = azeroth_companion::game::study::five_hour_fault_fixture()?;
        println!(
            "{}",
            serde_json::to_string_pretty(
                &serde_json::json!({"synthetic":true,"normal":report,"faults":faults})
            )?
        );
        anyhow::ensure!(
            report.accepted_samples == 18001
                && report.observed_outcomes == 30
                && report.observed_recoveries == 30
                && report.observed_exits == 30
                && faults.observed_outcomes == 28
                && faults.observed_exits == 28
                && faults.episodes_without_outcome == 2
                && faults.stale_episode_samples == 1
                && faults.post_deadline_samples == 1
                && !faults.input_dispatch
                && report.duration_limit_reached
                && !report.input_dispatch,
            "synthetic study regression"
        );
        return Ok(());
    }
    if args == ["long-session"] {
        let report = azeroth_companion::continuity::long_session()
            .map_err(|error| anyhow::anyhow!("synthetic continuity setup rejected: {error:?}"))?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        anyhow::ensure!(
            report.passed == report.total,
            "synthetic continuity regression"
        );
        return Ok(());
    }
    let report = match args.as_slice() {
        [] => azeroth_companion::arena::provenance(),
        [name] if name == "capture-provenance" => azeroth_companion::arena::provenance(),
        [name] if name == "authorized-sandbox" => azeroth_companion::arena::authorized_sandbox()
            .map_err(|error| anyhow::anyhow!("synthetic sandbox setup rejected: {error:?}"))?,
        _ => anyhow::bail!("unknown scenario"),
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    anyhow::ensure!(
        report.passed == report.total,
        "synthetic scenario regression"
    );
    Ok(())
}
