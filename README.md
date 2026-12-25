# 溪灯 · Xideng

面向游戏的实时多模态陪伴与协作 Agent。Windows 原生 Rust 应用，使用游戏窗口画面、语音和明确授权的上下文帮助玩家理解当前场景。

现有版本：**0.16**。M1–M5 工程回归基线已通过，M6 正在开发，未发布新版本。[公开项目文档站](https://sonyfe25cp.github.io/ai_player/)。M3 最终：Linux 313/313、95.19%；Windows 613/613、84.37%（8 真实环境用例未执行）；Pi 49/49、95.53%。版本化查询、本机剧透控制与确定性来源卡双平台通过。M4 首批本机连续观测时间线 CI 通过：Linux 317/317、95.29%；Windows 618/618、84.47%（另 8 项真实环境用例未执行）。第二批本机语音/文本事实复盘通过：Linux 318/318、95.32%；Windows 621/621、84.56%。第三批显式共享本轮近期观测摘要 CI 通过：Linux 320/320、95.33%；Windows 624/624、84.67%（8 个真实环境用例未执行）；Pi 49/49、95.53%。M5 首批离线两色棋盘授权/独立回执沙盒 CI 通过：Linux 325/325、95.39%；Windows 629/629、84.80%；第二批结构化回执及交互式 CLI CI 通过：Linux 333/333、95.45%；Windows 637/637、84.91%（8 真实环境用例未执行）；Pi 49/49、95.53%。M6 首批只读游戏适配器与本机能力查询通过：Linux 337/337、95.56%；Windows 641/641、85.05%（8 真实环境用例未执行）；Pi 49/49、95.53%。第二批两小时虚拟连续观测回归及发布检查清单待 CI。M2 OpenAI 实时声画关联已通过 CI，百炼沿用当前帧策略。实机游戏性能待验证。新功能、测试状态以 [CHANGELOG](CHANGELOG.md)、[路线图](docs/roadmap.md) 和 [质量报告](docs/quality.md) 为准。

## 已有能力（0.16）

- 窗口捕捉、Windows OCR、局部视觉识别与 HUD 分析。
- 本地语音识别与可选在线视觉模型、语音播报。
- 游戏知识包、剧情解读、任务提示、对话与用户控制的记忆。
- 已有 WoW Forever 场景协议、离线回放及明确授权的交互边界；只在游戏规则允许的环境使用。联机环境优先采用观察、讨论和玩家自行操作。
- 输入不由模型直接持有；权限撤销、用户接管、画面失效和独立核验不可绕过。

## 开发

需要 Rust stable（edition 2024）和 Node.js 22.19+。Windows 实机桌面端需要 Windows SDK、OCR 语言能力及相关本地模型。

```sh
npm --prefix agent ci --ignore-scripts
npm --prefix agent run build
npm --prefix agent test
cargo fmt --all -- --check
cargo test --locked --all-targets -- --test-threads=1
cargo run --locked --bin xideng-arena -- capture-provenance
```

正式 Windows 打包见 `scripts/package.ps1`；构建与源码推送分离，未经验证的分支不可作为正式发布。

- [本机近期观测时间线（M4 工程基线通过）](docs/timeline.md) · 连续观测与事件复盘。
- [授权协作沙盒（M5 工程基线通过）](docs/authorized-sandbox.md) · 离线模拟授权、撤销与独立结果核验。
- [只读游戏适配器（M6 开发中）](docs/game-adapters.md) · 版本固定、能力查询和隔离沙盒读回。
- [长会话基线](docs/continuity-benchmark.md) · 7200 个虚拟时钟采样及真实占用上限。
- [发布前验证清单](docs/release-readiness.md) · 工程门槛与真实 Windows / 游戏设备验收。
- [游戏知识查询 API（M3 工程基线）](docs/knowledge-api.md) · 版本、修订、来源与同名歧义。
- [WoW Forever 场景与 CLI](games/wow-forever/README.md)
- [迭代路线图](docs/roadmap.md) · [质量门槛](docs/quality.md) · [提交日志](docs/commit-log.md)
- [GitHub Pages](https://sonyfe25cp.github.io/ai_player/) ([文档站源码](docs/index.html))：公开开发进度，不代表新版本已经发布。

## 隐私与范围

默认以玩家选择的窗口为边界。只读观察不授予操作权限；在线模式可能向所选模型服务发送必要窗口画面或语音。记录、凭据及私人游戏会话不得提交 Git。项目不提供规避反作弊、伪装真人、未经授权输入或联机自动战斗功能的新增实现。
