# Mac 本机问答入口

在 Rust 项目根目录编译，使用现有 Apple Silicon 机器上的模型、识别工具及相邻的「溪灯语音包」文件夹。构建脚本会在该文件夹内更新应用并作本地签名，重新签名后系统可能需要再次确认麦克风权限。先退出旧版本，保留并行运行的语音服务。

```sh
cargo test --locked --example xideng
cargo build --locked --example xideng
scripts/mac-chat/build.sh "$PWD/target/debug/examples/xideng"
```

SwiftUI 负责快捷键、麦克风、菜单与播放。Rust 例程 `examples/xideng.rs` 使用 `knowledge::scope` 查询安全资料，通过 `assistant::ask` 调用 127.0.0.1:8017/v1 的 qwen4-splash。问答命令的标准输入只包含 question、history 与 topic，返回 answer、topic 和 source。语音播报命令另选音色，不参与检索和历史。游戏运行时不会读取窗口或发送输入。此个人版依赖本机的语音包环境，不包含可分发的模型或运行时。
