# Changelog

## Unreleased — M1–M6 development

- M1 开发中：新增每个捕捉会话独立的有界帧元数据账本，识别结果需来自已发布帧；窗口重显和尺寸变化使先前识别结果失效。
- M1 开发中：帧身份绑定各捕捉会话，查询时复核过期或异会话观测；设置中提供数值诊断（发布/拒绝帧、几何变更、失效和帧年龄），不保存原始画面。
- 本机诊断增加有效识别的有界 P50/P95，拒绝重复或失效帧。Windows OCR 创建前检查语言能力；fallback 测试注入缺失证据，而非调用宿主 OCR。
- 冻结图在编码发送前复核仍属于当前几何周期内的已发布帧；修正 Windows OCR 历史夹具，增加伪造帧与 A-B-A 时序验证。
- 新增离线 `xideng-arena capture-provenance`：合成时间线的 15 个元数据检查，不调用游戏或模型，不代表实际设备性能。
- 开发态 Pi 在清理 worker 环境前解析 PATH 中的绝对 Node.js 路径，保留既有进程隔离。
- 建立公开项目文档、路线图和质量门槛。此分支的改动未经全平台质量门槛确认前，不视为已发布版本。

## 0.16

现有 Windows companion、实时视觉对话、本地识别、语音、知识包与 WoW 场景协议。基线提交：[`5aba6f9`](https://github.com/sonyfe25cp/ai_player/commit/5aba6f96d5c7a6e19e4d0e29e6540a30320c6d17)。
