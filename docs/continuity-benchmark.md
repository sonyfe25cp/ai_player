# Xideng Arena · 两小时虚拟连续观测（M6 第二批 CI 通过）

```sh
cargo run --locked --bin xideng-arena -- long-session
cargo test --locked --lib continuity:: -- --test-threads=1
cargo test --locked --test session_arena -- --test-threads=1
```

运行实际只读适配器、FrameLedger、CompanionState、Timeline 和 LatencyWindow。固定合成地图标签交替和虚构角色，不连接游戏、模型、麦克风或真实输入。7200 个一秒虚拟采样时刻（包括 6 个显式缺失帧）；一次故意提交不匹配的知识修订；覆盖重复样本、旧帧淘汰、可见性中断、HUD 消失/恢复、A-B-A 尺寸变化、角色切换和新捕捉会话。输出 `xideng-arena/1` JSON，所有探针有明确通过/失败，失败退出非零。

## 结果含义

- `scheduled_frames` / `omitted_frames` / `accepted_frames` / `accepted_recognitions` / `accepted_timeline_samples` 是独立计数，不因失败而缩小预期分母。角色切换确认帧清空时间线，不向新角色写旧事件；错误修订帧拒绝识别时间线。
- `peak` 从生产结构的实际保留元素长度取得，而不是 UI 截断后的数量：帧记录和识别/语音时延窗口各最多 96 条，时间线与近期播报各最多 32 条。每个窗口应达到上限而不增长；它不包含整进程内存计算或 SQLite 体积。
- `unknown_field_samples` 为至少一个字段缺失/尚不稳定的合成时刻，不等于真实识别错误率。最近事件只属于本捕捉身份且在 120 秒范围内。
- `injected_*_p50_ms/p95_ms` 是预设数字时延的最后一个有界窗口统计，用来验证分位数记录与淘汰，**不是实际 OCR/TTS 或问答时延**。
- `clock=virtual_seconds_not_wall_time`：快速推进合成时钟，不表示运行了真实的两小时，也不测真实帧率、真实设备内存或游戏性能。单独测量此 CLI 耗时也只是纯模拟工作负载耗时。

真实游戏与音频数据仍需在符合游戏规则、玩家控制的 Windows 环境单独验证。参见 [发布前验收清单](release-readiness.md)。

## 本轮云端实测（合成 CLI）

实际运行与重复运行的 JSON 逐字节一致，15/15 探针通过。7200 个计划帧，缺失 6，接受 7194 帧、7193 次识别和 7192 个时间线样本；2384 次确认地图变化，23 个未知字段采样时刻。实际保留峰值为帧/识别时延/语音时延各 96，时间线/近期播报各 32。注入识别时延 P50/P95 为 71/115ms，注入语音时延 301/345ms；只测试数值窗口。单次 Linux debug 模拟进程墙钟约 0.95 秒，Linux child peak RSS 粗略统计 8192 KiB（含启动/继承开销）；这两项仅描述该合成进程，不是生产应用持续内存、真实设备时延或 FPS，不能与游戏性能目标比较。全量 Linux 339/339、Windows 643/643、Pi 49/49，[两平台插桩 CI](https://github.com/sonyfe25cp/ai_player/actions/runs/51790779333) 已通过（8 真实环境用例未执行）。
