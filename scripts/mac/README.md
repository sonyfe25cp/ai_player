# 溪灯 macOS 客户端

使用 macOS 14+ 的 AppKit、SwiftUI、ScreenCaptureKit、Vision、AVFoundation 和 Carbon 热键。已在 Apple Silicon 上以 Swift 6.4 编译。需要 Rust 2024 与 macOS 命令行开发工具。下列命令从仓库根目录运行，打包前先退出正在使用的新版溪灯，或传入其他输出目录。

```sh
cargo test --locked --example xideng
cargo build --locked --release --example xideng --bin wow
scripts/mac/build.sh "$PWD/target/release/examples/xideng"
codesign --verify --deep --strict "../溪灯语音包/溪灯.app"
scripts/mac/tools/smoke.sh "$PWD/../溪灯语音包/溪灯.app"
```

默认输出到仓库相邻的「溪灯语音包」。第二个位置参数可指定输出目录。构建会先编译到临时目录，完成本机签名和校验后再替换应用。本机签名仅用于本机测试，重新签名后系统可能再次询问麦克风和屏幕录制权限。

## 本机资源

- 构建读取相邻语音包中的 local-voices.json、鲸鱼娘/鲸鱼娘试听.html 和甘雨/甘雨试听.html。清单合并 data/examples 下两个角色的 JSON 数组。试听页由 scripts/jingjing 中的 build_preview.py 和 build_ganyu.py 从个人样本生成。未纳入仓库的模型和试听内容受各自的使用条款约束。
- 默认连接本机 OpenAI 兼容服务 http://127.0.0.1:8017/v1 的 qwen4-splash。对话走 examples/xideng.rs 中的 ask，题目、最近五轮、可选本机 OCR 及偏好通过标准输入传递。资料检索 search 无需问答模型。models 用于查询本机模型列表。
- 本机脚本 ~/Models/Xideng-Jingjing/work/asr/transcribe 接受一个 16 kHz、单声道、PCM16 WAV 文件，输出文件名、制表符和普通话转写。Swift 负责取消、计时和临时文件清理。两个角色使用独立的 ~/Models/Xideng-Jingjing 和 ~/Models/Xideng-Ganyu 环境，启动器在 scripts/jingjing。系统声音使用 AVSpeechSynthesizer。
- 录音及单窗口捕捉由用户分别开启。列表刷新时才请求录屏权限，选定窗口并开始后再取帧。捕捉中断会清空预览，停止后不会自动改为整屏。游戏进程和聊天不接受任何输入。
- tools/smoke.sh 创建独立标识的临时测试应用。验证首页、九项设置、复盘示例、游戏窗口匹配、测试图 OCR、资料检索、问答追问、角色合成和转写。使用固定测试文本，需上述本机服务与资源。测试保留临时路径供检查，无扬声器播放，不采集麦克风或屏幕。真机需另验输入、权限、全屏焦点、实际任务日志清晰度和回声。

## 1.4 语音稳定性与快速响应

快速响应默认启用。连续语音在 900 ms 静音后提交，关闭快速响应后恢复原间隔。启用语音输入后，ASR.swift 通过私有管道把音频交给 asr.py 中的 SenseVoice 进程，识别结果按请求 ID 配对。失败时调用原单次转写脚本。启动应用时不申请麦克风权限。

RoleStream.swift 预加载选中的角色，通过私有管道接收 PCM16，根据生成速度缓冲音频后交给 AVAudioPlayerNode 连续播放。鲸鱼娘通常缓冲至少 1.2 秒，甘雨为 1.45 秒，较短的回答会等到合成完成。超过 80 字按自然标点分段，仍共用同一播放队列。鲸鱼娘在本机用 breeze/build.sh 链接 ~/Models/Xideng-Jingjing/cpp 中预先构建的库，需要 libbreeze_core.a 和对应的 ggml 动态库。甘雨使用 ~/Models/Xideng-Ganyu 中的 Python 环境。流式路径失效且还未开始播放时，退回原本机 WAV 服务。连续对话结束后，角色进程闲置 120 秒退出。

以下回归测试复用前述构建和下文的合成语音目录。角色测试采用离线渲染，不播放到扬声器。

```sh
out="$(mktemp -d)"
swiftc -parse-as-library -O scripts/mac/{RoleStream,tools/RoleTests}.swift -o "$out/test-roles"
"$out/test-roles" "$PWD/../溪灯语音包/溪灯.app"
python3 -I -B scripts/mac/tools/test_ganyu_stream.py
swiftc -parse-as-library -O scripts/mac/{ASR,tools/ASRTests}.swift -o "$out/test-asr"
"$out/test-asr" "$PWD/scripts/mac/asr.py" "$FIXTURES"
```

## 1.2 会话复盘与游戏窗口

构建时从同一 profile 取出 xideng 和 wow 两个可执行文件，把当前 Git 分支和基础提交写入 Info.plist 的 XidengSourceBranch 和 XidengRevision。两项仅标明基础版本，本地未提交改动也会参与编译。打包阶段通过 wow study-profiles 和 study-replay 验证九职业与三份复盘示例。左栏「会话复盘」可以加载示例或导入本地 JSON 标注，格式见 [video-study.md](../../docs/video-study.md)。

「刷新窗口」按进程标识优先列出魔兽世界，只有一个游戏窗口时预选它。「开始捕捉」才开始读取所选窗口。游戏窗口不可见时停止读取并清空预览。

## 连续语音与插话

⌃⌥L 开关连续语音，⌃⌥J 单次提问或退出连续语音。播报过程中换音色只中断当前播报，保留会话。语音合成失败时仍可继续听取下一句。说「退出连续语音」也能结束。

默认保留轮流对话。两种连续模式共用 LiveInput。轮流对话在回答期间直接丢弃麦克风输入，保留连接。LiveInput 负责独立的 AVAudioEngine 输入和转换。VoiceSegmenter 以 20 ms 帧检测语音，保留开头并在尾音后 900 ms（关闭快速响应时为 1000 ms）提交。LiveConversation 把每个问题的 20 秒音频块合并转写，最多 60 秒提交一次。转写独立于模型请求及播报。只对与播放或短暂尾音重叠的录音做文本及拼音比对，不能替代声学回声消除。持续收音期间状态栏会保持录音提示，退出、设备变更及转写故障会终止收音。

单独构建到其他目录，避免替换正在运行的版本。下列测试在临时应用中使用模拟问答和播放状态，不使用真实麦克风或扬声器。

```sh
out="$(mktemp -d)"
scripts/mac/build.sh "$PWD/target/release/examples/xideng" "$out"
scripts/mac/tools/live-tests.sh "$out/溪灯.app"
```

向 live-tests.sh 传入第二个参数作为本地测试音频目录，可增加 SenseVoice 音频回归。准备 44 字节头的 16 kHz 单声道 PCM16 WAV。answer.wav 为 LiveTests.swift 中 sample 的语音，follow.wav 为「那最后找谁交任务」，question.wav 为「剿灭狗头人这个任务怎么做」，stop.wav 为「退出连续语音」。这些合成音频不进入应用或源码仓库。
