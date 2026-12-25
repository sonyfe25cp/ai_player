# M6 发布前验证清单

## 工程门槛

开发分支 `xideng/m1-m6`；主分支发布基线仍为 0.16。工程基线通过不等于 v1.0 正式发布。每轮代码/文档有提交记录、两平台全目标 Rust 测试、Pi 构建与全源测试、真实行覆盖率分别严格 >70%、执行用例 100% 通过、文档 Pages 实际部署。最终代码基线 [bef6b08](https://github.com/sonyfe25cp/ai_player/commit/bef6b08a009c5d0e47d54ca16110e5e383695779) 的 [全平台 CI](https://github.com/sonyfe25cp/ai_player/actions/runs/51793315602) 已通过，Linux 342/342（95.6680%）、Windows 646/646（85.2096%）、Pi 49/49（95.53%）；[Pages](https://github.com/sonyfe25cp/ai_player/actions/runs/51793313407) 亦已成功部署。最终结果见 [质量报告](quality.md) 和 [提交记录](commit-log.md)。不同平台或未执行用例不混合统计。

| 项目 | 当前可复现验证 | 真实设备状态 |
|---|---|---|
| M1 捕捉身份/过期 | 合成时序、账本、回环测试 | Windows 真实窗口及性能未测 |
| M2 全双工语音/取消 | 最终转写、回声边界、同帧语音关联与合成回环 | 麦克风、扬声器、线上服务及真实端到端时延未测 |
| M3 游戏知识/剧情 | 固定知识修订、来源、剧透及本机 API | 客户端版本、事实正确率未实测 |
| M4 时序/快慢认知 | 本机地图/等级事件、明确单轮模型摘要 | 实际游戏事件准确度、战术复盘体验未测 |
| M5 明确授权 | 离线两色棋盘独立核验，撤销/超时/未知 | 不表示真实游戏自动操作或实机接管时延已验证 |
| M6 适配器/资源 | 本机适配器 API、虚构知识包；两小时合成连续观测 CI 通过；回环断连退化 CI 通过 | 游戏 FPS、CPU/GPU、两小时真实运行未测 |

## 八项 Windows 环境依赖测试（未执行）

在**另行获准的 Windows 验证环境**、已准备对应本地或在线依赖后，先列出测试，再按项运行。以下命令与名称来自质量门槛日志；目前没有真实设备测试结果。不要为了使覆盖率或通过数好看而删除或隐瞒未执行用例。

```powershell
cargo test --locked --bin companion -- --ignored --list
$TestName = 'desktop::audio::tests::silent_playback_and_interrupt'
cargo test --locked --bin companion $TestName -- --ignored --exact --test-threads=1
```

| 完整测试名 | 前置依赖 |
|---|---|
| `desktop::audio::tests::silent_playback_and_interrupt` | 实际 Windows 输出设备；仅静音 |
| `desktop::audio::tests::silent_stream_plays_before_eof_then_drains` | 实际 Windows 输出设备；仅静音 |
| `desktop::system_voice::tests::synthesize_installed_voices_in_memory` | 已安装 Windows 语音，无音频播放 |
| `desktop::listening::echo_tests::video_echo_is_rejected_but_the_players_question_survives` | 本地 SenseVoice、两种 16kHz 中文 Windows 语音，无音频设备 |
| `desktop::listening::speaker::tests::installed_voices_with_background_dialogue` | 本地 CAM++、SenseVoice、至少两种 16kHz 中文 Windows 语音 |
| `desktop::qwen::process::tests::installed_engine_streams_distinct_lines_and_stops_on_cancel` | 已安装 Qwen3-TTS，无音频播放 |
| `desktop::qwen::tests::local_conversation_voices` | 已安装 Qwen3-TTS 语音包，无播放 |
| `desktop::edge::tests::online_samples_decode_without_playback` | Edge helper；会向 Microsoft 发送固定样例，无播放；需独立在线许可 |

即使这八项全通过，也仍不能替代真实游戏、实际上麦与播报期插话的验证。将它们作为单独分母，不计入默认自动化测试通过数。

## 真实游戏只读试验（均未测；下列为目标而非结果）

- 核对实际安装客户端版本与知识包声明、窗口选择和 HUD 区域，避免以包版本冒充客户端检测。控制关闭；保持操作由玩家本人掌控，不绕过游戏规则。不自动发送任何真实个人数据或录音；如果测试在线识别/模型，另行明确许可。
- 状态识别：在固定场景和手工真值中记录地图、等级及其他被测试字段；记录真值一致/错认/未知的分母。关键状态目标 ≥95% 正确；未知率单独呈现，不用模型猜测填补未知。
- 延迟：现有设置页展示最近采集→识别 P50/P95，以及说完到最终转写/实际首音的 P50/P95。使用真实声画及已接受语句，另记录合格问题总数、成功收到首音数量、取消/失败，绝不只统计成功样本就宣称达标。目标本地状态 P95 ≤800ms；普通问题首个有效语音 P95 ≤1.5s；复杂策略 ≤2s 获得有用初步反馈后续异步；明确授权的模拟/允许环境接管 P95 ≤150ms。当前都未在真实设备测量。
- 资源 A/B：固定硬件、窗口分辨率、FPS 限制、客户端及相同路线/设置，预热后以只读的本地模式进行多次同条件 OFF/ON 交替测试。独立记录平均 FPS、1% low 或 P99 帧时间（定义固定、不可互换）、CPU/GPU、内存（含相关子进程）；目标平均 FPS 降幅 ≤5%，1% low 监控。若需专用帧计时工具，使用准确选择目标进程的本地测量；不要用捕捉帧率替代游戏 FPS。
- 两小时实际连续运行：周期记录进程及工作进程内存、未知/错误、重复播报、音视频权限和断网退化，区分模型调用/费用和纯本机操作；虚拟回归只证明被测的元数据缓冲边界，不证明全进程 RSS、实际能耗和真实长会话。
- 异常与隐私：模拟断网/连接取消和重新授权（本机识别服务断连/错配的回环退化测试已通过第三批 CI）；确认纯文字不带旧图、角色/窗口变化不复用旧证据、过期不执行、明确接管及独立回执。首次使用/会话权限变化不静默扩张授权。

正式发布前需确认所有适用真实环境项目、确认未测项目与回滚路径、审阅隐私及使用范围，再由维护者决定主分支合并和版本标记。当前判定：M1–M6 工程基线通过，真实环境发布验收未完成。现阶段只提交开发分支与公开项目文档，不标记正式 v1.0，待维护者验证真实设备结果并明确决定是否合并。
