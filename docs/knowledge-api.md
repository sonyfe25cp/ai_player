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
  -d '{"game":"wow-forever","query":"悬赏黑石氏族","expected_version":"国服 1.60.1.71542","expected_revision":"forever-71542-v3","limit":2}'
```

服务默认仅监听回环地址，不对外网开放。先用 `GET /v1/games` 查看本机当前知识包声明；查询请求中的 `expected_version`、`expected_revision` 可省略，若传则必须精确匹配。`game` 必填且不跨游戏回退；`query` 非空；`limit` 默认 4，范围 1–16。

## 返回协议

`game` 为请求游戏；`expected_version` / `expected_revision` 保存请求约束；`pack` 为检索时实际采用的包元数据（未知游戏时为 null）；`matches` 为包含 id、kind、name、hint、source 的只读资料。

| status | 含义 |
|---|---|
| matched | 命中资料，不等于已验证游戏实时状态 |
| ambiguous | 同名实体/别名存在歧义，请核对 ID 或任务详情 |
| no_match | 当前包没有匹配资料 |
| unknown_game | 无相应游戏包 |
| version_mismatch | 声明版本不同，不返回条目 |
| revision_mismatch | 声明修订不同，不返回条目 |

参数无效返回 HTTP 422；正常查询即使无匹配也返回结构化状态。来源链接来自具体条目，未标明时继承知识包声明来源。引用时应保留版本、修订和条目 ID；不自行编造 URL、数值或任务进度。该端点不发送画面、麦克风、玩家历史或输入控制事件。
