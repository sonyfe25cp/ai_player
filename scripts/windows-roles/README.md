# Windows 本地角色语音

适用于 x64 Windows 10 / 11。整包解压后保留原目录结构。无需预装 Python 或使用管理员权限。

使用 Windows 交叉编译实验包时，双击包内的 **角色语音.cmd** 即可进入同一菜单。脚本目录为 `pi-0.19-voice-exp\scripts\windows-roles`。

1. 双击 `scripts\windows-roles\roles.cmd`。首次可选 **1 甘雨**，下载较小、只用 CPU。要两种角色可选 **3 双角色 Q4**，或在显存充足时选 **4 双角色 Q8**。只要鲸鱼娘选 **2**。
2. 等待本机合成自检通过。安装成功的角色已在后台运行，可关闭命令窗口。以后重新登录时选 **5 启动**，需要检查全部音色时选 **7 合成自检**，不用时选 **6 停止**。启动、停止和自检不联网。
3. 打开溪灯，在语音播报设置中启用播报，选择「本地角色」，点击「重新读取 local-voices.json」。选定角色、核对模型和端口、勾选本次允许，再点试听。更换角色或重启后按界面提示重新授权。
4. 提问使用溪灯原有的问答和麦克风设置。这个工具只负责朗读回答，不访问麦克风、游戏进程或游戏文件，不修改问答模型与联网设置。

| 角色 | 本机端口 | 音色 | 模型与硬件 |
| --- | --- | --- | --- |
| 甘雨 | 18889 | 自然、舒缓、轻快 | VITS 说话人 111，CPU，首次约 175 MB |
| 鲸鱼娘 | 18888 | 自然、调侃、开心、害羞、撒娇、委屈 | Breeze 2，AVX2，Q4 约 2.7 GB，Q8 约 3.7 GB。建议 Q8 预留至少 8 GB 显存 |

鲸鱼娘使用上游 Windows Vulkan 版，支持 NVIDIA、AMD 和 Intel。请更新显卡驱动以提供 Vulkan 运行库。显存紧张时可选择 Q4 或让 CPU 处理文本编码。纯 CPU 模式也使用同一个 Windows 发布包，速度较慢。每条请求最多 80 字，鲸鱼娘单句合成限时 42 秒，建议提问时要求简短回答。甘雨优先朗读中文和数字，常见游戏缩写会换成中文，其他英文会尝试逐字母读，忽略表情，展开后最长读 80 字。屏幕上的回答不变。

## 命令行

在解压目录的 `scripts\windows-roles` 中任选需要的命令。安装会启动并使用固定短句自检。只有 `install` 会下载缺少的资源。多角色分别安装，某个角色失败时会保留另一个已安装的角色。

```powershell
.\roles.cmd install ganyu
.\roles.cmd install jingjing --variant q4 --te-cpu
.\roles.cmd install jingjing --variant q4 --cpu
.\roles.cmd install both --variant q8
.\roles.cmd start
.\roles.cmd test
.\roles.cmd stop
```

`start`、`test` 和 `stop` 默认操作已安装角色，命令后可以指定 `ganyu`、`jingjing` 或 `both`。自检检查模型、音色、非静音 PCM16 单声道 WAV 和采样率，不播放扬声器。启动后不自动开机运行。

## 配置、隐私与故障处理

- 安装目录为 `%LOCALAPPDATA%\Xideng\roles-v1`。独立的 CPython 3.14.11 和 venv 不改系统 PATH。安装包、模型、参考音和 Windows 程序均校验固定 SHA-256，下载中断可重新运行。只读取作者语气文件中的字面量，不运行下载的 Python 脚本。两种 GGUF 按所选档位单独下载，切换时保留已有文件。
- 清单保存在 `%LOCALAPPDATA%\Xideng\local-voices.json`。安装只补充缺少的音色，保留自定义名称和其他条目。变更前会在同目录保存 `local-voices.<随机编号>.bak`。冲突、格式错误或超出 64 项、64 KiB 时保留原件，请核对提示后再安装。
- 两项服务只监听 `127.0.0.1`。没有云端密钥，不上传录音、台词或合成结果。**鲸鱼娘使用上游 CLI 的 --text 参数**，合成期间本机有权限的进程和系统审计工具可能看到台词。WAV 临时文件在该次合成结束后清理。只在可信设备使用，避免输入敏感内容。
- 如果端口冲突，工具不会停止占用端口的其他程序。先关闭冲突服务再启动。若提示 504，缩短回答并检查显卡驱动或改用甘雨。若启动失败，检查模型和 [Microsoft Visual C++ x64 运行库](https://learn.microsoft.com/zh-cn/cpp/windows/latest-supported-vc-redist)。重装会重新校验原模型。
- 若 Python 或依赖损坏，先停止服务，无法停止时先注销再登录。将 `roles-v1` 下的 `venv` 和 `python-3.14.11` 改名留存，再重新安装。若是模型校验失败，先移走报错的文件。卸载时先停止服务，移走 `roles-v1`，从清单中仅删除以 `ganyu-`、`jingjing-` 开头的对应条目，保留其他个人配置。
- 若有已下载的相同版本模型，可将甘雨模型的 5 个文件放入 `roles-v1\ganyu\models`，把所选 GGUF 放入 `roles-v1\jingjing`。文件名、版本及校验值见 [assets.py](assets.py)。运行对应的安装命令，会复用通过校验的文件。

## 来源与复测

仅供有使用权限的个人进行本机非商业研究。安装前请阅读各来源与许可。此目录不含音频、模型权重、解释器或第三方可执行文件。

- 鲸鱼娘采用 [萌音nya 的音色与六种预设](https://github.com/mynya/jingjing-voice/tree/4131495f9d3e47cd252b3da6472f94529703d761)、[Breeze-TTS-2.cpp v0.1.7](https://github.com/HoppouAI/Breeze-TTS-2.cpp/releases/tag/v0.1.7) 和 [GGUF](https://huggingface.co/HoppouAI/Breeze-TTS-2.cpp/tree/e4fae6493ffb8bbeacc402d1b36f18dfa18fc8d5)。使用前请阅读 [Breeze 研究与非商业许可](https://github.com/mynya/jingjing-voice/blob/4131495f9d3e47cd252b3da6472f94529703d761/licenses/Breeze-LICENSE.txt)。
- 甘雨使用 [zomehwh 的 VITS 模型](https://huggingface.co/spaces/zomehwh/vits-uma-genshin-honkai)、[ONNX 导出](https://huggingface.co/csukuangfj/vits-hf-zh-jp-zomehwh/tree/ffea407f2a358bbc86e0b88a077202801d1f99d9) 和 [sherpa-onnx 2.0.4](https://pypi.org/project/sherpa-onnx/2.0.4/)。
- Python 来自 [NuGet 官方 Python 包](https://www.nuget.org/packages/python/3.14.11)。三个 Windows wheel 的链接和哈希见 [requirements.txt](requirements.txt)。

源码包在仓库根目录可用下列命令离线复测，不要求模型和播放设备。实际语音、驱动、麦克风与游戏场景另需 Windows 实机验证。

```sh
python -B -m unittest discover -s scripts/windows-roles
python -B -m unittest discover -s scripts/jingjing
```
