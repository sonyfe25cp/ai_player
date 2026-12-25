# 质量门槛与测试

每阶段执行锁定依赖、格式检查、Rust 全量测试、Pi 构建和全量测试、真实代码行覆盖率计算。Rust Linux 和 Windows 分别报告，Node 单独报告；各目标适用项目源码覆盖率严格大于 70%，测试必须 100% 通过。不能以新模块或单一平台覆盖率代替完整项目覆盖率，不允许删失败用例或跳过必要的 Windows 入口验证。

## 初始基线

- 0.16 主分支 `5aba6f96d5c7a6e19e4d0e29e6540a30320c6d17`。
- 云端 Linux 初次执行：Pi 源码测试 30/30，Pi bundle 构建成功；Rust lib 测试 218/232，14 项失败，主要为隔离进程找不到非系统 Node 安装路径及相关超时。
- M1 开发态：修复绝对 Node 路径解析后，Linux Rust 全目标串行测试 **293/293 通过、0 跳过**；较早并行执行存在 1 项 Realtime 连接重置，单测重跑及全量串行均通过。
- Pi bundle 构建成功；源码和独立 bundle 全部 **47/47 测试通过**，全源文件 JS 行覆盖率 **95.55%**（包含未执行的 build.mjs；运行时三个源文件 99.46%），分支覆盖率 86.07%。
- Windows 实机、游戏客户端：尚未验证。
- 加覆盖率插桩的 Linux 全目标测试再次 293/293 通过，**Rust 行覆盖率 18,209/19,162 = 95.0266%**。这是 Linux 编译到的项目代码覆盖率，不包含 Windows-only 桌面源码。Windows 独立质量检查与实际入口验证待完成，故 M1 仍开发中。

详细结果按迭代追加；所有真实数据、用户录制或原始窗口画面应保留在本地，不进入仓库。

## Windows CI 首轮（5a4f463）

Ubuntu [质量任务](https://github.com/sonyfe25cp/ai_player/actions/runs/51743575132) 通过；Windows Pi 47/47、全 JS 行覆盖率 95.55%，Rust 跨平台 lib 236 项通过，但桌面测试在本机 HUD OCR 缺失证据的 fallback 测试处发生 Windows 原生访问异常（0xc0000005），未得到 Windows 覆盖率报告。随后引入明确的缺失 OCR 证据注入与 WinRT 语言支持预检；原因是否完全解决待新 CI 验证。已有依赖真实音频设备和外部语音服务的 opt-in 测试未被视为通过。

## M1 第二批开发验证

- Linux 全目标插桩测试 **297/297 通过（0 跳过）**；行覆盖率 **18,469/19,428 = 95.0638%**。独立 CLI 实际执行合成场景，15/15 探针正确；质量门槛脚本 3/3 测试通过。
- Windows OCR 创建预检依据 [Microsoft WinRT 文档](https://learn.microsoft.com/en-us/uwp/api/windows.media.ocr.ocrengine.trycreatefromlanguage)。首轮 CI 的原生访问异常尚未确定根因，修正后等待新的 Windows CI；不能称为已修复。
- [公开文档站](https://sonyfe25cp.github.io/ai_player/) 已完成部署并实际打开验证；资料范围仅开发分支 docs/。
