# API 参考：客户端怎么跟内核说话

## 怎么连、说什么话

**传输层是 WebSocket**，端点是 `ws://127.0.0.1:<port>/ws`；另外有一个 `GET /api/v1/health` 用来探活。两边说的话按 JSON-RPC 2.0 编解码。

daemon 只监听**回环地址**，握手时再校验 `Origin`：没有 `Origin` 的本机 Node 客户端（TUI、VSCode 扩展宿主等）放行；带 `Origin` 的只允许结构化为本机回环 host 的 `http(s)`；`file://`、`null`、`vscode-webview://` 和其他来源一律拒绝。这道校验防的是「随便一个网页在后台偷偷连上你本地内核」——服务跑在本机，不等于谁都能连。

Electron 生产窗口虽然用 `loadFile` 打开，主进程会只对固定 daemon `/ws` 的 WebSocket 握手把 `Origin` 规范为 `http://127.0.0.1:6809`，同时禁止生产页跳转和新建外部窗口；daemon 仍只执行同一条回环 `http(s)` 规则，不为 `file://` 或 `null` 开口子。VSCode webview 不直连 daemon，它通过 `postMessage` 交给扩展宿主，后者用无 `Origin` 的本机 WebSocket 连接。

### 发来发去的消息只有三种形状

一帧消息必定是下面三种之一。

**请求**，客户端发给 daemon 的。它带一个 `id`（自增整数就行），daemon 回话的时候用同一个 `id` 对上号：

```json
{ "jsonrpc": "2.0", "id": 7, "method": "session.send", "params": { … } }
```

**应答**，daemon 回给请求方的。`result` 和 `error` 只会出现其中一个：

```json
{ "jsonrpc": "2.0", "id": 7, "result": { … } }
{ "jsonrpc": "2.0", "id": 7, "error": { "code": -32602, "message": "参数错误: …" } }
```

**通知**，daemon 主动推的。它**没有 `id`**，不需要应答，单向：

```json
{ "jsonrpc": "2.0", "method": "agent.event", "params": { … } }
```

后面讲每个方法时，只讲它的 `params`（请求参数）和 `result`（返回体）——信封的形状是固定的，不再重复。下面示例的 JSON 里出现的 `//` 是**给读者看的注释**（说明类型、是否必填、什么意思），它不是协议的一部分。

### 消息体里的 `Message` 长什么样

会话里存的一条消息（`Message`）= 角色 + 一组内容块。角色三种：`system`、`user`、`assistant`。内容块有五种：

| 块              | 字段                           | 装什么                                                                                                                        |
| --------------- | ------------------------------ | ----------------------------------------------------------------------------------------------------------------------------- |
| `text`        | text                           | 正文文字                                                                                                                      |
| `thinking`    | text                           | 思考过程，只出现在 assistant 消息里                                                                                           |
| `tool_use`    | id、name、input                | 模型想调的一个工具；`id` 是这次调用的编号                                                                                   |
| `tool_result` | tool_use_id、content、is_error | 一次调用的结果，挂在 user 消息里；`tool_use_id` 指回发起它的那次 `tool_use`，`content` 是块数组（只能装 text 和 image） |
| `image`       | path                           | 一张图，只存文件路径                                                                                                          |

工具调用的结果挂在**一条 user 消息**上（Anthropic Messages 接口的规矩：工具结果以「用户」身份喂回模型）。序列化用标签式（`{"type": "text", "text": "…"}`），与原接口的内容块格式一致。

### 出错时返回的错误码

`error.code` 取下面几个值之一，`error.message` 是一句人话描述：

| 码         | 什么时候出现                                   |
| ---------- | ---------------------------------------------- |
| `-32700` | 发过来的不是合法 JSON                          |
| `-32602` | 参数错——字段缺失、类型不对、取值非法         |
| `-32603` | 服务端内部错误                                 |
| `-32001` | 引用的东西不存在（会话 id、文档 id、块 id 等） |
| `-32002` | 版本冲突                                       |
| `-32003` | 知识库里的块互相引用成了环                                 |

### 两条容易搞错的规矩

**一、实时数据必须显式订阅。** 客户端先订阅 Session 元数据，再分别订阅需要的 Agent 流；daemon 不会把其他会话或其他 Agent 的事件广播给这条连接。请求应答以及 `document.*` / `block.*` 广播仍按各自通道送达。

**二、发出消息不等于拿到结果。** 见下面的 `session.send`——它只回一句「收到了」，真正的回复内容是通过 `agent.event` 通知一路推回来的。这是异步的：一次回复可能持续几秒到几分钟，中间会夹杂工具调用、审批请求等等。

### 连上之后通常先做什么

连上之后一般会先调一次 `server.info`，它给回两个版本号：`version` 是构建标识（内核改了代码不重启，靠它发现连着的还是旧的），`protocol_version` 用来判断两端还能不能对话。

---

## 会话生命周期 — `sessions.*`

这一组方法管的是**会话本身**：建立、列举、读取、销毁，以及运行中切模型。会话（session）就是「一次对话」，你先在这里把会话开出来，才谈得上往里发消息。

### `sessions.create` — 新建一个会话

建一个新会话并返回它的 id。客户端首次进入、或用户点了「新建」的时候调它。请求里那些可选字段是用来覆盖服务端默认配置的（比如这次要用哪个模型）。

**请求参数**

```json
{
  "model": "deepseek-chat",         // string，可选：这次会话用哪个模型
  "temperature": 0.7,               // number，可选：采样温度
  "system_prompt": "你是…",          // string，可选：自定义系统提示
  "working_dir": "L:/proj",         // string，可选：工作目录（agent 读写文件的根）
  "allowed_tools": ["file_read"],   // string[]，可选：限定可用工具
  "enabled_apps": ["builtin:web"], // string[]，可选：创建时启用的可选 App
  "global": false,                  // bool，可选：true = 全局助手会话（不属于任何项目）
  "thinking": "high"                // string，可选：思考档位 off/low/medium/high
}
```

**返回体**

```json
{ "session_id": "s1" }
```

拿着这个 id，才能去调后面所有 `session.*` 方法。

### `sessions.list` — 列举会话

列出会话摘要，给「恢复会话」面板用。可以按项目目录过滤。

**请求参数**

```json
{ "workspace": "L:/proj" }          // string，可选：只看这个项目下的会话；不传 = 看全部
```

**返回体**

```json
{ "sessions": [
  { "id": "s1", "title": "修一下测试", "updated_at": "1727…", "message_count": 12, "workspace": "L:/proj" }
] }
```

每条都是一个摘要：id、标题、最后更新时间、消息条数、所属项目。`workspace` 有可能不出现，那表示这是一个全局会话。

### `session.subscribe` — 打开会话并建立元数据订阅

原子返回会话元数据、roster、排队输入和主 Agent 的 `AgentSnapshot`。调用方拿到快照中的游标后再接收后续事件；不存在的会话返回 `-32001`。

**请求参数**

```json
{ "session_id": "s1" }
```

**返回体**

```json
{
  "session_id": "s1",
  "workspace": "L:/proj",
  "config": { "model": "deepseek-chat" },
  "roster": { "main_agent": {}, "sub_agents": [], "tasks": [] },
  "queued_inputs": [],
  "apps_generation": 3,
  "main_agent": {
    "agent_id": "main",
    "history": { "entries": [], "next_cursor": null },
    "stream_epoch": "…",
    "last_seq": 42
  }
}
```

历史来自 `AgentMessageLog` 的原始记录；模型上下文不会通过这个响应泄露。

### `sessions.unload` — 冷却一个会话

把没有活跃 Run、没有排队输入、没有等待确认的会话从内存里卸载，保留事件流、成员登记和任务登记。返回 `{ "ok": true }` 表示已卸载；返回 `false` 表示会话还有活跃工作或不存在。

### `sessions.destroy` — 销毁会话

把会话从内存里卸载、从数据库里删掉，连同它名下所有子 agent 的执行记录一起。用户点「删除会话」的时候调用。

**请求参数**

```json
{ "session_id": "s1" }
```

**返回体**

```json
{ "ok": true }     // true = 确实销毁了一个会话；false = 本来就没有（幂等，不算错）
```

### `sessions.set_model` — 切换模型 / 思考档位

运行中换模型，或者调思考档位。两个字段可以只给其中一个。

**请求参数**

```json
{
  "session_id": "s1",
  "model": "deepseek-chat",   // string，可选：新模型名
  "thinking": "high"          // string 或 null，可选：思考档位
                              //   "off"/"low"/"medium"/"high" = 设成这个档
                              //   显式 null = 恢复成端点默认（不思考）
}
```

**返回体**

```json
{ "ok": true }
```

**错误**：`-32602`——两个字段都没给，或者 `thinking` 给了非法值。

---

## 实时订阅 — `session.subscribe` / `agent.subscribe`

每条 WebSocket 连接可以同时持有多个订阅。Session 订阅推送 roster、队列和 App generation；Agent 订阅推送单个 Agent 的有序事件流。两者都不持久化，断线重连后由客户端重新建立。

### `session.subscribe`

请求：`{ "session_id": "s1" }`<br>
返回：`SessionSnapshot`，同时开始推送 `session.metadata`。

### `session.unsubscribe`

请求：`{ "session_id": "s1" }`<br>
返回：`{ "ok": true, "cancelled": true|false }`。

### `agent.subscribe`

请求：

```json
{
  "session_id": "s1",
  "agent_id": "main",
  "cursor": null,
  "limit": 100
}
```

`cursor` 用于加载更早历史；首拉省略。返回 `AgentSnapshot`，其中包含当前运行状态、完整审批/提问载荷、历史尾部、`stream_epoch` 和 `last_seq`。

后续通知是 `agent.event`：

```json
{
  "session_id": "s1",
  "agent_id": "main",
  "epoch": "…",
  "seq": 43,
  "event": { "type": "text_delta", "text": "好" }
}
```

`seq` 只在同一 `epoch` 内单调。客户端断线或发现游标不连续时重新订阅并替换快照；实时 token 事件不做补发。

### `agent.unsubscribe`

请求：`{ "session_id": "s1", "agent_id": "main" }`<br>
返回：`{ "ok": true, "cancelled": true|false }`。

### `agent.history`

请求带 `session_id`、`agent_id`、可选 `cursor` 和 `limit`，返回 `AgentHistoryPage`。历史展示保留原始消息与压缩、清空、回退、`run_ended` 边界。

### `agent.context`

请求带 `session_id` 和 `agent_id`，返回该 Agent 下一次 Step 的 `ContextSnapshot`。这个预览使用当前 MessageView、最新 System、当前工具声明和环境状态完成只读组装；不执行压缩，不提交环境基线、项目说明缓存、用量或压缩状态，也不调用模型。

```json
{
  "session_id": "s1",
  "agent_id": "main",
  "model": "deepseek-chat",
  "entries": [
    { "type": "system", "payload": "You are Wem..." },
    {
      "type": "tool_set",
      "payload": {
        "generation": 7,
        "tools": []
      }
    },
    {
      "type": "runtime",
      "payload": {
        "initial": true,
        "content": "workspace: L:\\project"
      }
    },
    { "type": "message", "payload": { "sender": "user", "kind": "user", "content": [], "created_at_ms": 0 } }
  ],
  "stats": {
    "environment_count": 3,
    "message_count": 1,
    "message_by_kind": [["user", 1]],
    "message_by_sender": [["user", 1]]
  },
  "tokens": {
    "system": 1200,
    "tools": 8400,
    "runtime": 300,
    "hooks": 0,
    "messages": 32000,
    "total": 41900,
    "budget": 200000
  },
  "compact": "idle"
}
```

`entries` 是按实际装配顺序排列的完整输入。顶层只有 `environment` 和 `message` 两类：System、ToolSet、Runtime、Hook 属于环境；用户、助手和工具结果属于消息。System 和 ToolSet 是固定前缀，运行期变化只能追加为 Runtime 或 Hook。`stats` 只统计环境项和消息，`tokens` 按全部输入分项计量。休眠中的子 Agent 没有运行时，因此无法生成下一次 Step 的上下文预览。

---

## 会话内操作 — `session.*`

这一组方法都是在某个会话里干活时用的：发消息、中止、回答审批（模型想动某些东西时先问你的那次询问）、回退快照（改动前的存档）、检索历史、管后台任务等等。它们都作用在某个会话上，所以**每个都要带 `session_id`**（下文的参数示例里不再重复解释）。

### `session.send` — 发消息、起一轮

你打字回车，客户端就调它。**它只把消息交出去，回复内容不从这里返回**——真实回复通过 `agent.event` 通知一路推回来（见文末「通知」一节）。

**请求参数**

```json
{
  "session_id": "s1",
  "message": "修一下测试",         // string，必填：用户输入
  "request_id": "req-1",          // string，可选：幂等键。同一个 id 重复发不会起两轮（网络重试安全）
  "delivery": "follow_up",        // string，可选，缺省 follow_up：忙的时候怎么投递
                                  //   steer     = 模型下一个 step 就能看到（适合中途纠正）
                                  //   follow_up = 当前循环收尾后再处理（适合「顺带再做一件事」）
  "attachments": ["shot.png"]     // string[]，可选：图片文件路径（多模态输入）
}
```

**返回体**

```json
{ "ok": true }     // 只是「已受理」，不代表回答完成
```

### `session.send_to_sub_agent` — 给子 agent 发消息

当你在界面里「观察」某个子 agent、并给它发话的时候用它——话直接送到那个子 agent 手上；给主 agent 说话走 `session.send`。

**请求参数**

```json
{
  "session_id": "s1",
  "agent_id": "helper",     // string，必填：子 agent 的 id 或名字
  "message": "换个思路"      // string，必填
}
```

**返回体**：`{ "ok": true }`

### `session.abort` — 中止当前这轮

用户按 Ctrl+C 的时候调它。中止是幂等的：即使当前没在跑，也返回成功。

**请求参数**：`{ "session_id": "s1" }` · **返回体**：`{ "ok": true }`

### `session.clear` — 清空对话上下文

把历史清掉、开一段新对话，但**保留这个会话本身**（id 不变、设置不变）。它和 `sessions.destroy` 的区别：destroy 把整个会话删掉；clear 保留会话本身，只清空里面的历史。

**请求参数**：`{ "session_id": "s1" }` · **返回体**：`{ "ok": true }`
**错误**：`-32602` 会话不存在。

### `session.compact` — 手动压缩上下文（把长历史折成一段摘要）

把长历史压成一段摘要，腾出上下文预算。它和自动压缩走的是同一条管线，只是这里是手动触发（用户敲 `/compact`）。

**请求参数**：`{ "session_id": "s1" }` · **返回体**：`{ "ok": true }`

### `session.dequeue` — 撤回排队中的输入

忙的时候，用户发的消息会排队等这轮结束。这个方法把某条排队的消息**撤回**、拿回它的原文，好让用户改一改再重发（对应界面上的 Alt+↑）。

**请求参数**

```json
{ "session_id": "s1", "id": "q1" }     // id = 那条排队消息的 id（来自 InputQueued 事件，见「通知」）
```

**返回体**

```json
{ "text": "被撤回的原文" }
```

### `session.permissions` — 看当前权限规则

列出这个会话里生效的权限规则（哪些工具允许、哪些拒绝），deny 那一组排在前面。给「权限」面板用。

**请求参数**：`{ "session_id": "s1" }` · **返回体**：`{ "rules": [ /* PermissionRule[] */ ] }`

### `session.resolve_permission` — 回答权限审批

agent 要执行敏感操作（跑命令、写文件）的时候会停下来等你批。每次等待都会在
`agent.event` 里发一条 `permission_required`，其中的 `approval_id` 全局唯一。
这个方法把用户的选择发回去，agent 才继续；`approval_id` 必须原样回传，daemon
据此精确找到主 agent 或对应子 agent 的挂起槽，不会按“第一个待审批”猜测。
决策有四种：

**请求参数**

```json
{
  "session_id": "s1",
  "approval_id": "6e4a2f9c8b7d4e10a3f15c2d9e8b7a61",
  "decision": { "action": "allow_once" }
  // decision 是下面四种之一：
  //   { "action": "allow_once" }                        这次允许
  //   { "action": "allow_always", "rule": { … } }       允许并记住这条规则
  //   { "action": "deny" }                              这次拒绝
  //   { "action": "deny_always", "rule": { … } }        拒绝并记住这条规则
}
```

**返回体**：`{ "ok": true }`

**错误**：`-32602`——缺少 `approval_id`，或该 id 不存在、已处理、不属于此会话。

### `session.resolve_question` — 回答提问

agent 用 ask_user 工具向你提问的时候（比如让你从几个选项里选一个），界面会弹出面板，用户答完就调它。

**请求参数**

```json
{
  "session_id": "s1",
  "answers": [
    { "id": "scope", "selected": [0], "custom": null }
    // 每道题一项：id 是问题 id（不是题号，跳题也不会错位）
    // selected = 选中的选项下标；custom = 「其它」自由文本（没用就 null）
  ]
  // answers 整个省略、或传 null = 用户放弃回答（按「未回答」处理）
}
```

**返回体**：`{ "ok": true }`

### `session.rewind_points` — 列出可用的对话回退点

返回当前有效历史里用户可选的回退边界。每个点带 opaque `id`、类型、时间、标题；如果这个边界绑定了该轮编辑快照，还会带 `snapshot_point` 和涉及的文件列表。

**请求参数**：`{ "session_id": "s1" }`

**返回体**

```json
{
  "points": [
    {
      "id": "seq-12",
      "kind": "user_message",
      "created_at": "2026-10-30T10:30:00Z",
      "label": "用户：帮我修失败的主干测试",
      "snapshot_point": "176...-a1",
      "files": ["src/main.rs"]
    }
  ]
}
```

`kind` 是 `user_message` 或 `assistant_message`。客户端不解析 `id` 的编码，只把它原样传给执行接口。

### `session.rewind_conversation` — 回退当前对话

把当前有效历史折回 `session.rewind_points` 返回的某个边界。若该边界绑定编辑快照，daemon 会先保存当前文件状态，再恢复对应快照，并追加系统消息告知模型。

**请求参数**

```json
{
  "session_id": "s1",
  "point_id": "seq-12",
  "reason": "tui rewind"
}
```

**返回体**：`{ "ok": true }`

**错误**：会话不存在、回退点已失效、会话仍在运行、还有排队输入 / 待审批 / 待提问 / Running 后台任务 / 未释放子 agent 时返回错误。

### `session.rewind` — 只恢复某个编辑快照

agent 改过的东西可以退回去——先用 `session.snapshots` 拿到快照点，再调它退回去。

这是文件快照的底层入口，不截断对话投影；日常客户端使用 `session.rewind_points` 加 `session.rewind_conversation`。

**请求参数**

```json
{ "session_id": "s1", "point": "snap-1" }     // point = 快照点 id
```

**返回体**：`{ "restored": true }`

### `session.snapshots` — 列出快照点

给出可以回退的时间点（按时间倒序），每个点记录了当时涉及哪些文件。

**请求参数**：`{ "session_id": "s1" }`

**返回体**

```json
{ "snapshots": [
  { "id": "snap-1", "created_at": "1727…", "files": [ { "path": "src/a.rs", "size": 123 } ] }
] }
```

### `session.roster` — 看会话里的执行单元

一个会话里可能同时有：主 agent、若干子 agent、后台在跑的命令。这个方法把它们全都列出来（它是「/agents」面板的数据源）。每一项有 `id`、`name`（用户可见的名字，可能为空）、`summary`（一句话描述）、`status`（状态字串）。

**请求参数**：`{ "session_id": "s1" }`

**返回体**

```json
{ "roster": {
  "main_agent": { "id": "…", "agent_id": "main", "name": "",       "summary": "思考中",   "status": "running" },
  "sub_agents": [ { "id": "…", "agent_id": "sub-…", "name": "helper", "summary": "改测试",  "status": "…" } ],
  "tasks":      [ { "id": "…", "agent_id": "main", "name": "",       "summary": "cargo test", "status": "…" } ]
} }
```

**错误**：`-32001` 会话不存在。

### `session.view` — 读取会话读模型

返回消息、配置、成员、排队输入和等待用户处理的交互。客户端初次连接用它建立完整视图，之后用事件增量更新。

**请求参数**：`{ "session_id": "s1" }`

**返回体**

```json
{
  "session_id": "s1",
  "content": { "messages": [], "config": {} },
  "roster": { "main_agent": {}, "sub_agents": [], "tasks": [] },
  "queued_inputs": [],
  "pending_approval": false,
  "pending_question": false
}
```

### `session.search` — 在会话历史里检索

按关键词搜这个会话的历史消息（`/search`）。

**请求参数**

```json
{ "session_id": "s1", "query": "关键词", "limit": 30 }     // limit 可选，缺省 30
```

**返回体**：`{ "hits": [ … ] }`

### `session.task_output` — 读长任务的输出

后台命令（长任务）的输出是流式的，这个方法支持**从某个位置接着读**——`offset` 是字符起点，第一次不传（从头读），之后传上一次已经读到的位置。

**请求参数**

```json
{ "session_id": "s1", "task_id": "t1", "offset": 0 }     // offset 可选，省略 = 从头
```

**返回体**：`{ "output": "…" }`

### `session.task_terminate` — 终止长任务

**请求参数**：`{ "session_id": "s1", "task_id": "t1" }` · **返回体**：`{ "stopped": true }`

### `session.update_context` — 更新会话的上下文

把「用户当前在 IDE 里打开的文件、选中的代码」这类信息告诉内核，agent 下一轮就能把它算进去。

**请求参数**：`{ "session_id": "s1", "context": { /* UserContext */ } }` · **返回体**：`{ "ok": true }`

### `session.commands` — 内置命令表

返回内核知道的所有斜杠命令（名字 + 说明），给补全和帮助面板用。桌面端 / VSCode 拉它做补全。

**请求参数**：`{}` · **返回体**：`{ "commands": [ { "name": "/model", "desc": "Switch model; /model default = global" } ] }`

### `session.list_files` — 列工作目录

列出工作目录里的文件（`@` 触发文件补全的时候用）。

**请求参数**

```json
{ "session_id": "s1", "dir": "src" }     // dir 可选：子目录；省略 = 工作目录一层
```

**返回体**：`{ "entries": [ … ] }`

---

## Agent 级 — `agent.*`

上面两组都作用在某个具体会话上；这一组管的是整个进程层面的东西——模型列表、运行统计、全局配置、子 agent 的存档。

### `agent.model.list` — 可用模型列表

**请求参数**：`{}` · **返回体**：`{ "models": [ /* ModelInfo[] */ ], "default_model": "..." }`

### `agent.stats` — 统计快照

运行统计（调用次数、token 用量等），给统计面板用。

**请求参数**：`{}` · **返回体**：`{ "stats": { /* StatsSnapshot */ } }`

### `agent.config.read` — 读模型配置

读全局的模型配置，给「配置」界面用。**API key 已经打码**（形如 `***abcd`，只留尾四位），明文永远不会离开内核。

**请求参数**：`{}` · **返回体**：`{ "agent": { /* providers / default_model / max_tokens 等 */ } }`

### `agent.config.write` — 写模型配置

写全局的模型配置。它是**合并式**的：只覆盖 `providers`、`default_model`、`max_tokens` 三个字段，配置文件里其它内容（用户手写的 hooks、mcp_servers 等）原样保留；写盘是原子的（先写临时文件再改名），不会出现半个文件。

API key 按三种值区分：传回**打码值**（`***` 开头）= 没改，内核按 provider 的 id 找回旧的真 key；传**空串** = 清掉明文，改用 `env_key`；传**其它值** = 当作新 key。判断「是不是打码值」只有 `wem-protocol/src/config.rs` 的 `is_masked_key` 一处实现，前缀格式改了只动一个地方。

**请求参数**

```json
{ "agent": { "providers": [ … ], "default_model": "deepseek-chat", "max_tokens": 8000 } }
```

**返回体**：`{ "ok": true, "default_model": "deepseek-chat", "provider_count": 2 }`

### `agent.provider.models` — 从模型服务商（如 DeepSeek、Anthropic）拉模型列表

对应配置界面上的「拉取」按钮。用它当前的地址和 key 去问服务商有哪些模型——顺便这也当了一次连接测试：**拉成功就说明地址和 key 都配对了**。

**请求参数**

```json
{ "provider": { "id": "deepseek", "wire": "chat", "base_url": "https://…", "api_key": "…" } }
// wire ∈ "chat" | "responses" | "anthropic"；api_key 可传打码值
```

**返回体**：`{ "models": [ … ] }`

### `agent.cancel` — 取消子 agent

停掉一个还在跑的子 agent。

**请求参数**：`{ "session_id": "s1", "agent_id": "helper" }` · **返回体**：`{ "ok": true }`

### `agent.log` — 读子 agent 的存档消息

子 agent 干完活之后，它的完整历史消息流还留在库里。这个方法把它取出来看（二级视图）。

**请求参数**：`{ "agent_id": "helper", "limit": 200 }`（limit 可选，缺省 200）
**返回体**：`{ "messages": [ /* Message[] */ ] }`

---

## 知识库 — `documents.*` / `blocks.*`

这一组管知识库的内容。知识库是「文档 → 块」两层：文档是容器，块是它里面的段落 / 标题 / 代码块等等。文档的编辑、以及 `blocks.search`，都在这里。

### `documents.list` — 列全部文档

**请求参数**：`{}` · **返回体**：`{ "documents": [ /* Document[] */ ] }`

### `documents.get` — 读一个文档

**请求参数**：`{ "id": "doc-1" }` · **返回体**：`{ "document": { /* Document */ } }`（不存在返回 `null`）

### `documents.create` — 新建文档

**请求参数**

```json
{ "doc_id": "doc-1", "title": "标题", "parent": null, "icon": "📄" }
// doc_id 由前端生成稳定 uuid；parent（父文档 id）和 icon 可选
```

**返回体**：新建的 `Document` 实体。

### `documents.rename` — 重命名

**请求参数**：`{ "id": "doc-1", "title": "新标题" }` · **返回体**：`{ "ok": true }`

### `documents.move` — 移动（改父文档）

**请求参数**：`{ "id": "doc-1", "parent": "doc-root" }`（parent 可选，null = 移到顶层） · **返回体**：`{ "ok": true }`

### `documents.delete` — 删除文档

**请求参数**：`{ "id": "doc-1" }` · **返回体**：`{ "ok": true }`

### `blocks.list` — 列某文档的全部块

**请求参数**：`{ "doc_id": "doc-1" }` · **返回体**：`{ "blocks": [ /* Block[] */ ] }`

### `blocks.get` — 读一个块

**请求参数**：`{ "doc_id": "doc-1", "block_id": "b1" }` · **返回体**：`{ "block": { /* Block */ } }`（不存在返回 `null`）

### `blocks.create` — 新建块

**请求参数**

```json
{
  "doc_id": "doc-1",
  "block_id": "b1",              // 必填：块 id（前端生成）
  "block_type": "paragraph",     // string，可选，缺省 paragraph
  "content": "正文",              // string，可选
  "properties": {},              // 类型相关属性（标题层级 heading.level、代码语言 code_block.language…），可选
  "indent": 0,                   // u32，可选：列表缩进级别
  "after": "b0",                 // string，可选：插到这个兄弟块之后（优先于 before）
  "before": null                 // string，可选：插到这个兄弟块之前
}
// after / before 都不传 = 追加到文档末尾
```

**返回体**：新建的 `Block` 实体。
**错误**：`-32602` 未知的 `block_type`。

### `blocks.update` — 组合更新块

一次原子提交，可以同时改类型、正文、属性（做类型转换时用）。

**请求参数**

```json
{
  "doc_id": "doc-1", "block_id": "b1",
  "block_type": "heading",          // 三者都可选，按「给了就改」应用
  "content": "…",
  "properties": { "level": 2 }
}
```

**返回体**：`{ "ok": true }`

### `blocks.update_content` — 只改正文

输入、拖动时最常用的那条路径（只动 content，最快）。

**请求参数**：`{ "doc_id": "doc-1", "block_id": "b1", "content": "新正文" }` · **返回体**：`{ "ok": true }`

### `blocks.move` — 移动块 / 调缩进

重排块在文档里的线性位置；列表的嵌套是靠 `indent` 表达的（不是树）。

**请求参数**

```json
{ "doc_id": "doc-1", "block_id": "b1", "after": "b0", "before": null, "indent": 1 }
// after 或 before 至少给一个（决定移到哪）；indent 可选（重排的同时调缩进）
```

**返回体**：`{ "ok": true }`
**错误**：`-32602` after 和 before 都没给。

### `blocks.delete` — 删块

**请求参数**：`{ "doc_id": "doc-1", "block_id": "b1" }` · **返回体**：`{ "ok": true }`

### `blocks.replace_all` — 整篇替换

把整篇文档的块一次性替换掉（同步 / 恢复的时候用）。

**请求参数**：`{ "doc_id": "doc-1", "blocks": [ /* Block[] */ ] }` · **返回体**：`{ "ok": true }`

### `blocks.search` — 全文搜索

**请求参数**

```json
{ "query": "关键词", "doc_id": "doc-1", "limit": 50 }
// doc_id 可选：限定在某文档内搜；省略 = 跨整个知识库
// limit 可选，缺省 50
```

**返回体**：`{ "blocks": [ /* 命中的 Block[] */ ] }`

---

## 设置 / 语音 — `settings.*` / `audio.*`

这两组和会话、agent 都无关：`settings.*` 管用户设置的读写，`audio.*` 管语音这块（看后端状态、把录音转成文字、读写语音配置）。

### `settings.get` — 读用户设置

**请求参数**：`{}` · **返回体**：= `settings.json` 的整个内容（任意 JSON 对象；后端不管结构，前端自己校验）

### `settings.set` — 写用户设置

整体写入（原子写，先写临时文件再改名，不会出现半个文件）。

**请求参数**：`{ "settings": { /* 任意 JSON 对象 */ } }` · **返回体**：`{ "ok": true }`

### `audio.status` — 语音后端状态

看当前用哪个后端、本地模型是否就绪。

**请求参数**：`{}`
**返回体**

```json
{ "active": { "id": "whisper", "wire": "openai" }, "local_ready": false, "local_model": "sense-voice" }
// active 为 null = 没有可用后端
```

### `audio.transcribe` — 语音转写

把一段录音转成文字。音频**恒为 WAV**（客户端先解码、重采样成 16k 单声道 PCM 再传），用 base64 直传；太长的录音由客户端分段。

**请求参数**

```json
{ "audio_b64": "UklGR…" }     // WAV 音频的 base64
```

**返回体**

```json
{ "segments": [ { "speaker": 0, "text": "识别出的文字" } ] }
// speaker 是说话人分离的接口位，暂恒 0
```

**错误**：`-32602`——未配置后端 / 音频为空 / 缺 key / 音频过大。

### `audio.config.read` — 读语音配置

和 `agent.config.*` 是同一套打码语义（api_key 打码）。

**请求参数**：`{}` · **返回体**：`{ "audio": { /* providers / default */ } }`

### `audio.config.write` — 写语音配置

只覆盖 `providers` 和 `default` 两个字段。

**请求参数**：`{ "audio": { "providers": [ … ], "default": "whisper" } }`
**返回体**：`{ "ok": true, "provider_count": 1, "active": "whisper" }`

---

## 其它

剩下两个不归类的方法：列项目、问版本。

### `projects.list` — 列项目

**请求参数**：`{}` · **返回体**：`{ "projects": [ … ] }`

### `server.info` — 版本信息

**请求参数**：`{}` · **返回体**：`{ "version": "abc1234", "protocol_version": 1 }`

---

## 通知 — daemon 主动推给客户端

前面都是客户端主动问、daemon 答。还有一条反过来的路：daemon 主动把消息推给客户端。通知**没有 `id`**，单向，客户端收到处理即可，不用回。它的信封是 `{ "jsonrpc":"2.0", "method":"<通知名>", "params":{…} }`。

| 通知                                        | `params`                                                    | 客户端拿它做什么                                                                          |
| ------------------------------------------- | ------------------------------------------------------------- | ----------------------------------------------------------------------------------------- |
| `agent.event`                             | `{ "session_id":"s1", "agent_id":"helper", "epoch":"…", "seq":43, "event": {…} }` | 已订阅 Agent 的过程流：正文流、工具进度、状态、审批/提问请求。序号不连续时重取快照 |
| `agent.error`                             | `{ "session_id":"s1", "error":"…" }`                       | 会话级错误（比如 chat 启动失败）。**必须消费**，否则客户端会一直等下去              |
| `session.metadata`                        | `{ "session_id":"s1", "roster": {…}, "queued_inputs": [], "apps_generation": 1 }` | Session 元数据；收到就整体替换本地快照                                              |
| `document.created`                        | `{ "document": {…} }`                                      | 文档新增                                                                                  |
| `document.updated` / `document.deleted` | `{ "doc_id":"doc-1" }`                                      | 文档改了 / 删了                                                                           |
| `block.created`                           | `{ "block": {…} }`                                         | 块新增                                                                                    |
| `block.updated` / `block.deleted`       | `{ "doc_id":"doc-1", "block_id":"b1" }`                     | 块改了 / 删了                                                                             |

### `agent.event` 里的 `event`

`event` 是一个 `AgentEvent`（用 `type` 字段区分种类，序列化后是小写下划线名）。一次回复里，你会按顺序收到大致这些：

```json
{ "type": "thinking_delta", "text": "…" }     // 思考增量（模型在「想」）
{ "type": "text_delta", "text": "…" }          // 正文增量（模型在「说」）——逐字推，界面拼接
{ "type": "tool_call_begin", "id": "…", "name": "file_read", … }   // 要调工具了
{ "type": "permission_required", "approval_id": "…", "tool_name": "…", … } // 等审批；回执必须带同一 id
{ "type": "tool_call_end",   "id": "…", … }    // 工具调完了
{ "type": "phase_changed", "…" }               // 阶段变化（准备中 / 执行工具 / …）
{ "type": "usage", "input_tokens": 1200, "output_tokens": 300 }    // 本轮 token 用量
{ "type": "run_settled" }                       // 这一轮彻底结束——界面这时恢复可输入
```

完整变体与字段以 `event.rs` 为准。**关键的一点**：客户端遇到没见过的 `type` 不要报错——旧客户端读新事件时，未知变体会被默认值兜底。这是新增事件不破坏老客户端的来源，所以内核可以随时加新事件。

### 一个容易混的地方：两个「结束」

`run_settled` 和 `loop_end` 是两个层级的结束信号：

- `loop_end`：**每做完一个工具批次**（模型一次要求的若干个工具调用）就发一次。后面可能还有——自动压缩会触发续跑、排队的消息会让它继续转。所以它只说明这一批工具跑完了。
- `run_settled`：**真的、彻底结束了**——不会再有重试、压缩、续跑。界面要恢复成「可以输入」的状态，看的是这个。

### 为什么有的走应答、有的走通知

一问一答、客户端主动发起的那些（发消息、回答问题），用请求/应答；不好预测什么时候发生的那些（模型在吐字、别的客户端改了文档），用通知推。
