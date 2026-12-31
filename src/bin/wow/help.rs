use anyhow::{Result, bail};
use azeroth_companion::game::skills;

const INDEX: &str = r#"溪灯 · 离线 Skill 开发工具
只处理本机 UTF-8 文本，不操作游戏、不截屏、不连接模型，不改变主程序设置。

编写策略
  wow skills                                      列出场景、职业和 target 标识
  wow skill show <target>                         查看内置 Markdown 原文
  wow skill init <target> <name> <目录>           新建 <目录>\<name>\SKILL.md
  wow skill check <SKILL.md>                      按主程序规则检查文件
  wow plan <游戏目标> [职业] [--skill <SKILL.md>]…  预览阶段与当前模型指导

检验动作和结果
  wow actions [游戏目标]                          查询动作参数、时机、证据及示例
  wow dry-run <游戏目标> <动作 JSON 或 @动作文件> [观测文件]
  wow observe <观测文件>                          检查一帧观测
  wow player status <观测文件>                    查看角色状态
  wow target inspect <观测文件>                   查看目标与击杀
  wow quest inspect <观测文件>                    查看面板、追踪和交付
  wow replay <回放文件>…                          回放一份或多份事件记录
  wow verify <单个回放文件>                       回放并检查文件中的 expected
  wow combat-timing [--workshop] <事件文件>        统计本机战斗节奏、动作重叠和阻塞
  wow study-profiles                            九职业录像复盘主题（只读）
  wow study-replay <标注 JSON>                    审核手工标注的连续观测（只读）
  wow rogue-hud <回放清单>                        从本地 HUD 帧回放潜行者单怪判断

快捷检查（参数详见 wow help dry-run）
  wow quest complete --title "雾中回音"
  wow interact
  wow move forward --ms 400
  wow approach --x 500 --y 420
  wow cast --slot 1
  wow flight select --destination "湖畔镇" --x 300 --y 400

在 PowerShell 中运行 .\wow.exe help skill 开始编写第一份策略。
用 wow help <命令> 或 wow <命令> --help 查看详情。发行包内的 CLI.md 附完整示例。"#;

const FOOTER: &str = r#"帮助输出文本，其他成功结果为 UTF-8 JSON。退出码可用 PowerShell 的 $LASTEXITCODE 查看。
  0  命令完成。回放还需查看 status，或在文件中指定 expected。
  1  命令、参数、格式、文件或回放预期有误。错误写入标准错误。
  2  dry-run 或快捷检查的动作被阶段规则阻止。查看 JSON 中的 reason。"#;

const SKILL: &str = r#"编写和加载 Skill
  wow skills                            scenes 为场景标识，combat 列出职业 class 和标识 id
  wow skill show <target>               返回 target 和内置 Markdown 原文 source
  wow skill init <target> <name> <目录>  从内置策略生成草稿，返回 path、target、name
  wow skill check <SKILL.md>            返回 valid、path、target、name、description、body_chars

PowerShell 示例（在 wow.exe 所在目录执行）
  [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
  $work = Join-Path $HOME 'Xideng-Skill-Lab'
  .\wow.exe skills
  .\wow.exe skill show turn-in-quest
  .\wow.exe skill init turn-in-quest my-quest $work
  $draft = Join-Path $work 'my-quest\SKILL.md'
  notepad $draft
  .\wow.exe skill check $draft
  .\wow.exe plan "交任务《雾中回音》" --skill $draft
  .\wow.exe actions "交任务《雾中回音》"

init 自动创建目录，已有 SKILL.md 不会被覆盖。内置原文未填写 target，请用 init 创建草稿。
文件头首尾各独占一行 ---。中间只写以下三个字段，每行一项，英文冒号后直接填值。
  name: my-quest
  description: 仅交付已打开且标题一致的任务
  target: turn-in-quest
target 取自 wow skills。name 用小写英文字母和数字，词间可用单个短横线，避开 Windows 设备名。
正文用 Markdown 写明触发条件、每次如何选一步、如何验证、何时停止或恢复。不要写入隐私或密钥。
使用 UTF-8（支持 BOM 和 CRLF），用空格缩进，禁止制表符、控制字符和隐藏方向符。"#;

const PLAN: &str = r#"wow plan <游戏目标> [职业] [--skill <SKILL.md>]…
  .\wow.exe plan "回去交任务" --skill "$HOME\Xideng-Skill-Lab\my-quest\SKILL.md"
  .\wow.exe plan "击杀三只怪，然后回去交任务" 法师 --skill .\hunt\SKILL.md --skill .\mage\SKILL.md

目标是最多 500 字的明确游戏委托。职业用 wow skills 列出的中文名，写在所有 --skill 之前。
每个 --skill 只读一个本地文件，同一 target 不能重复。省略该选项时全部使用内置策略。
stages 给出阶段顺序。skill、label、allowed_actions 和 guidance 展示第一阶段的标识、名称、
初始动作及实际指导文本。applied_skills 列出已采用的 target 和 name，unused_skills 另给 reason。
只有击杀阶段会追加匹配的职业策略。主程序按本机确认的职业选择，CLI 用指定的职业模拟。
本命令不修改主程序的加载项。接着用 wow actions 和 wow dry-run 检查拟议动作。"#;

const ACTIONS: &str = r#"wow actions [游戏目标]
  .\wow.exe actions
  .\wow.exe actions "交任务《雾中回音》"
  (.\wow.exe actions "交任务" | Out-String | ConvertFrom-Json).actions | Where-Object allowed

actions 含全部动作。每行给出 name、用途 summary、参数 parameters、使用时机 when、
验证依据 verify 及可直接用于 dry-run 的单步 example。坐标以完整截图左上角为 (0,0)，
右下角为 (1000,1000)。数值均为整数。动作字符串禁用控制字符、隐藏方向符和首尾空白。
目标可省略，最多 500 字。未给目标时 skill、allowed_actions 和 allowed 为 null。
提供目标后 allowed 表示动作名是否在首阶段的初始允许清单内。参数和最新观测仍需单独检查。
用 wow help dry-run 查看单步检查，用 wow help replay 查看多步验证。"#;

const DRY_RUN: &str = r#"wow dry-run <游戏目标> <动作 JSON 或 @动作文件> [观测文件]
  '{"action":"dialog","title":"雾中回音","button":"complete"}' | Set-Content -Encoding utf8 .\step.json
  .\wow.exe dry-run "交任务《雾中回音》" '@.\step.json'
  '{"seq":1,"dialog":"雾中回音"}' | Set-Content -Encoding utf8 .\frame.json
  .\wow.exe dry-run "交任务《雾中回音》" '@.\step.json' .\frame.json

目标最多 500 字。动作最多 8 KiB，可用 wow actions 的 example 或完整回复
  {"progress":"已打开面板","step":{"action":"wait"}}
完整回复须少于 1500 字（裸动作会补上外层和空摘要）。progress 为至多 200 字的单行文本。
每次只写一个动作。禁止数组、重复键、额外字段或 Markdown。观测格式见 wow help observe。
输出 dry_run、skill、allowed_actions、step、accepted 和 reason。accepted 仅表示通过协议与
当前阶段检查。桌面端还会核对授权、窗口、按键和画面。多步历史或结果证据请用 wow replay。

快捷检查使用固定示例目标，不读取观测。参数次序如下。
  wow move <方向> --ms <100–800>                  forward/back/left/right/strafe-left/strafe-right
                                                  或对应大写 W/S/A/D/Q/E
  wow approach --x <390–610> --y <300–530>       直路上可跟踪的静止地面路标，持续前进，最多 6 秒
  wow cast --slot <1–10>                         第 10 格对应数字键 0
  wow interact
  wow quest complete --title <完整单行任务名>     1–64 字，含文字或数字，不能以 / 开头
  wow flight select --destination <完整单行站名> --x <25–900> --y <65–915>
                                                  站名 1–48 字，含文字或数字
所有数值用整数。坐标按完整截图宽高分别归一化至 0–1000。"#;

const OBSERVE: &str = r#"wow observe <观测文件>          返回校验后的完整观测
wow player status <观测文件>    查看角色、地区、生命、法力、死亡、飞行与复活状态
wow target inspect <观测文件>   查看 target、kill
wow quest inspect <观测文件>    查看 tracker、dialog、quest_completed、reward_choice
  '{"seq":1,"dialog":"雾中回音"}' | Set-Content -Encoding utf8 .\frame.json
  .\wow.exe quest inspect .\frame.json

本地 UTF-8 JSON 对象，最多 64 KiB，禁止未知字段。seq 必须为正整数。其他字段按证据填写。
  zone、target、class、kill、quest_completed、dialog、error 为 1–80 字非空单行文字
  player_level 为 0–255 的整数，health_percent、mana_percent 为 0–100 的整数
  dead、airborne、resurrect、reward_choice 为布尔值
  tracker 为最多 32 个不重名的计数项，如 [{"name":"森林狼","current":1,"total":3}]
  name 同上方文字规则，current、total 为整数，0 ≤ current ≤ total，total > 0
缺失的观测不能证明状态改变。回放中的 observe 使用同一对象。"#;

const REPLAY: &str = r#"wow replay <回放文件>…        每次 1–32 份，每份最多 1 MiB
wow verify <单个回放文件>     与单文件 replay 一致
  .\wow.exe verify .\replays\01-turn-in-quest.json
  .\wow.exe replay .\first.json .\second.json

一个文件写一个 UTF-8 JSON 对象。示例可另存为 first.json。
  {"goal":"交任务《雾中回音》","expected":"verified","events":[
    {"observe":{"seq":1,"dialog":"雾中回音"}},
    {"step":{"action":"dialog","title":"雾中回音","button":"complete"}},
    {"observe":{"seq":2,"quest_completed":"雾中回音"}},
    {"step":{"action":"done","reason":"已看到同名交付提示"}}
  ]}
goal 最多 500 字，events 有 1–1000 项，至多 100 个 step。每步前须有新 observe，seq 严格递增。
step 直接填 wow actions 的 example。仅等玩家补充站名时可写 {"destination":"湖畔镇"}。
终止后不能追加事件。每份输出含 status、verified_stages、steps、frames_through 和 events。
多份按输入顺序返回数组。dispatched 只表示动作已发出。
expected 可省略。指定 verified、blocked、failed 或 uncertain 时，结果不符则退出码为 1。
回放检查给定动作和证据，不运行模型或 Skill。用 wow plan --help 查看指导文本预览方式。"#;

pub fn topic<'a>(args: &'a [&'a str]) -> Option<&'a [&'a str]> {
    match args {
        [] | ["skill"] => Some(args),
        ["help", topic @ ..] | [topic @ .., "-h" | "--help"] => Some(topic),
        _ => None,
    }
}

const COMBAT_TIMING: &str = r#"wow combat-timing <结构化事件文件>
wow combat-timing --workshop <无限工坊 trace JSON>

每份最多 1 MiB。输出成功施法、移动与视角重叠、阻塞原因及延迟的 P50/P95。
工坊记录用连续选中区间配对，死亡提示单列。缺少证据的延迟返回 null。
结构化事件格式和合成沙盒用法见 CLI.md 的「战斗节奏基准」。"#;

pub fn print(topic: &[&str]) -> Result<()> {
    let page = match topic {
        [] => INDEX,
        ["skills" | "skill"] | ["skill", "init" | "check" | "show"] => SKILL,
        ["plan"] => PLAN,
        ["actions"] => ACTIONS,
        ["observe" | "player" | "target"]
        | ["quest" | "target", "inspect"]
        | ["player", "status"] => OBSERVE,
        ["quest"] => {
            println!("{OBSERVE}\n");
            DRY_RUN
        }
        ["dry-run" | "move" | "approach" | "cast" | "interact" | "flight"]
        | ["quest", "complete"]
        | ["flight", "select"] => DRY_RUN,
        ["replay" | "verify"] => REPLAY,
        ["combat-timing"] => COMBAT_TIMING,
        ["study-profiles" | "study-replay"] => {
            "wow study-profiles / wow study-replay <标注 JSON>\n只读视频复盘：scenario 为 quest/farming/battleground；samples 为 seq、ms、phase 对象，阶段需两个连续标注确认。详见 docs/video-study.md。"
        }
        ["rogue-hud"] => {
            "wow rogue-hud <回放清单>\n读取清单及同目录 JPEG，输出建议与质量统计。字段和校准方法见 CLI.md 的「潜行者 HUD 回放」。"
        }
        _ => bail!("未知帮助主题，请运行 wow --help 查看命令清单"),
    };
    println!("{page}");
    if matches!(topic, ["skill" | "skills", ..]) {
        println!(
            "文件最多 {} KiB，name 1–{} 字符，description 1–{} 字，场景正文 1–{} 字，职业正文 1–{} 字。",
            skills::MAX_FILE_BYTES / 1024,
            skills::MAX_NAME_CHARS,
            skills::MAX_DESCRIPTION_CHARS,
            skills::MAX_SCENE_CHARS,
            skills::MAX_COMBAT_CHARS,
        );
        println!(
            "用 wow help dry-run 和 wow help replay 验证动作，再到主程序「设置 → Skill 管理」选择 SKILL.md。"
        );
        println!("加载的正文会发给所选模型，只替换策略文字，不能运行脚本或增加权限。");
    }
    println!("\n{FOOTER}");
    Ok(())
}
