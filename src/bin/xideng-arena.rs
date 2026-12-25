//! Offline synthetic benchmark entry point; never connects to game or model.
fn main() -> anyhow::Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args == ["--help"] {
        println!(
            "xideng-arena [capture-provenance]\nRuns a deterministic, synthetic capture metadata scenario. No game inputs or models."
        );
        return Ok(());
    }
    anyhow::ensure!(
        args.is_empty() || args == ["capture-provenance"],
        "unknown scenario"
    );
    let report = azeroth_companion::arena::provenance();
    println!("{}", serde_json::to_string_pretty(&report)?);
    anyhow::ensure!(
        report.passed == report.total,
        "synthetic provenance regression"
    );
    Ok(())
}
