# 溪灯 · Xideng

面向游戏的实时多模态陪伴与协作 Agent。Windows 原生 Rust 应用，使用游戏窗口画面、语音和明确授权的上下文帮助玩家理解当前场景。

现有正式版本：**0.16**。开发分支 `xideng/m1-m6` 中 M1–M6 工程回归基线均已通过，未发布新版本、未合并主分支。[公开项目文档站](https://sonyfe25cp.github.io/ai_player/) · [迭代路线图](docs/roadmap.md) · [CHANGELOG](CHANGELOG.md)。

最终代码基线 [bef6b08](https://github.com/sonyfe25cp/ai_player/commit/bef6b08a009c5d0e47d54ca16110e5e383695779) · [双平台 CI](https://github.com/sonyfe25cp/ai_player/actions/runs/51793315602)：

| 平台 | 已执行测试 | 行覆盖率 |
|---|---:|---:|
| Linux Rust | 342/342 | 95.67% |
| Windows Rust | 646/646 | 85.21% |
| Pi / JS | 49/49 | 95.53% |

另 8 项真实环境用例未执行；真实游戏、音频设备和上线性能待验证。M6 两小时虚拟连续观测 15/15 探针、本机识别服务断连降级和证据复核均通过 CI；M5 授权操作新增实现只在独立离线沙盒验证（28/28 探针）。合成数据和 CI 不代表真实客户端操作或硬件时延。完整各轮结果见 [质量报告](docs/quality.md) 与 [发布前验证清单](docs/release-readiness.md)。

## 实验功能 · Mac 与 Windows 语音对话

[Mac 原生版](scripts/mac/README.md)复用 Rust 问答与知识检索，支持单窗口文字识别、快捷键、连续语音、选音色和浮窗。Windows 在原版界面提供语音对话入口。两端均可在没有游戏画面时聊天。鲸鱼娘和甘雨在各自的设备上合成，Windows 用户参见[本地角色安装](scripts/windows-roles/README.md)。

Windows 进入 **设置 → 语音播报 → 声音与试听**，选择微软的 16 组语言与地区、39 个音色，或选择千问的 9 个离线音色。模型问答和解说可跟随播报语言。本地角色接口需另备兼容服务。详见[语言包、实测范围和接入方法](docs/voice-packs.md)。模型、参考音和个人配置需另行准备。

## 0.19 后续实验：视频专项复盘

- [任务、刷怪、战场与九职业视频专项](docs/video-study.md)：12 份公开教学字幕提炼，新增离线复盘 CLI、五小时虚拟观测与独立棋盘执行验证。并非实服自动化或真实视频帧识别；代码基线 [465806c](https://github.com/sonyfe25cp/ai_player/commit/465806c67ce07bb155b970d2af09caf0c5b1bbf9) 的 [GitHub Actions](https://github.com/sonyfe25cp/ai_player/actions/runs/53012778219)：Linux 362/362、95.1371%；Windows 675/675、85.2947%（另 8 项真实环境用例未执行）；Pi 49/49、95.53%。详见[质量报告](docs/quality.md)。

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
cargo run --locked --bin xideng-arena -- authorized-sandbox
cargo run --locked --bin xideng-arena -- long-session
```

Windows 本地打包验证可运行 `.\打包.cmd --local-only --no-pause`。产物位于 `dist/local-<版本>/`，此模式保留仓库的 `VERSION`，不提交或推送。

分发时将主程序与 `pi-<版本>/` 放在一起。运行目录包含 `xideng-arena.exe`、`recognition-server.exe` 和后者自动加载的虚构知识包 `knowledge/cloud-harbor.json`。正式打包流程见 `scripts/package.ps1`。

- [本机近期观测时间线（M4 工程基线通过）](docs/timeline.md) · 连续观测与事件复盘。
- [授权协作沙盒（M5 工程基线通过）](docs/authorized-sandbox.md) · 离线模拟授权、撤销与独立结果核验。
- [只读游戏适配器（M6 工程基线通过）](docs/game-adapters.md) · 版本固定、能力查询和隔离沙盒读回。
- [长会话基线](docs/continuity-benchmark.md) · 7200 个虚拟时钟采样及真实占用上限。
- [发布前验证清单](docs/release-readiness.md) · 工程门槛与真实 Windows / 游戏设备验收。
- [游戏知识查询 API（M3 工程基线）](docs/knowledge-api.md) · 版本、修订、来源与同名歧义。
- [WoW Forever 场景与 CLI](games/wow-forever/README.md)
- [迭代路线图](docs/roadmap.md) · [质量门槛](docs/quality.md) · [提交日志](docs/commit-log.md)
- [GitHub Pages](https://sonyfe25cp.github.io/ai_player/) ([文档站源码](docs/index.html))：公开开发进度，不代表新版本已经发布。

## 隐私与范围

默认以玩家选择的窗口为边界。只读观察不授予操作权限；在线模式可能向所选模型服务发送必要窗口画面或语音。记录、凭据及私人游戏会话不得提交 Git。项目不提供规避反作弊、伪装真人、未经授权输入或联机自动战斗功能的新增实现。
