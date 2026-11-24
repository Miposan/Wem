# 会话存储与恢复

daemon 在客户端全部断开 10 秒后退休，会话数据必须能原样恢复到新进程里。这些数据分四类：Message 历史、历史操作、Agent 当前状态、控制面登记与外部 artifact。`agent_messages` 只保存内容 Message，`agent_history_ops` 保存压缩、清空、回退和运行结束；建表语句在 `wem-rs/crates/wem-agent/src/repo/schema.rs`。

```mermaid
flowchart TB
    logs["agent_messages<br/>主/子 Agent Message 历史"] --> replay["重放<br/>消息窗口 / 回退点"]
    ops["agent_history_ops<br/>历史操作"] --> replay
    inputs["agent_inputs<br/>待处理输入"] --> queue["运行时投递队列"]
    sessions["sessions<br/>列表索引"] --> list["会话列表"]
    agents["agents<br/>主/子 Agent 当前状态与配置"] --> roster["成员与配置恢复"]
    tasks["background_tasks<br/>后台命令登记"] --> recovery["中断收尾"]
    data["sessions/&lt;id&gt;/<br/>快照 / 大输出 / 附件"] --> files["文件 artifact"]
```

## 表结构

### agent_messages

主 Agent 与子 Agent 共用这张表。主 Agent 的键是 `main-{session_id}`，子 Agent 是自己的 `agent_id`。这里只写内容 Message，不写配置、释放状态或待处理输入。

```sql
CREATE TABLE agent_messages (
    agent_id   TEXT NOT NULL,
    seq        INTEGER NOT NULL,
    type       TEXT NOT NULL,
    payload    TEXT NOT NULL,
    created_at TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (agent_id, seq)
);
```

`seq` 只在同一个 `agent_id` 内递增；`created_at_ms` 是消息的 UTC Unix 毫秒。追加使用 `INSERT ... SELECT COALESCE(MAX(seq), -1) + 1 ... RETURNING seq`，Message、首条用户消息物化和列表索引更新在同一个事务里提交。`(agent_id, created_at_ms)` 建立时间索引。

### agent_history_ops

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

历史操作不属于 Message。`at_seq` 指向操作之前的最后一条消息；同一位置的多个操作按 `seq` 排序。Message 和操作在同一事务中提交。

### sessions

```sql
CREATE TABLE sessions (
    id            TEXT PRIMARY KEY,
    workspace     TEXT NOT NULL DEFAULT '',
    title         TEXT NOT NULL DEFAULT '',
    message_count INTEGER NOT NULL DEFAULT 0,
    created_at    TEXT NOT NULL,
    updated_at    TEXT NOT NULL
);
```

这是列表索引。创建会话只写 `agents` 的 main 行；首条用户消息同时插入索引行，因此空会话不进入列表，首条消息与索引不会分叉。

### agents

```sql
CREATE TABLE agents (
    id              TEXT PRIMARY KEY,
    origin_session  TEXT NOT NULL,
    parent          TEXT NOT NULL,
    kind            TEXT NOT NULL,
    name            TEXT NOT NULL DEFAULT '',
    summary         TEXT NOT NULL,
    status          TEXT NOT NULL,
    config          TEXT NOT NULL,
    outcome_summary TEXT,
    started_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    settled_at      TEXT
);
```

这张表同时登记 main 与 sub Agent，保存身份、当前 `AgentConfig` 和生命周期。`released` 行是归档索引：活跃成员表不再包含它，但按 agent id 仍能找到它的消息历史。daemon 重启时把残留 running 子 Agent 改成 interrupted。

### agent_inputs

忙时尚未进入对话的用户输入写在这里。输入被消费或撤回后删除；正常进入对话时另写一条 `Message`。崩溃恢复时，未消费输入按顺序转成 `Message` 并删除账本行，不自动启动执行。

```sql
CREATE TABLE agent_inputs (
    id         TEXT PRIMARY KEY,
    agent_id   TEXT NOT NULL,
    delivery   TEXT NOT NULL,
    message    TEXT NOT NULL,
    created_at TEXT NOT NULL
);
```

### background_tasks

后台命令没有事件流。登记行保存观察、恢复和通知所需的控制面状态；输出文件由任务系统维护。daemon 重启时把残留 `running` 行标成 `interrupted`；会话再次打开时，这些登记行重新进入 `TaskRegistry`，输出仍指向原来的 `bg-<id>.txt`。

## 外部 artifact

| 内容 | 位置 | 日志中保存什么 |
|---|---|---|
| 编辑快照 | `sessions/<id>/snapshots/` | `HistoryAction::Rewind.snapshot_point` |
| 后台输出 | `sessions/<id>/agents/<agent_id>/tools/` | 登记行与摘要 |
| 图片附件 | 会话数据目录 | 消息里的路径 |
| 大工具结果 | 会话数据目录 | 截断结果、路径和说明 |

## 写入与删除

普通 Message 通过 `append` 写入；压缩、清空、回退、运行结束和配套提示通过 `write(HistoryWrite)` 在事务中写入消息表与 `agent_history_ops`。待处理输入通过 `InputCommand` 写入 `agent_inputs`。写入失败返回错误，当前 Step 或调用方失败。

释放子 Agent 时只更新 `agents.status = released`。成功后移除内存成员并释放池位；消息历史保留到会话销毁。

会话销毁删除主日志、全部子日志（含已释放归档）、成员登记、后台任务登记、列表索引和会话数据目录。

## 恢复

daemon 冷启动不预载会话。客户端打开会话时：

```mermaid
sequenceDiagram
    participant C as Client
    participant M as SessionManager
    participant DB as SQLite
    participant R as AgentRuntime

    C->>M: open(session_id)
    M->>DB: agents.config
    DB-->>M: workspace + AgentConfig
    M->>DB: 重放主 Agent Message 历史
    DB-->>M: 消息窗口 + 回退点
    M->>DB: agent_inputs / agents / background_tasks
    DB-->>M: 待处理输入、成员配置与后台命令登记
    M->>M: 待处理输入转正式消息并销账
    M->>R: 用消息窗口重建 ContextManager
    M-->>C: session.subscribe / SessionSnapshot
```

读取失败即装载失败，不会把坏日志当作空历史。残留的 running 子 Agent 和后台任务改为 interrupted；环境快照、hook 注入和记忆检索在下一次上下文组装时重新获取。
