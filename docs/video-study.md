# 无限服视频专项：连续观测与录像复盘（实验）

2027-01-01，基于开发分支 0.19（`90e2ebc`）继续。这个迭代提供**只读录像审阅**，不提供输入计划、按键、鼠标、排队、自动复活、自动战斗或反作弊规避，不接入联机战场实时对抗。真人策略讨论适用于赛前或赛后；受明确允许的离线/测试环境继续沿用 M5 沙盒。参见[暴雪使用协议](https://www.blizzard.com/en-us/legal/08b946df-660a-40e4-a072-1fbde65173b1/blizzard-end-user-license-agreement)。

## 本轮视频资料

在云电脑打开 YouTube 并读取 12 份字幕，通过关键词和上下文定位片段。字幕可能识别错误，教学视频也可能属于不同版本。以下为原创提炼的观察维度，**不是逐帧标注、模型训练、真实出手延迟或对国服当前数值的验证**。未在仓库保存原视频、字幕、玩家身份、语音或截图。

| 范围 | 视频及片段 | 复盘关注点 |
| --- | --- | --- |
| 任务 | [湿地全任务实况](https://www.youtube.com/watch?v=6CCOIK1t4fY&t=1653s) 27:33 | 完成目标与任务交付分开核实；路线和队友任务不一定一致 |
| 刷怪 | [仅刷怪升级案例](https://www.youtube.com/watch?v=tpdWCh2w6T8&t=267s) 4:27、9:40 | 比较击杀、空跑和恢复时间；单例效率不能外推为普遍表现 |
| 战场 | [新版奥山实况解说](https://www.youtube.com/watch?v=9Sd-QEBG96c&t=517s) 8:37 | 目标状态与墓地会改变战局；不可把旧版直冲经验视为胜利条件 |
| 潜行者 | [Saltii](https://www.youtube.com/watch?v=EV3cZzE2Y6o&t=75s) 1:15、4:12 | 能量储备、连击与额外目标，不能只看出手次数 |
| 术士 | [练级讲解](https://www.youtube.com/watch?v=8-S3MKZwh0Y&t=207s) 3:27、6:50 | 宠物、持续状态、生命与法力互相影响 |
| 法师 | [新手实况](https://www.youtube.com/watch?v=C6tyj99BsdY&t=1209s) 20:09、38:11 | 读条和法力恢复需独立观察 |
| 战士 | [练级讲解](https://www.youtube.com/watch?v=Buy3XuREb6M&t=340s) 5:40、14:07 | 怒气、姿态、装备和击杀后恢复 |
| 猎人 | [练级讲解](https://www.youtube.com/watch?v=UCPSHXRav74&t=287s) 4:47、5:09 | 射程和宠物状态，区分远程与近战专精 |
| 德鲁伊 | [四职责讲解](https://www.youtube.com/watch?v=ng0Foxd2hu4&t=244s) 4:04、6:48 | 形态与资源变化，恢复和输出的职责差异 |
| 牧师 | [练级讲解](https://www.youtube.com/watch?v=VOEQZCAQYI0&t=373s) 6:13、6:41 | 法力、护盾、施法与治疗职责 |
| 圣骑士 | [全职责讲解](https://www.youtube.com/watch?v=gglu4t0dhaw&t=314s) 5:14、7:31 | 法力与圣印、治疗和防护；该视频存在过时天赋描述，不采纳具体配装/天赋数值 |
| 萨满祭司 | [练级讲解](https://www.youtube.com/watch?v=_HKWjknWtsM&t=465s) 7:45、9:30 | 图腾与法力、不同专精；热修导致版本差异 |

## 使用方法

在 Windows 发布包的 `pi-<版本>` 目录运行：

```powershell
.\wow.exe study-profiles
.\wow.exe study-replay .\study\quest.json
.\wow.exe study-replay .\study\farming.json
.\wow.exe study-replay .\study\battleground.json
.\xideng-arena.exe study-five-hour
.\xideng-arena.exe sandbox-long-sequence
```

从源码运行：

```sh
cargo run --locked --bin wow -- study-profiles
cargo run --locked --bin wow -- study-replay games/wow-forever/study/quest.json
cargo run --locked --bin wow -- study-replay games/wow-forever/study/farming.json
cargo run --locked --bin wow -- study-replay games/wow-forever/study/battleground.json
cargo run --locked --bin xideng-arena -- study-five-hour
cargo run --locked --bin xideng-arena -- sandbox-long-sequence
```

`study-profiles` 返回九职业和三场景固定复盘主题及引用。`study-replay` 接收本地人工标注 JSON，只统计观察阶段与连续性，无游戏动作输出。每份 trace 有 `scenario`（quest/farming/battleground）和 `samples`，每个 sample 含正整数 seq、相对毫秒 ms、phase（unknown/preparation/travel/engagement/recovery/outcome/exit），可选 episode（匿名、单调递增的轮次编号，默认1）。阶段是统一的离线观察标签，不代表完整战场流程；标注者负责依据视频或测试场景，无法确认则填写 unknown。

输出区分确认阶段（final_phase）、待确认新阶段（pending_phase）、独立观察结局、恢复、断点、拒绝样本。仅同阶段连续两次观察才确认；未知、超过5秒的空白或序号缺口不跨越归因。结局和退出证据独立计数，每轮各最多一次；旧轮次、重复和逆序不推进计数。最多 36,001 条标注、4 MiB 和5小时虚拟跨度，累计结果不会持久化。一次会话仅固定一种场景；不是排队或战斗控制器，也不是人类行为模仿模型。

## 独立的长时执行沙盒

`sandbox-long-sequence` 使用 M5 原有两色棋盘，不是魔兽战场。它执行30个独立测试棋盘的单次选择并从模拟器读取后续实际状态。每个棋盘只有独立的夹具授权，不复用前一轮许可。期望27次独立核验、3次未知（未改变、观测丢失和截止未核验）；明确拒绝一次跨棋盘旧提案及一次截止后读回；验证断点后新棋盘可凭新夹具授权重新工作。无真实输入、外部命令、游戏模拟或网络，测试数据不能作为实服代打方案。

## 验证计划

- 三类场景均提供独立的**人工构造**标注样本，而非伪装成真实录像标注。
- 五小时测试：18,001 条虚拟时间轴采样，设置30次人工构造的结局、30次恢复；验证连续计数与到期停止，不声称一场只需10分钟。故障夹具中一轮丢失结局、最后一轮到期未完结，另有旧轮次及截止后样本各一条被拒绝，期望28个唯一结局与退出，以及2轮未知/未完结。
- 回归断点、重复、逆序、未知、截止和无历史结局；一律不调用模型、游戏或输入接口。
- 下一阶段：征得录像作者许可或使用用户自己的录像，按同一标注协议构建真实帧样本，分开开发/留出验证集；比较人工标注一致性、阶段识别准确率、误判和未知比例。不能把自动字幕时间当真实操作时间。
- 实机性能、窗口识别、在线环境和实机 FPS 尚未验证。保持原项目授权及 PvP 边界，不合并 main、不发布版本。
