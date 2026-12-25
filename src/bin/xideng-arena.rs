//! Offline synthetic benchmark entry point; never connects to game or model.
fn main() -> anyhow::Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args == ["--help"] {
        println!(
            "xideng-arena [capture-provenance|authorized-sandbox]\nRuns deterministic synthetic scenarios. No game inputs or models."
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
