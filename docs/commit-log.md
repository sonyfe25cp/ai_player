# M1–M6 迭代提交记录

起点：[`5aba6f96` · build: Xideng 0.16](https://github.com/sonyfe25cp/ai_player/commit/5aba6f96d5c7a6e19e4d0e29e6540a30320c6d17)。

- 开发分支：`xideng/m1-m6`（迭代中；不表示正式发布）。
- [分支提交列表](https://github.com/sonyfe25cp/ai_player/commits/xideng/m1-m6/)

每个里程碑记录范围、提交主题、实际通过的测试、覆盖率以及未验证事项；Git 提交对象为完整 diff 的权威记录。本文件不会在同一个提交中声明自己的 SHA。

| 里程碑 | 提交主题 / 变更 | 质量状态 |
|---|---|---|
| M1 | [`5a4f463`](https://github.com/sonyfe25cp/ai_player/commit/5a4f4636256742c7bd5f1bc4a5f0e9d0aea7f7e1) `M1 WIP: track capture provenance and enforce quality gates`：捕捉帧元数据账本、阅读结果有效期、隔离 Node 启动路径、文档及持续质量门槛 | Linux Rust 293/293、行覆盖率 95.0266%；Pi 47/47、全源文件 JS 行覆盖率 95.55%；Windows 验证待完成（M1 未完成） |
| M1 | [`bb83db6`](https://github.com/sonyfe25cp/ai_player/commit/bb83db68384cabef8774341720730aa173ca9195) `M1 WIP: scope perception sessions and add offline arena`：会话身份、读时校验、数值诊断、合成时序测试入口 | Linux 297/297、95.0638%；合成场景 15/15；质量门槛脚本 3/3；Windows 第二轮 lib 238/238，桌面 293 通过、1 失败、8 真实环境用例跳过，覆盖率未生成 |
| M1 | [`965b878`](https://github.com/sonyfe25cp/ai_player/commit/965b8783f1b634743d309bb811f07c1464e8654f) `M1 WIP: validate frozen-frame provenance and repair OCR fixture`：冻结图发送前验证账本，修复测试夹具中的帧发布顺序 | Linux 297/297、95.0612%；Windows OCR 历史测试通过，冻结图跨会话夹具 1 项失败；未生成 Windows 覆盖率 |
| M1 | [`9456903`](https://github.com/sonyfe25cp/ai_player/commit/9456903d41b1ad7af05b7368ec52bbd256363099) `M1 WIP: bind question attachments to exact capture identity`：同会话冻结图与跨会话拒绝的回归、帧身份传递 | M1 工程基线通过：Linux 297/297、95.0610%；Windows 591/591、84.1013%、8 真实环境用例未执行；Pi 47/47、95.55% |
| M2 | [`090f141`](https://github.com/sonyfe25cp/ai_player/commit/090f141b6233d2a3c1a7a3285f29436444960fe7) `M2 WIP: opt-in voice rephrasing and latency telemetry`：最终转写的新问题优先、两阶段语音延迟统计 | Linux 299/299、95.0762%；Windows 594/594、84.1222%、8 真实环境用例未执行；Pi 47/47、95.55% |
| M2 | [`bf7278c`](https://github.com/sonyfe25cp/ai_player/commit/bf7278cd59cfe456eb426630d41ad8e43ccfece1) `M2 WIP: bind voice-onset timing to accepted replies`：在本机、普通问答、实时和定时路径直接传递语音结束时间，消费和清除待答状态 | Linux 299/299、95.0762%；Windows 595/595、84.1331%、8 真实环境用例未执行；Pi 47/47、95.55% |
| M2 | [`79e164f`](https://github.com/sonyfe25cp/ai_player/commit/79e164feb2548416b4146d1b6de63a646097cb26) `M2 WIP: anchor voice questions to validated capture samples`：本地单帧时间关联、最终转写及会话复核、同帧 OCR | Linux 299/299、95.0762%；Windows 595/595、84.1564%、8 真实环境用例未执行；Pi 47/47、95.55% |
| M2 | [`a1f4af6`](https://github.com/sonyfe25cp/ai_player/commit/a1f4af6dff61c32bcce1ab9743e6ce030933d02c) `M2 WIP: opt-in verified voice barge-in during playback`：会话内实验插话、声纹/回声参考、播报代号与撤销 | Linux 299/299、95.0762%；Windows 597/597、84.1274%、8 真实环境用例未执行；Pi 47/47、95.55% |
| M2 | [`39088d0`](https://github.com/sonyfe25cp/ai_player/commit/39088d069f7e9c79d0f151bedb083e86e3cb998d) `M2 WIP: isolate realtime text turns from queued visual uploads`：媒体代号、固定私密上下文、写线程撤销、恢复新帧 | Linux 301/301、95.0758%；Windows 599/599、84.1762%、8 真实环境用例未执行；Pi 47/47、95.55% |
| M2 | [`565195a`](https://github.com/sonyfe25cp/ai_player/commit/565195a19f7d89a51f457c1ede36f1fd6783a02a) `M2 WIP: synchronize timed vision with accepted speech samples`：定时图文单帧、会话复核、私密上下文固定 | Linux 302/302、95.0989%；Windows 600/600、84.1769%、8 真实环境用例未执行；Pi 47/47、95.55% |
| M2 | [`78ef57a`](https://github.com/sonyfe25cp/ai_player/commit/78ef57a98bde0e8f2d1e234b5c98165fa2c58696) `M2 WIP: anchor OpenAI realtime visual turns to confirmed speech`：历史单帧、媒体代号、写入前复核 | M2 工程基线通过：Linux 304/304、95.0680%；Windows 602/602、84.1945%、8 真实环境用例未执行；Pi 47/47、95.55% |
| M3 | [`e13f39a`](https://github.com/sonyfe25cp/ai_player/commit/e13f39a2c8ac702c0404c8d418533de09cfca04e) `M3 WIP: pin knowledge scope and expose versioned provenance`：每轮版本固定、来源证据、同名歧义、端点 | Linux 307/307、95.1054%；Windows 605/605、84.2344%、8 真实环境用例未执行；Pi 49/49、95.53% |
| M3 | [`e16df2b`](https://github.com/sonyfe25cp/ai_player/commit/e16df2b5450768220b80967f5a228b63a670e339) `M3 WIP: default to spoiler-safe retrieval and local disclosure`：标记剧透、默认安全检索、明确本机查看 | Linux 309/309、95.1377%；Windows 608/608、84.2807%、8 真实环境用例未执行；Pi 49/49、95.53% |
| M3 | [`2867310`](https://github.com/sonyfe25cp/ai_player/commit/2867310986d6361177b2514aa5b863684a39e8c3) `M3 WIP: bind deterministic source cards to completed replies`：宿主检索来源与同一问答交付 | Linux 313/313、95.1922%；Windows lib 251/251，桌面 299 通过/1 失败/8 环境用例未执行，覆盖率未生成；Pi 49/49、95.53% |
| M3 | [`c5e9b34`](https://github.com/sonyfe25cp/ai_player/commit/c5e9b341639c02f79309264dfe033752ae02624e) `M3 WIP: deliver ordinary answer sources atomically`：普通问答引用与唯一终态同一事件；既有语音夹具断言仍保留 | M3 工程基线通过：Linux 313/313、95.1922%；Windows 613/613、84.3699%、8 真实环境用例未执行；Pi 49/49、95.53% |
| M4 | [`a23ded6`](https://github.com/sonyfe25cp/ai_player/commit/a23ded60004c30db149eab8d1adb755ec113f774) `M4 WIP: retain bounded confirmed scene transitions`：本机连续观测时间线、作用域和未知边界 | Linux 317/317、95.2891%；Windows 618/618、84.4749%、8 真实环境用例未执行；Pi 49/49、95.53% |
| M4 | [`1503270`](https://github.com/sonyfe25cp/ai_player/commit/15032706a12b4c76599d80a29938360a3f54b8b3) `M4 WIP: answer explicit recent-observation questions locally`：统一面板和本机快速复盘的当前样本边界 | Linux 318/318、95.3153%；Windows 621/621、84.5615%、8 真实环境用例未执行；Pi 49/49、95.53% |
| M4 | [`767fcca`](https://github.com/sonyfe25cp/ai_player/commit/767fccadba609b2e5bddbfbaacb740b3a801db6a) `M4 WIP: share explicit one-turn observation evidence with ordinary QA`：本机事实与模型单轮共享有界证据 | M4 工程基线通过：Linux 320/320、95.3260%；Windows 624/624、84.6705%、8 真实环境用例未执行；Pi 49/49、95.53% |
| M5 | [`f065c1d`](https://github.com/sonyfe25cp/ai_player/commit/f065c1d9090a6c5c0f77db3ac9882e44dee76d8b) `M5 WIP: verify bounded authorization in an offline sandbox`：两色棋盘、单次授权与独立结果证据 | Linux 325/325、95.3853%；Windows 629/629、84.8030%、8 真实环境用例未执行；Pi 49/49、95.53% |
| M5 | [`5ac03f2`](https://github.com/sonyfe25cp/ai_player/commit/5ac03f20d1f4dec72eadf43630ad638269fd7de6) `M5 WIP: expose inspectable receipts in a bounded sandbox session`：结构化回执及 stdin 交互入口 | M5 沙盒工程基线通过：Linux 333/333、95.4455%；Windows 637/637、84.9082%、8 真实环境用例未执行；Pi 49/49、95.53% |
| M6 | [`d8683f2`](https://github.com/sonyfe25cp/ai_player/commit/d8683f2815854527c5290ce08ff427e66582cc3a) `M6 WIP: isolate versioned read-only game adapters`：固定包识别、适配器能力查询与独立沙盒读回 | Linux 337/337、95.5642%；Windows 641/641、85.0492%、8 真实环境用例未执行；Pi 49/49、95.53% |
| M6 | [`75dcba6`](https://github.com/sonyfe25cp/ai_player/commit/75dcba66dfeb37a4e81b68e257fbab3d0f9cd415) `M6 WIP: replay two virtual hours and document release gates`：长会话元数据占用与验收清单 | Linux 339/339、95.6072%；Windows 643/643、85.1458%、8 真实环境用例未执行；Pi 49/49、95.53% |
| M6 | [`bef6b08`](https://github.com/sonyfe25cp/ai_player/commit/bef6b08a009c5d0e47d54ca16110e5e383695779) `M6 WIP: keep loopback recognition bounded and locally corroborated`：回环复核、断连冷却与安全本机退化 | M6 工程基线通过：Linux 342/342、95.6680%；Windows 646/646、85.2096%、8 真实环境用例未执行；Pi 49/49、95.53% |
| M1–M6 验收 | `docs: record M1-M6 engineering verification and release blockers`：同步最终代码基线 CI、文档及实机发布约束 | 仅文档变更；最终代码基线仍为 bef6b08 |

## 0.19 后续专项

- `feat: add offline video study and bounded session review`：12 份公开视频字幕来源、九职业复盘目录、三类标注回放、5 小时虚拟时间轴；修复 0.19 已知两项质量回归。云端 Linux 362/362、95.1411%；Pi 49/49、95.53%；五小时两套复盘与独立棋盘长序列通过；代码基线 [465806c](https://github.com/sonyfe25cp/ai_player/commit/465806c67ce07bb155b970d2af09caf0c5b1bbf9) [GitHub Actions](https://github.com/sonyfe25cp/ai_player/actions/runs/53012778219) Linux 362/362、95.1371%；Windows 675/675、85.2947%（另 8 项真实环境用例未执行），Pi 49/49、95.53%。首次 Windows 两项 Pi 回环用例超时，原提交重跑通过；未改断言。真实视频帧识别、实机测试及上线性能尚未验证。
- `docs: record video-study cross-platform quality verification`：同步同一代码基线的实际 CI 结果、冷启动超时的不确定性与实机验证边界；仅文档变更。
