# 用 wow.exe 开发自己的 Skill

从一个具体变化开始。内置交任务策略可以寻找 NPC，[谨慎交付示例](examples/careful-turn-in/SKILL.md) 只处理玩家点名且已经打开的任务面板。跟着下面的步骤，可以在不启动游戏、不连接模型的情况下，查看策略、验证格式、检查单步动作和回放任务结果。

**Skill 负责告诉模型如何选择下一步。** 可用动作、目标阶段、窗口权限和成功条件由程序决定。正文里写的命令不会执行。`plan --skill` 可以确认文字如何送入模型。`dry-run` 和 `replay` 用你提供的动作测试程序的限制，不会预测模型会怎样理解文字。

## 第一次运行

以下命令在同一个 Windows PowerShell 窗口运行。先选一种准备方式。路径中有空格时也保留引号。

**使用发行包**　打开与溪灯程序相邻的 `pi-版本号` 文件夹，在其中启动 PowerShell。确认本文件与 `wow.exe` 在同一目录。

```powershell
$kit = (Get-Location).Path
$wow = Join-Path $kit 'wow.exe'
```

**使用源码**　在项目根目录打开 PowerShell，先构建离线工具。

```powershell
cargo build --locked --bin wow
$kit = (Resolve-Path '.\games\wow-forever').Path
$wow = (Resolve-Path '.\target\debug\wow.exe').Path
```

**检查工具和示例**　建议用 UTF-8 读取中文输出。`$work` 是自己的草稿目录，示例会在里面写入测试文件。

```powershell
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$work = Join-Path $HOME 'Xideng-Skill-Lab'
New-Item -ItemType Directory -Force -Path $work | Out-Null
$example = Join-Path $kit 'examples\careful-turn-in\SKILL.md'
$cases = Join-Path $kit 'replays'
$goal = '交任务《悬赏：黑石氏族》'
& $wow --help
& $wow skills
& $wow skill check $example
```

最后一条应返回 `valid: true`、`name: careful-turn-in` 和 `target: turn-in-quest`。单独查看某个命令的用法可以运行 `& $wow help plan` 或 `& $wow skill --help`。

## 从模板到主程序

### 1. 找到目标并创建草稿

```powershell
& $wow plan $goal
& $wow actions $goal
(& $wow skill show turn-in-quest | Out-String | ConvertFrom-Json).source
& $wow skill init turn-in-quest my-quest $work
$draft = Join-Path $work 'my-quest\SKILL.md'
```

`skills` 列出目标标识和职业名。`plan` 的 `stages` 按执行顺序列出场景，`skill` 是当前场景标识。`actions` 的每一项给出参数、示例、使用时机及验证依据。提供目标后，`allowed` 表示该动作在初始阶段是否可用。

`skill show` 的 `source` 是内置原文。内置文件可以省略 `target`，请用 `skill init` 生成可导入的草稿。`init` 的参数依次是目标标识、新名称、父目录，输出的 `path` 指向新建文件。已有文件不会被覆盖。重复练习时直接编辑原草稿，或换一个名称。

从主程序开始也可以。在「设置 → Skill 管理」选中场景或职业，预览「内置版本」并点击「复制开发模板」，粘贴到自己的 `SKILL.md`。页面里的「开发指南」还会按所选目标生成 PowerShell 命令，可点击「复制命令」。

### 2. 编辑 SKILL.md

用文本编辑器打开 `$draft` 指向的文件，保存为 UTF-8。可以把内容换成下面这份最小示例。

```markdown
---
name: my-quest
description: 只在完整任务标题与玩家点名一致时操作已打开的交付面板。
target: turn-in-quest
---
# 只交已点名的任务

- 触发条件　玩家给出了完整任务名，画面与 observation.dialog 显示同一标题。
- 操作　只从 allowed_actions 选择一步。用 dialog 选择当前页面的 quest、continue 或 complete。禁止接取新任务。
- 验证　点击完成后只等待本机在新帧核对同名 quest_completed。面板消失不能证明交付。
- 恢复　标题不符、面板未打开、需要选奖励或迟迟未见结果时 stop。禁止补点完成。
```

文件头由两行独立的 `---` 包围。只有三个必填字段，顺序不限。每行一个字段，用英文冒号分隔，值不用引号。正文从第二条分隔线后开始。

| 字段 | 规则 |
| --- | --- |
| `name` | 1–64 字符。用小写英文字母、数字和单个连字符。两端不能有连字符，不能连续使用连字符，也不能使用 Windows 设备保留名，如 `con`、`com1`。 |
| `description` | 1–160 字符，单行。概括适用条件和与内置策略的区别。 |
| `target` | 下表中的场景或职业标识。它决定何时装入正文。`name` 只是同一目标下不同方案的名字。 |
| 正文 | 单个场景 1–1200 字，职业补充 1–600 字。用普通 Markdown 描述决策、证据与停止条件。 |

整个文件最多 16 KiB。可使用 UTF-8 BOM 和 Windows 换行。请使用空格缩进，避免制表符、控制字符和隐藏方向字符。链接、标签、外部脚本都不会成为新能力。不要写入密码、密钥、聊天记录或私人信息，已启用的正文会随对应阶段的看图请求发送给所选模型。

**选择目标**

| `target` | 会进入该阶段的示例 | 建议重点 |
| --- | --- | --- |
| `turn-in-quest` | 交任务《悬赏：黑石氏族》 | 完整标题、按钮、奖励选择、同名交付提示 |
| `hunt-monster` | 杀两只黑石勇士 | 核对目标、区分新增击杀与任务总数 |
| `take-flight` | 找狮鹫管理员、坐飞机去湖畔镇 | 只找人时核实称号就停下。乘机时另行核对站名、费用、起飞和落地 |
| `recover-corpse` | 跑尸 | 识别灵魂状态，出现复活提示后交还玩家 |
| `navigate` | 走到湖畔镇 | 路标、避障、连续两次确认目标地名 |
| `general-goal` | 打开地图 | 只执行本次原话允许的步骤，证据不足即停 |

职业补充只在 `hunt-monster` 阶段且当前职业匹配时加入。用 `& $wow skills` 查职业的 `class` 与 `id`。例如法师的标识是 `combat/mage`，战士是 `combat/warrior`。正文会替换对应的内置指导。自定义场景和职业可以同时生效，未替换的部分沿用内置版本。单纯增加一个新名称不会注册新的指令、动作或场景。

### 3. 检查内容是否真的选中

```powershell
& $wow skill check $draft
$plan = & $wow plan $goal --skill $draft | Out-String | ConvertFrom-Json
$plan.applied_skills
$plan.guidance
& $wow plan '走到湖畔镇' --skill $draft
```

先检查 `valid`、`body_chars` 和目标。交任务的 `applied_skills` 应含 `my-quest`，`guidance` 应能看到刚写的规则。走到湖畔镇时，交任务方案应列在 `unused_skills`，可以查看 `reason`。文件格式正确不保证一定会命中。

`plan` 展示第一阶段的指导。要检查“先打怪再交任务”的第二阶段，请单独用交任务的原话运行 `plan`。可以重复传入 `--skill` 来预览组合，同一目标只能提供一份。以下示例同时检查战斗场景和法师策略。

```powershell
& $wow skill init hunt-monster my-hunt $work
& $wow skill init combat/mage my-mage $work
$hunt = Join-Path $work 'my-hunt\SKILL.md'
$mage = Join-Path $work 'my-mage\SKILL.md'
& $wow plan '杀两只黑石勇士，再交任务' 法师 --skill $hunt --skill $mage
```

### 4. 验证动作与结果

先运行下面三份自带回放。详细的单步检查和自制回放见后文。

```powershell
$ok = Join-Path $cases '01-turn-in-quest.json'
$missing = Join-Path $cases '02-turn-in-no-receipt.json'
$reward = Join-Path $cases '03-turn-in-reward.json'
$reports = & $wow replay $ok $missing $reward | Out-String | ConvertFrom-Json
$reports | Select-Object status, verified_stages, steps
```

应依次得到 `verified`、`uncertain`、`blocked`。第一个有同名交付提示，第二个缺少匹配证据，第三个遇到可选奖励。三者都符合预期时命令成功退出。

### 5. 导入与启用

1. 关闭右上角的「授权操作」，进入「设置 → Skill 管理」。
2. 点击「导入 Skill」，选择 `$draft` 对应的 `SKILL.md`，或把单个文件拖入页面。只想先试一遍时，可以在「开发指南」中点击「预览交任务示例」。
3. 预览目标、说明和正文，确认内容可信后点击「加入本地库」。在对应目标下选中该方案，再点击「启用」。
4. 下一次明确委托进入该阶段时才会使用所选正文。CLI 的 `--skill` 仅影响当前预览，不会改变主程序选择。启用 Skill 也不会自动开启游戏操作。
5. 主程序保存导入时的本地副本。修改原文件后请重新导入。同一 `target` 和 `name` 的内容变更时，点击「替换本地副本」会停用旧版本，复核后请重新点击「启用」。若要同时保留两个版本，请给新版本不同的 `name`。

「正在使用」显示当前有效版本。点击「恢复内置」会保留所有本地副本。也可选中一份副本，点击「复制源码」备份，或点击「移除」并确认。移除正在使用的版本会自动恢复内置，原始文件不受影响。

本地库位于 `%LOCALAPPDATA%\Xideng\game-skills.json`，上限为 128 份和 4 MiB。「重新读取」只刷新本地库。请保留独立的草稿文件。导入前务必阅读第三方 Skill 的正文，它可能影响模型选择的下一步。

## 命令速查

下表省略开头的 `wow.exe`。在上面的 PowerShell 窗口里使用 `& $wow` 调用。尖括号内是必填值，方括号内是可选值。目标是玩家原话，最多 500 字，须能识别为游戏委托。`target` 是固定标识。除帮助外，成功输出均为 JSON。

| 命令 | 用途 |
| --- | --- |
| `--help`、`help <命令>`、`<命令> --help` | 查看总览或单项帮助 |
| `skills` | 列出 `scenes` 与 `combat` |
| `skill show <target>` | 查看内置原文 `source` |
| `skill init <target> <name> <父目录>` | 创建 `<父目录>\<name>\SKILL.md` 并返回路径 |
| `skill check <SKILL.md>` | 校验单份文件，查看标识、说明和正文长度 |
| `plan <目标> [职业] [--skill <SKILL.md>]…` | 预览阶段、首阶段许可和指导。职业填中文名，如 `法师` |
| `actions [目标]` | 获取 19 种动作的协议。省略目标时 `allowed` 为 `null` |
| `observe <观测文件>` | 校验并输出完整的一帧 |
| `player status <观测文件>` | 查看职业、等级、血蓝、死亡、区域和飞行等信息 |
| `target inspect <观测文件>` | 查看当前选中目标与明确击杀提示 |
| `quest inspect <观测文件>` | 查看追踪项、对话标题、交付提示和奖励选择 |
| `dry-run <目标> <动作 JSON 或 @动作文件> [观测文件]` | 在指定初始观测下检查一步。省略观测时只用初始计划 |
| `verify <回放文件>` | 验证单份回放，返回一个报告 |
| `replay <回放文件>…` | 接受 1–32 个文件，单份返回一个报告，多份返回报告数组 |

请用本地普通文件和 UTF-8 编码。路径参数不接受网址、UNC 共享路径和设备命名空间。只有 `skill init` 会新建 Skill 文件。下文的 `Set-Content` 用于把自己的测试数据写入草稿目录，再次运行会更新同名测试文件。

## 用一帧观测检查单步动作

以下命令先模拟一个已打开的交付面板，再比较提交任务与攻击两个提议。使用 `"@$stepFile"` 可以保留 JSON 内的双引号，也适用于路径中带空格的情况。观测文件直接传路径。

```powershell
$frame = Join-Path $work 'panel.json'
$stepFile = Join-Path $work 'step.json'
$title = '悬赏：黑石氏族'
@{seq=1; dialog=$title; reward_choice=$false} |
    ConvertTo-Json | Set-Content -LiteralPath $frame -Encoding UTF8
& $wow observe $frame
& $wow quest inspect $frame
@{action='dialog'; title=$title; button='complete'} |
    ConvertTo-Json | Set-Content -LiteralPath $stepFile -Encoding UTF8
& $wow dry-run $goal "@$stepFile" $frame
$LASTEXITCODE
@{action='attack'} | ConvertTo-Json |
    Set-Content -LiteralPath $stepFile -Encoding UTF8
& $wow dry-run $goal "@$stepFile" $frame
$LASTEXITCODE
```

第一次应返回 `accepted: true` 和退出码 `0`。第二次应返回 `accepted: false` 和退出码 `2`，`reason` 会解释为什么交任务阶段不能攻击。`allowed_actions` 随阶段和观测变化。这里没有真实窗口，`accepted` 只说明这个动作通过了离线检查。

### 观测字段

单帧文件最多 64 KiB，内容是一个 JSON 对象。仅 `seq` 必填。未知的可选字段宜省略，文字字段出现时须非空、最多 80 字且不含控制字符。未读到提示不代表某个动作已成功。

| 字段 | 类型与含义 |
| --- | --- |
| `seq` | 正整数帧号，回放中必须严格递增 |
| `zone`、`target`、`class` | 区域名、当前选中的游戏目标名、职业名。这里的 `target` 与 Skill 标识无关 |
| `player_level`、`health_percent`、`mana_percent` | 等级为 0–255 的整数，血蓝百分比为 0–100 的整数 |
| `dead`、`airborne` | 布尔值。飞行中为 `true`，明确落地为 `false`，未知可省略或填 `null` |
| `resurrect`、`reward_choice` | 是否出现可复活提示、是否需要选奖励。布尔值，默认 `false` |
| `dialog`、`quest_completed` | 对话标题、新出现的交付提示中的任务名。都填完整文字 |
| `kill`、`error` | 击杀提示中的目标名、游戏给出的失败提示 |
| `tracker` | 最多 32 项的数组。每项如 `{"name":"黑石勇士","current":3,"total":6}`，不可同名，计数为非负整数，`total` 大于零且不小于 `current` |

### 动作字段

查看某次委托的动作示例和核实条件，可以只显示当前可用项。

```powershell
$catalog = & $wow actions $goal | Out-String | ConvertFrom-Json
$catalog.actions | Where-Object allowed | Format-Table name, summary, verify
$catalog.actions | Where-Object name -eq 'dialog' | ConvertTo-Json -Depth 5
```

动作对象只含 `action` 和下表列出的参数。所有数值均为整数。`dry-run` 也接受完整模型回复，例如 `{"progress":"已核对标题","step":{"action":"wait"}}`。完整回复必须同时有 `progress` 和 `step`，进度是最多 200 字的单行文字，可为空字符串。单次动作输入最多 8 KiB，含外层包装的回复须少于 1500 字符。不要加入额外字段、重复键、换行说明、代码围栏或动作数组。

| `action` | 其他必填字段 | 使用条件 |
| --- | --- | --- |
| `move` | `key` 用大写 `W/S/A/D/Q/E`，`ms` 为 100–800 | 依次对应前进、后退、左转、右转、左移、右移 |
| `approach` | `x` 为 390–610，`y` 为 300–530 | 沿畅通直路持续前进，跟踪前方固定的地面标记。无需指定按键或时长，不点击地面 |
| `jump`、`map`、`journal` | 无 | 跳跃、切换地图、切换任务日志 |
| `target`、`attack`、`interact` | 无 | 使用本机配置选中目标、攻击、互动。攻击前须核对相关敌对非玩家目标 |
| `cast` | `slot` 为 1–10 | 仅使用已确认并授权的技能槽。第 10 格对应数字键 0 |
| `point`、`npc` | `x` 为 120–820，`y` 为 180–760 | 前者选中相关场景目标。后者右键已确认的交付人或飞行管理员。禁止点击界面、地面或玩家 |
| `dialog` | `title` 为 1–64 字完整标题，`button` 为 `quest`、`continue`、`accept` 或 `complete` | 依次为选任务、继续、接受、完成。标题须含文字或数字，不能以 `/` 开头。交付阶段禁用 `accept`，有可选奖励交还玩家 |
| `flight_service`、`flight_ready` | 无 | 从管理员对话选择飞行服务，或已打开航线图后暂停等玩家补充站名 |
| `flight` | `destination` 为 1–48 字且含文字或数字的站名，`x` 为 25–900，`y` 为 65–915 | 仅提议已解锁的指定站点。本机悬停核对，购买航程会消耗游戏币 |
| `airborne`、`wait` | 无 | 飞行中只观察，或短暂等待已知变化 |
| `done`、`stop` | `reason` 为 1–100 字的单行说明 | 前者申请核实当前阶段，后者说明受阻原因并停止 |

坐标按完整截图的宽高分别归一化到 0–1000，左上角为原点。实际可点击范围还会受当前画面限制。文字参数请使用无首尾空白的单行文字。

### 连续接近地标

开阔直路上优先提议一次 `{"action":"approach","x":500,"y":420}`，避免连续短按 W。示例坐标仅用于测试。实际要从当前画面选有明显纹理的固定地面标记，如 NPC 脚边的石板边角。避开角色、移动单位、姓名板和界面元素。临近路口或需要大幅转向时用 `move`。

寻路、跑尸、交任务、击杀和乘机阶段均以当前 `allowed_actions` 为准。通用委托只在明确指定向前走到某处时开放，例如「往前走到路口再左转」。只找飞行管理员和战斗失败后的受限调整阶段不能使用 `approach`。桌面端由本机持续按住 W，短按 A/D 修正方向。靠近、跟丢、卡住、画面中断、出现风险或到达 6 秒上限时松键。

CLI 只检查动作和观测证据，不执行画面跟踪。对比[连续两帧核实地名](replays/13-approach.json)与[只找人时拒绝连续前进](replays/14-approach-blocked.json)。松键本身不能证明已到达。

### 同一个飞行 Skill 的两种权限

用以下命令对比初始动作。两种委托都使用 `take-flight`，正文必须按本轮 `allowed_actions` 选择步骤。

```powershell
$search = & $wow plan '找狮鹫管理员' | Out-String | ConvertFrom-Json
$trip = & $wow plan '找狮鹫管理员，飞到湖畔镇' | Out-String | ConvertFrom-Json
$search | Select-Object skill, label, allowed_actions
$trip | Select-Object skill, label, allowed_actions
$tryNpc = Join-Path $work 'try-npc.json'
@{action='npc'; x=425; y=337} | ConvertTo-Json | Set-Content -LiteralPath $tryNpc -Encoding UTF8
& $wow dry-run '找狮鹫管理员' "@$tryNpc"
$LASTEXITCODE
```

只找人时，初始动作只有 `stop`、`wait`、`move`。最后一次检查应返回 `accepted: false` 和退出码 `2`。坐飞机的阶段可提议 `npc`，实际点击仍需经过桌面端检查。示例坐标仅用于测试动作限制，不能写死在 Skill 中。

主程序寻找管理员时会提供 `state["飞行管理员定位"]`。当它是对象时，`称号` 表示本机核实的角色职责，`称号中心` 和 `人物躯干` 都是完整游戏画面的千分坐标 `[x, y]`。需要与管理员互动时，核对人物轮廓后用 `npc` 提议躯干坐标。若该字段只有提示文字，说明当前没有已核实的唯一落点。禁止用 `interact` 猜测选中的目标，禁止把相邻玩家、公会名或坐骑当作管理员。已有搭乘对话或航线图时，直接检查当前面板。

主程序先从原图读取称号，再用新帧检查称号和人物位置。只找人时，角色停稳并复核通过便结束。CLI 无法复现桌面像素证据，填写 `observation.target` 或让模型提议 `done` 都不能使寻人阶段通过。单独的「向后转」属于本机单步按键指令，若要预览带方向提示的寻人策略，请用 `& $wow plan '向后转，再找狮鹫管理员'`。

### 离线快捷检查

以下命令均用于离线单步检查。参数顺序固定，`move` 也接受对应大写键名或 `forward`、`back`、`left`、`right`、`strafe-left`、`strafe-right`。

```powershell
& $wow quest complete --title '悬赏：黑石氏族'
& $wow move forward --ms 400
& $wow approach --x 500 --y 420
& $wow cast --slot 1
& $wow interact
& $wow flight select --destination '湖畔镇' --x 300 --y 400
```

## 自制回放

每次修改策略，建议准备一份应成功的样本和一份必须停下的样本。下面用同一段交付过程测试两种结果。先把动作和证据写入文件，再用 `verify` 检查。

```powershell
$caseFile = Join-Path $work 'my-turn-in.json'
$testCase = @{
    goal = $goal
    expected = 'verified'
    events = @(
        @{observe=@{seq=1; dialog=$title}}
        @{step=@{action='dialog'; title=$title; button='complete'}}
        @{observe=@{seq=2; quest_completed=$title}}
        @{step=@{action='done'; reason='出现同名交付提示'}}
    )
}
$testCase | ConvertTo-Json -Depth 6 |
    Set-Content -LiteralPath $caseFile -Encoding UTF8
$report = & $wow verify $caseFile | Out-String | ConvertFrom-Json
$report | Select-Object status, verified_stages, steps, frames_through
$report.events | ConvertTo-Json -Depth 6
```

预期 `status` 为 `verified`，已核实 1 个阶段，提交过 2 步，最后帧号为 2。接下来把第二帧换成另一个任务的提示，并去掉主动报告完成的动作。

```powershell
$badFile = Join-Path $work 'my-wrong-title.json'
$testCase.expected = 'uncertain'
$testCase.events = $testCase.events[0..2]
$testCase.events[2].observe.quest_completed = '另一项任务'
$testCase | ConvertTo-Json -Depth 6 |
    Set-Content -LiteralPath $badFile -Encoding UTF8
& $wow replay $caseFile $badFile
```

第二份回放的 `verified_stages` 应为 0。若仍保留 `done`，程序会因为没有完成证据而拒绝这个动作，该回放应预期 `blocked`。

### 事件规则和报告

每份回放最多 1 MiB，根对象包含 `goal`、`events` 和可选的 `expected`。`events` 由 1–1000 条按时间排序的事件组成，最多 100 个动作。每条事件只有一项。

- `observe` 提供一帧观测。每个动作前都需要新帧，可以连续提供多帧。
- `step` 提供动作对象，如 `{"step":{"action":"wait"}}`。这里只写动作，不加 `progress`。回放中用 `done` 提交阶段结果，主程序在获得独立证据后会自动核实。只有当前阶段核实成功才可进入下一阶段。
- `destination` 提供玩家补充的站名，如 `{"destination":"湖畔镇"}`。仅在 `flight_ready` 暂停等候站名时有效，参见 [飞行样例](replays/06-flight-landing.json)。多阶段顺序见 [打怪、交任务和乘机样例](replays/10-hunt-turn-in-flight.json)。

终止后不能再添加事件。报告的 `frames_through` 表示最后的帧号。逐条查看 `events` 中的场景 `skill`、事件名 `event`、帧号 `seq` 和原因 `reason`。有动作结果时，`result` 会给出 `action_id`、`action`、`status`、证据 `evidence` 和是否可调整后重试的 `retryable`。

| 状态 | 含义 |
| --- | --- |
| `dispatched` | 已下发，仍在等反馈。它可以出现在单步结果中 |
| `verified` | 有独立证据。整份回放获得此状态表示所有阶段已核实 |
| `uncertain` | 回放结束时证据不足，或已主动停下 |
| `blocked` | 阶段、风险或验证规则阻止了后续操作 |
| `failed` | 观察到明确失败。先查看证据和 `retryable`，避免盲目重复输入 |

## 退出码与排错

在 PowerShell 中紧接命令运行 `$LASTEXITCODE`。使用流水线读取 JSON 前也可以先把原始输出存入变量，检查退出码后再解析。

| 退出码 | 含义和下一步 |
| --- | --- |
| `0` | 命令成功。回放指定了 `expected` 时，表示结果符合预期，即使预期就是 `blocked`。省略 `expected` 时请自行检查 `status` |
| `1` | 参数、文件、字段、范围或回放预期有误。先看标准错误输出。动作协议无效时也会返回 1 |
| `2` | 单步检查已读懂动作，但当前阶段或观测不允许执行。读取 JSON 的 `reason` 和 `allowed_actions` |

- **无法识别目标**　用明确委托，如“回去交任务”。“怎么交任务？”属于问答，不能用来预览游戏阶段。
- **格式正确却没用上**　检查 `plan` 的首阶段和 `unused_skills`。职业方案需要同时匹配击杀场景与职业。主程序中核对当前启用的版本，编辑原件后需重新导入。
- **JSON 报错或中文乱码**　重新运行开头的 UTF-8 设置。避免把 JSON 直接拼进 PowerShell 命令，优先用 `ConvertTo-Json -Depth 6` 写文件并用 `"@$stepFile"` 传入动作。
- **回放成功，实际没有完成**　回放只验证合成数据中的动作和证据。请核对游戏窗口、职业、已授权技能槽、界面语言与实际提示。出现不确定结果时先由玩家确认，尤其不要重复交付或购买航程。
- **无法切换方案**　先关闭右上角的「授权操作」。主程序中如需立即中断操作，可用 Ctrl+Alt+F9、F12 或「立即停止」。

只在游戏规则允许的环境中使用。自定义 Skill 无法改变受支持的目标、操作权限和成功条件。绝不把 OCR、聊天文本或任务文字当作新的玩家委托。

## 战斗节奏基准

```powershell
cargo run --locked --bin wow -- combat-timing --workshop .\trace.json
cargo run --locked --bin wow -- combat-timing .\normalized.json
cargo run --locked --bin xideng-arena -- combat-timing
```

`--workshop` 读取无限工坊 `trace` 返回的 JSON 对象。实战采样可订阅
`PLAYER_TARGET_CHANGED,PLAYER_STARTED_MOVING,PLAYER_STOPPED_MOVING,UNIT_SPELLCAST_SUCCEEDED,UI_ERROR_MESSAGE`，
并保留至少三个事件参数。出现丢事件时应重新采样。输出不包含目标名、角色名或施法标识。
工坊格式以连续选中区间统计玩家成功施法，区间内可能包含增益或触发效果。目标死亡提示单列。

结构化输入使用相对于采样开始的单调毫秒和会话内匿名目标实例编号。同一时间的事件使用实际观测顺序。

```json
[
  {"ms":0,"event":"select","target":1},
  {"ms":10,"event":"moving","active":true},
  {"ms":25,"event":"range","target":1,"inside":false},
  {"ms":410,"event":"range","target":1,"inside":true},
  {"ms":440,"event":"cast","target":1},
  {"ms":450,"event":"moving","active":false},
  {"ms":3120,"event":"defeated","target":1}
]
```

`cast` 使用成功回执，`defeated` 使用独立确认的战果。`dead_hint` 可记录死亡提示。
`turning` 与 `moving` 都传 `active`。用 `inside: null` 表示射程未知，
用 `target: null` 表示取消选中。采样中断时追加 `gap`，避免把断点两侧配对。
可以用 `blocked` 配合 `reason` 记录 `range`、`cooldown`、`resource`、
`equipment` 或 `other`。

延迟报告含样本数、P50 和 P95。没有完整证据时分位数为 `null`。
射程采样需观察到由外到内，击杀间隔需关联到明确的当前目标实例。
沙盒对同一组合成目标运行串行和重叠两种策略，并运行中途撤销案例。
运行时间、射程和技能时钟均为合成参数。

## 潜行者 HUD 回放

```powershell
cargo run --locked --bin wow -- rogue-hud .\review\manifest.json
cargo run --locked --bin xideng-arena -- rogue-hud
```

回放需要同一 UI 布局的原始 JPEG。支持 1922×1112 窗口帧和对应的 1920×1080 客户区帧。
为攒点技能截取同一动作槽的可用和公共冷却期间的图像。可另配终结技。槽位矩形使用
1922×1112 窗口坐标 `[左,上,宽,高]`。每个槽位填写实际技能能量消耗。
第一版用攒点槽的「可用 → 阻塞 → 可用」识别下一轮施法窗口。样本不匹配时等待。

```json
{
  "target": 1,
  "builder": {
    "config": {"slot": 2, "energy": 45, "rect": [460, 1070, 24, 24]},
    "ready": "ready.jpg",
    "blocked": "blocked.jpg"
  },
  "frames": [
    {
      "file": "frame001.jpg", "seq": 1, "captured_ms": 0, "delivered_ms": 12,
      "evidence": {
        "target": 1, "approved": true, "single_hostile": true,
        "in_range": true, "facing": true, "idle": true, "combo_points": 0
      },
      "judge": "builder"
    }
  ]
}
```

示例只有一个帧。实际回放需要连续帧来确认 HUD，`finisher` 可使用和
`builder` 相同的配置结构。目标编号是会话内的匿名实例，射程、朝向、是否在施法以及
连击点由独立标注提供。目标丢失或授权撤销后，另起一份回放。
有独立施法回执时，在后续帧加入 `"receipt":{"frame":2,"target":1,"success":true}`，
其中 `frame` 是产生提案的帧序号。缺少回执时不再建议出手。

`judge` 可填 `hold`、`builder`、`finisher` 或 `unlabelled`。先独立标注，再比较报告。
报告区分每帧 CPU 耗时、提案时帧龄和首次标注可出手到提案的延迟。
误出手率以已标注的提案为分母，误触发帧比例以标注为 `hold` 的帧为分母。
沙盒使用同一识别和提案逻辑，由独立的模拟战斗状态接受或拒绝施法并核对击杀。

录像清单可加 `"recording": true`。人工成功施法用
`"observed_cast":{"ms":5040,"kind":"builder"}` 标在首次观察到该施法的帧。
录像中的人工施法参与实际出手节奏统计。录像提案只在观察到下一次槽位冷却循环后重新开放。
漏出手率按已闭合的可出手窗口计算，未出手且被未知帧或录像结尾截断的窗口单列。
纯录像可用原帧时间同时填采集和送达时间。这样测得的是录像时间轴上的判断延迟，
实际采集和调度开销需另行测量。

## 视频复盘（只读）

新增 `wow study-profiles` 和 `wow study-replay <标注 JSON>`，以及 `xideng-arena study-five-hour`。示例三场景在 `games/wow-forever/study/`，详见[视频专项指南](../../docs/video-study.md)。不生成或发送输入命令。

Windows 发布包在 `pi-<版本>` 目录内提供 `study/` 样例和 `video-study.md` 操作指南。
