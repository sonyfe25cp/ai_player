//! Optional interactive diagnostics. No capture, microphone, history or secrets.
//! The render subcommand also accepts a preview sentence from standard input.
use anyhow::{Context, Result, bail, ensure};
use azeroth_companion::{
    assistant::{Settings, ask_agent},
    local_voice,
    pi::{Turn, TurnContext},
    voice_packs::{PACKS, find},
};
use std::{
    env,
    fs::File,
    io::{self, Read, Write},
    path::Path,
    sync::atomic::AtomicBool,
};

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.as_slice() {
        [mode, port, model] if mode == "chat" => {
            let port: u16 = port.parse()?;
            ensure!(port >= 1024 && !model.is_empty());
            let settings = Settings {
                endpoint: format!("http://127.0.0.1:{port}/v1"),
                model: model.clone(),
                key: String::new(),
            };
            let question = "任务进度是八个目标中已完成六个，还差几个？请只用一句完整的口语回答。";
            for p in PACKS.iter() {
                let context = TurnContext {
                    model: settings.model.clone(),
                    reply_locale: Some(p.locale),
                    tools_enabled: false,
                    ..TurnContext::default()
                };
                let turn = Turn::begin(context, "qa", question, 0)?;
                let reply = ask_agent(&settings, turn, question, &[], &[], false, &mut |_| Ok(()))?;
                ensure!(
                    !reply.trim().is_empty() && reply.chars().count() <= 350,
                    "请检查 {} 的回答",
                    p.locale
                );
                println!("{}\t{}", p.locale, reply.replace(['\r', '\n', '\t'], " "));
            }
        }
        [mode, manifest, id, rest @ ..]
            if (mode == "local" && rest.is_empty()) || (mode == "render" && rest.len() == 1) =>
        {
            let speaker = local_voice::load(Path::new(manifest))?
                .into_iter()
                .find(|v| v.id == *id)
                .context("未找到本地角色")?;
            let pack = find(&speaker.locale).context("未知语言")?;
            let mut input = String::new();
            let text = if mode == "render" {
                io::stdin().take(4096).read_to_string(&mut input)?;
                input.trim()
            } else {
                pack.sample
            };
            let wav = speaker.synthesize(text, &AtomicBool::new(false))?;
            if let [dest] = rest {
                File::create_new(dest)
                    .context("无法新建试听文件，请指定尚不存在的 WAV 路径")?
                    .write_all(&wav)?;
            }
            println!("{} {} WAV {} bytes", speaker.id, pack.locale, wav.len());
        }
        _ => {
            bail!(
                "voice-check chat <本机端口> <模型名> 或 local <配置文件> <角色 ID> 或 render <配置文件> <角色 ID> <新 WAV 文件>（从标准输入读取台词）"
            )
        }
    }
    Ok(())
}
