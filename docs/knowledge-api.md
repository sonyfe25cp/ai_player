# 游戏知识查询 API（M3 开发版）

溪灯使用本机、只读、版本化知识包；不抓取在线链接，也不把这些资料当作控制指令。知识包元数据是作者声明，不意味着识别到实际游戏客户端版本或外部链接已核实。每轮问答固定一份不可变知识包，不因目录重载混用版本。

## 本机调试

```sh
cargo run --locked --bin recognition-server
```

保持服务运行，在另一终端请求：

```sh
curl -s http://127.0.0.1:8371/v1/games
curl -s http://127.0.0.1:8371/v1/knowledge/search \
  -H 'Content-Type: application/json' \
  -d '{"game":"wow-forever","query":"悬赏黑石氏族","expected_version":"国服 1.60.1.71542","expected_revision":"forever-71542-v4","limit":2}'
```

服务默认仅监听回环地址，不对外网开放。先用 `GET /v1/games` 查看本机当前知识包声明；查询请求中的 `expected_version`、`expected_revision` 可省略，若传则必须精确匹配。`game` 必填且不跨游戏回退；`query` 非空；`limit` 默认 4，范围 1–16。可选 `allow_spoilers` 严格布尔值，默认为 false。仅本机调用方明确选择 true 时才允许查询标记剧透；模型工具不开放该参数。

## 返回协议

`game` 为请求游戏；`expected_version` / `expected_revision` 保存请求约束；`pack` 为检索时实际采用的包元数据（未知游戏时为 null）；`disclosure` 表示当前检索范围（默认 safe；显式本机选择后为 include_spoilers）；`matches` 为包含 id、kind、name、hint、source 的只读资料。

| status | 含义 |
|---|---|
| matched | 命中资料，不等于已验证游戏实时状态 |
| ambiguous | 同名实体/别名存在歧义，请核对 ID 或任务详情 |
| no_match | 当前包没有匹配资料 |
| unknown_game | 无相应游戏包 |
| version_mismatch | 声明版本不同，不返回条目 |
| revision_mismatch | 声明修订不同，不返回条目 |

参数无效返回 HTTP 422；正常查询即使无匹配也返回结构化状态。来源链接来自具体条目，未标明时继承知识包声明来源。引用时应保留版本、修订和条目 ID；不自行编造 URL、数值或任务进度。该端点不发送画面、麦克风、玩家历史或输入控制事件。

## 剧透查询（M3 第二批工程回归通过）

包作者可为独立 `kind: "topic"` 条目设 `"spoiler": true`。默认检索、直接 ID 读取、OCR 与记忆提及不会返回该条目。不要将剧情结局写入未标记的普通 hint/fact 或标题。示例见 `data/examples/cloud-harbor.json`；内置 WoW Forever v4 将两条既有历史背景拆分为本机可选查看的剧透主题。

桌面端默认关闭“本次会话允许查看剧透（仅本机）”。打开后，在知识面板搜索或直接输入/语音说“剧透：名称”，只在本机面板显示标记资料，不送模型、不播报、不写入聊天记忆。关闭、重载或换捕捉会话清除已显示的结果。此机制隔离已标记条目，并不保证未标记资料、当前游戏画面或模型自己生成的文字绝无剧透。

## 问答资料卡（M3 工程基线通过）

对明确的玩家问句，Rust 记录 Pi 实际检索的最多四个不同条目；成功交付后显示单独资料卡，保留游戏标识、版本、修订、条目 ID 和来源。普通、定时和实时问答采用同一规则。资料卡不进入 TTS 或后续聊天记忆，也不是模型引用的真实性证明；模型自行生成的链接不会作为资料卡来源。
