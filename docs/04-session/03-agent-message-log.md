# 对话历史（AgentMessageLog）

模型每一轮该看到什么、界面上回退一次要退到哪、历史检索从哪里查，这几件事都要从同一份记录算出来。这份记录就是 `AgentMessageLog`：一个 Agent 的有序消息历史，主 Agent 和每个子 Agent 各有一份。

## Message

```rust
pub struct Message {
    pub sender: MessageSender,
    pub kind: MessageKind,
    pub content: Vec<ContentBlock>,
    pub created_at_ms: i64,
}
```

`sender` 表示谁发出了这条消息。标准发送者是 `user`、`assistant`、`system`、`tool`、`environment` 和 `hook`；App、工具、子 Agent 和插件可以传自定义 id，例如 `app:shell`、`tool:mcp/github`、`agent:sub-123`。

`kind` 表示消息在上下文里的语义。它必须是有限集合，因为 Provider 角色、压缩、清空和回退都依赖它：

| `kind`        | 作用                                       |
| --------------- | ------------------------------------------ |
| `user`        | 用户输入                                   |
| `assistant`   | 模型正文、思考和工具调用                   |
| `tool_result` | 工具执行结果                               |
| `environment` | 本次组装使用的环境变化，只在装配过程中存在 |
| `hook`        | Hook 注入                                  |
| `sub_agent`   | 子 Agent 汇报                              |
| `notice`      | 系统、任务或 App 的通知                    |
| `compact`     | 压缩后生成的摘要消息                       |

系统提示和工具声明不算对话消息。由这份日志算出的「当前有效消息」（`MessageView`）只包含对话消息；真正发给模型的那份输入（`ModelContext`）再把它和环境项按顺序组合起来。环境项是每轮组装时注入的运行时信息，以 `ContextEntry::Runtime` 的形式存在，不写进本日志。

`created_at_ms` 是 UTC Unix 毫秒。消息离开数据库后仍然保留时间，因此内存视图、输入队列、App 通道和未来检索都可以按同一时间轴处理。数据库同步保存该字段并建立时间索引。

## 历史操作

清空、回退、压缩边界和运行结束不是 Message。它们保存在历史操作表中：

```rust
pub enum HistoryAction {
    Compact {
        summary_seq: i64,
        replaced_through_seq: i64,
    },
    Clear,
    Rewind {
        target_seq: i64,
        snapshot_point: Option<String>,
        reason: String,
    },
    RunEnded {
        run: RunEnded,
    },
}
```

`Compact` 的摘要内容本身仍写入 `agent_messages`，操作只记压缩边界（摘要取代到哪一条为止），尾部内容不复制。回退只改变有效视图，不制造一条“回退消息”。

## 消息列表和索引

历史的事实来源只有一份 `Vec<Message>`。`MessageIndex` 是从它派生的辅助对象：

```rust
pub struct MessageIndex {
    pub message_count: usize,
    pub by_kind: BTreeMap<MessageKind, usize>,
    pub by_sender: BTreeMap<String, usize>,
}
```

索引可以随时从消息列表重建，不能保存独立的消息正文。它负责快速分类和统计；筛选正文仍以消息列表为准。

历史操作不进索引，它和消息列表并列读取，按 `at_seq` 和操作顺序参与投影。

```mermaid
flowchart LR
    append["追加 Message"] --> log["AgentMessageLog<br/>唯一事实"]
    log --> index["MessageIndex<br/>可重建"]
    log --> context["MessageView<br/>当前有效消息"]
    log --> history["界面历史<br/>原文和边界"]
    index --> stats["分类与统计"]
```

## 存储

每个 Agent 的消息保存在 `agent_messages`：

```sql
CREATE TABLE agent_messages (
    agent_id     TEXT NOT NULL,
    seq          INTEGER NOT NULL,
    type         TEXT NOT NULL,
    payload      TEXT NOT NULL,
    created_at   TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (agent_id, seq)
);
```

`seq` 是 Agent 内单调顺序，也是回退目标。`created_at_ms` 用于时间范围筛选，并建立 `(agent_id, created_at_ms)` 索引。

历史操作保存在 `agent_history_ops`：

```sql
CREATE TABLE agent_history_ops (
    agent_id      TEXT NOT NULL,
    seq           INTEGER NOT NULL,
    at_seq        INTEGER NOT NULL,
    type          TEXT NOT NULL,
    payload       TEXT NOT NULL,
    created_at    TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (agent_id, seq)
);
```

`at_seq` 表示操作发生在哪条消息之后，`seq` 只用于同一位置的多个操作排序。消息与操作在同一事务中提交。

运行时只接受当前的 `Message` 和 `HistoryAction`。旧库由一次性数据迁移转换成当前结构，daemon 启动时不解析、不转换旧格式。

## 读写边界

写入历史只有一条路径：

```rust
impl AgentMessageLog {
    pub fn append(&self, message: &Message) -> Result<i64, String>;
    pub fn write(&self, write: &HistoryWrite) -> Result<(), String>;
}
```

读取入口按用途分开：

- `effective_messages()`：模型上下文视图，应用压缩、清空和回退；
- `history_page(cursor, limit)`：界面历史分页，按 opaque cursor 返回消息，以及压缩、清空、回退和 Run 收尾边界；
- `search_timeline(query, limit)`：客户端当前时间线内的文本检索，压缩边界保留，清空和回退已经应用；
- `search_archive(query, limit, context)`：AI 历史检索对物理记录的检索，返回物理 `seq` 和命中的前后消息。

`history_search` 不直接持有 Session 或数据库。它把模型参数和 `ToolContext` 里的 `session_id`、`agent_id` 组成 `HistoryQuery`，交给 `HistoryQuerySource`。会话装配层负责把查询落到具体的日志：主 Agent 的 `main` 映射为 `main-{session_id}`，子 Agent 直接用自己的 `agent_id`。然后调用对应 `AgentMessageLog` 的 `search_archive()`。主 Agent 和子 Agent 共用同一查询入口，读到的是各自的日志。

待处理输入不属于历史。入队和销账通过 `InputCommand` 写入 `agent_inputs`；输入真正被消费时，才把对应 `Message` 追加到 `agent_messages`。

## 生命周期

主 Agent 的消息历史随 Session 销毁。子 Agent 休眠不会删除历史；重新唤醒时从消息列表重建运行时。释放后的子 Agent 历史保留到 Session 销毁，用于归档查看。
