# 溪灯多语种播报与角色音色

语音功能基于 `xideng/m1-m6` 的 [0.19 后续实验 210d523](https://github.com/sonyfe25cp/ai_player/tree/210d5232e01873c1acacc746e6fe171aaa0beabf)。原版 Windows 界面和 [Mac 1.4 原生版](../scripts/mac/README.md)分开构建。下列设置名称以 Windows 为准。

## 怎么用

Windows 左侧「语音对话」可检查问答模型、麦克风和播报音色。首次在「语音输入」安装 SenseVoice 并测音量。打开「按一下说话」或「连续语音」即可提问，无需先捕捉画面。两个角色可用[本地安装工具](../scripts/windows-roles/README.md)分别配置。

在 **设置 → 语音播报 → 声音与试听** 勾选「启用语音播报」。

| 选择 | 使用方式 | 文字流向 |
| --- | --- | --- |
| 微软 | 安装组件，选播报语言和音色，点击试听 | 试听只发内置固定句。勾选允许发送后，朗读内容才发往微软 |
| 千问 | 安装原来的 1.7B 离线组件，按音色选择语言，再选语气 | 本机推理。已安装原版的用户无需为新增四个音色再下载模型 |
| Windows | 自动跟随提问语言，或选已安装的系统声音 | 本机合成。区域音色缺少专门例句时，优先找同语种的例句 |
| 本地角色 | 载入角色清单，选音色，核对服务和模型，再单独勾选本次允许 | 仅发往所选回环端口。第三方服务如何处理文本取决于服务本身 |
| 豆包 | 保留原有中文音色和临时授权 | 仍需单独配置，未纳入本次试听计数 |

微软原默认晓晓、晓伊及原有授权逻辑保留。未授权或未安装的引擎在常规朗读前按已有规则选择本地千问或 Windows。合成请求已经发出后，失败不会转交其他在线服务。语音引擎与问答模型分开配置，启用离线语音不会改变问答模型的网络设置。

### 语言与音色

- 微软共 39 个。普通话 6 个，含东北和陕西口音。台湾华语、香港粤语、美式英语各 3 个。英式英语、日语、韩语、法语、德语、西班牙语、意大利语、巴西葡萄牙语、俄语、泰语、越南语、印尼语各 2 个。合计 16 组语言与地区。
- 千问共 9 个。保留苏瑶、薇薇、福叔、迪伦和艾瑞克，增加 Ryan、Aiden、Ono Anna、Sohee。四种语气可单独切换。中文短句语速修正仅用于中文，防止把日语汉字按普通话音节调速。
- 启用播报后，将实际可用音色的语言要求放入本轮模型指令，覆盖普通问答、定时看图、实时解说和主动闲聊。保留控制标记、静默标记和工具字段，不增加翻译请求。关闭播报时沿用原来的问答语言。切换到另一语种会打断旧的实时回复，普通问答保留字幕并跳过过时语言的播报。
- 固定提示、本机 OCR 或本机视觉快速回答、离线知识内容仍可能是中文。非普通话模式下，本机初答只显示，等模型复核后再朗读。未改界面语言、游戏 OCR 和麦克风识别范围。问答语言由模型遵循指令实现，游戏专名、简繁混写和夹杂外语仍需按模型实测。

## 项目和视频给出的依据

[项目页](https://sonyfe25cp.github.io/ai_player/)把语音与视觉关联、打断、回声和降级列入 M2，实机首音时延仍待验证。原 [Edge 实现](https://github.com/sonyfe25cp/ai_player/blob/c9536b9448f4eeb5b2d14e52a5f5aedf0065ee38/src/desktop/edge.rs)只列两个声音，[草稿 PR #2](https://github.com/sonyfe25cp/ai_player/pull/2)提出增加六个中文女声。本分支已覆盖这六个 ID。原千问命令还固定了中文发音，原模型提示也要求中文。单改下拉框无法让正常回答与音色匹配。

[鲸鱼娘视频](https://www.bilibili.com/video/BV1Uh2wzXEVF/)开头约 0:10 介绍 10 秒多句参考音，约 0:31、0:52、1:19、1:32 分别演示调侃、撒娇、开心和带哭腔的中文表达。视频验证的是表现力。语种、说话人和语气应分别维护。作者的 [jingjing-voice](https://github.com/mynya/jingjing-voice) 有多个推理入口，本分支没有附带参考音、角色模型或视频。Breeze 接入前应检查[作者许可说明](https://github.com/mynya/jingjing-voice/blob/main/licenses/Breeze-LICENSE.txt)。[作者客户端](https://github.com/mynya/jingjing-voice/blob/main/breeze.py)传多段表单，[上游服务](https://github.com/breezeblue-ai/breeze-tts/blob/main/breeze_infer/api.py)可能返回原始 PCM。两者与下面的 JSON 和完整 WAV 接口有差异，需要在本机服务端适配。

### 甘雨候选来源

| B 站来源 | 能用于判断什么 |
| --- | --- |
| [谁人不识猫《原神语音收录-甘雨》](https://www.bilibili.com/video/BV1h24y1k7Kz/) | 12 分 48 秒，简介标注中文配音林簌及版权归属，适合对照对白 |
| [角色出场、技能、阵亡中文语音，第 12 P](https://www.bilibili.com/video/BV1jy4y167g4/?p=12) | 约 59 秒，可参考战斗短句的节奏 |

两处公开说明都未确认允许训练、语音合成或随软件分发。没有提取这些视频的音轨。后续依据 [Saya睡大觉中的演示](https://www.bilibili.com/video/BV1UG4y1W7Ji/) 找到 VITS 模型，实际合成使用文末介绍的现成中文模型。

## 扩展本地角色

1. 先在本机准备可信的语音服务。参考 [local-voices.json](../data/examples/local-voices.json)，按服务实际值修改端口、模型和音色。示例为占位配置。
2. 将配置放到 `%LOCALAPPDATA%\Xideng\local-voices.json`。程序启动和点击「重新读取」时会校验整个清单。最多 64 个条目、64 KiB。ID 唯一，只含 ASCII 字母数字及点、下划线、短横线，以字母或数字开头。语言代码须出现在[内置目录](../data/voice-packs.json)中。
3. 在「本地角色」核对服务，勾选本次允许，再试听。换引擎、换角色、重新载入及重启都会撤销该授权。配置不执行脚本，不接受 URL、密钥或自定义提示词。

只向 `http://127.0.0.1:<port>/v1/audio/speech` 发送 POST。关闭代理、重定向及自动重试。请求只包含 `model`、`voice`、`input` 和固定的 `response_format`。例如

```json
{"model":"local-tts","voice":"demo","input":"先看看任务日志。","response_format":"wav"}
```

服务需返回 HTTP 200 和完整的 RIFF/WAVE，单声道 PCM16、8–96 kHz、最多 180 秒或 16 MiB。超时 45 秒。收到完整音频后才播放，可取消。语气可通过服务侧不同 voice 预设映射。模型权重和参考音由服务管理。

## 自验与复测

在 Mac 上使用固定样句实测，未使用用户的游戏截图、会话或云服务密钥。

- 通过项目锁定的 edge-tts 7.4.2 查询目录。39 个 ID 均在目录，首次 35 个成功，其余 4 个连接异常，单独复测后 39 个均获得可解码的非静音 24 kHz 单声道 MP3。在线可用性会变化。
- 从 [v0.1.0 源码](https://github.com/fr4j4/qwen-tts-cpp-server/tree/v0.1.0)编译 Mac CPU CLI，安装脚本锁定的两个 GGUF 文件 SHA-256 均匹配。9 个千问音色均输出 24 kHz 单声道 PCM16。核对引擎记录的语言、方言和说话人 ID。另测连续生成和取消。
- 48 条试听共约 4 分 54 秒。断网 Chrome 逐条验证播放启动，另测暂停、切换、候选星标和移动端宽度。试听页不修改桌面设置。
- Windows 目标通过跨平台类型检查。Mac 隔离测试替换了 Windows 播放和设备依赖，覆盖音色选择、授权、配置兼容和解码。回环测试服务使用 9 份真实 WAV，核对每个请求和返回值。实际角色服务在后续单独验证，见下文。
- 本机 Qwen4 以同一道中文任务进度题验证 16 组回答。测试观察到个别语种夹词，已加强目标语言提示。单个问题不足以评定母语水平或口音准确度。
- Windows 实机安装、设备播放、回声、首音时延、游戏内打断和完整发布验收仍待测试。未运行上游云端 CI 或发布流程。

完成 [README 开发依赖](../README.md) 后可在仓库根目录复测。后两条命令使用本机自备的兼容服务，端口和模型名按实际配置替换。

```sh
cargo test --locked --all-targets -- --test-threads=1
npm --prefix agent test
cargo run --locked --example voice-check -- chat 8000 Qwen4-35B-A3B-oQ4e-mtp
cargo run --locked --example voice-check -- local data/examples/local-voices.json demo-cn
```

Windows 可选设备测试需要已安装组件。最后一条会把每个音色的固定试听句发给微软。两项均不播放扬声器。

```powershell
$env:XIDENG_TEST_VOICE_DIR = Join-Path $env:LOCALAPPDATA 'Xideng'
cargo test --locked --bin companion local_conversation_voices -- --ignored --nocapture
cargo test --locked --bin companion online_samples_decode_without_playback -- --ignored --nocapture
```

## 鲸鱼娘个人试听（macOS / Apple Silicon）

[六个本地音色](../data/examples/jingjing-voices.json) 配合 [Mac 服务](../scripts/jingjing/server.py) 使用。模型、参考音、个人配置均不打入发行包。服务仅监听 127.0.0.1 的 18888 端口。当前配置每次支持 1 到 80 字，最长等待 42 秒，繁忙时返回 429。每个音色对应单独的 ID，模型名为 `jingjing-breeze`。原版 Windows 桌面应用不能通过回环地址跨设备调用这台 Mac。

语音来自 B 站 [@萌音nya](https://space.bilibili.com/548945918) 的 [jingjing-voice](https://github.com/mynya/jingjing-voice/tree/4131495f9d3e47cd252b3da6472f94529703d761)，使用作者的 xie 参考音与原始六种语气。代码使用 [Breeze-TTS-2.cpp v0.1.7](https://github.com/HoppouAI/Breeze-TTS-2.cpp/tree/v0.1.7)，本地补丁含 [Metal 兼容改动](https://github.com/HoppouAI/Breeze-TTS-2.cpp/pull/27) 和通过标准输入传入台词的选项。仅供研究和非商业用途，详见[许可](https://github.com/mynya/jingjing-voice/blob/main/licenses/Breeze-LICENSE.txt)。

已装好的本机服务可从工作区的「溪灯语音包/鲸鱼娘」启动。下列命令从项目根目录执行，测试启动后的服务。渲染参数从标准输入读取台词，输出文件须不存在。

```sh
python3 -B -m unittest discover -s scripts/jingjing
cargo run --locked --example voice-check -- local data/examples/jingjing-voices.json jingjing-tease
printf '%s' '今天也辛苦啦。' | cargo run --locked --example voice-check -- render data/examples/jingjing-voices.json jingjing-happy preview.wav
```

## 甘雨中文试听（macOS / Apple Silicon）

[三个语速](../data/examples/ganyu-voices.json) 由 [ganyu.py](../scripts/jingjing/ganyu.py) 通过 sherpa-onnx 2.0.4 在本机合成，端口 18889，模型名 `ganyu-vits`，复用相同的回环服务与请求校验。支持 80 字以内中文短句。选用 [VITS 模型](https://huggingface.co/spaces/zomehwh/vits-uma-genshin-honkai) 的 [ONNX 版本](https://huggingface.co/csukuangfj/vits-hf-zh-jp-zomehwh/tree/ffea407f2a358bbc86e0b88a077202801d1f99d9)，固定甘雨中文说话人 111，启动时按来源文件的校验值提取中文子词典，避免日语复合词覆盖中文发音。仅作本地非商业研究，未分发模型。

```sh
cargo run --locked --example voice-check -- local data/examples/ganyu-voices.json ganyu-normal
```

工作区中「溪灯语音包/启动双角色试听.command」可以启动两项服务，两个试听页顶部可互相跳转。「溪灯语音包/local-voices.json」合并了两份已验证的清单。退出 macOS 登录后需重新运行启动脚本。
