# 会话存储与恢复

会话存储分四类：Agent 行为事实、会话列表索引、控制面登记、外部 artifact。`agent_event_logs` 是行为事实；其余数据服务查询、恢复和大块内容读取。

```mermaid
flowchart TB
    logs["agent_event_logs<br/>主/子 Agent 行为日志"] --> replay["重放<br/>消息窗口 / 配置 / 输入账本"]
    sessions["sessions<br/>列表索引"] --> list["会话列表"]
    agents["agents<br/>子 Agent 登记"] --> roster["成员恢复"]
    tasks["background_tasks<br/>后台命令登记"] --> recovery["中断收尾"]
    data["sessions/&lt;id&gt;/<br/>快照 / 大输出 / 附件"] --> files["文件 artifact"]
```

## 表结构

### agent_event_logs

主 Agent 与子 Agent 共用这张表。主 Agent 的日志键是 `main-{session_id}`，子 Agent 是自己的 `agent_id`。

```sql
CREATE TABLE agent_event_logs (
    agent_id   TEXT NOT NULL,
    seq        INTEGER NOT NULL,
    type       TEXT NOT NULL,
    payload    TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (agent_id, seq)
);
```

`seq` 只在同一个 `agent_id` 内递增。追加使用 `INSERT ... SELECT COALESCE(MAX(seq), -1) + 1 ... RETURNING seq`，事件写入、首条用户消息物化和列表索引更新在同一个事务里提交。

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

这是列表索引。创建会话只写 `AgentDefined`；首条用户消息同时插入索引行，因此空会话不进入列表，首条消息与索引不会分叉。

### agents

```sql
CREATE TABLE agents (
    id              TEXT PRIMARY KEY,
    origin_session  TEXT NOT NULL,
    parent          TEXT NOT NULL,
    name            TEXT NOT NULL DEFAULT '',
    summary         TEXT NOT NULL,
    status          TEXT NOT NULL,
    outcome_summary TEXT,
    started_at      TEXT NOT NULL,
    settled_at      TEXT
);
```

这张表登记子 Agent 的身份、归属、任务摘要和状态。`released` 行是归档索引：活跃成员表不再包含它，但按 agent id 仍能找到它的日志。daemon 重启时把残留 `running` 改成 `interrupted`。

### background_tasks

后台命令和哑进程没有事件流。登记行保存观察、恢复和通知所需的控制面状态；输出文件和运行期缓冲由任务系统维护。

## 外部 artifact

| 内容 | 位置 | 日志中保存什么 |
|---|---|---|
| 编辑快照 | `sessions/<id>/snapshots/` | `ConversationRewound.snapshot_point` |
| 后台输出 | `sessions/<id>/agents/<agent_id>/tools/` | 登记行与摘要 |
| 图片附件 | 会话数据目录 | 消息里的路径 |
| 大工具结果 | 会话数据目录 | 截断结果、路径和说明 |

## 写入与删除

事件只从 `AgentEventLog::append` 写入。写入失败返回错误，当前 Step 或调用方失败，不再先修改内存窗口后静默丢失事实。

释放子 Agent 时，`AgentReleased` 事件和 `agents.status = released` 在同一个事务里提交。成功后移除内存成员并释放池位；日志保留到会话销毁。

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
    M->>DB: AgentDefined / AgentConfigUpdated
    DB-->>M: workspace + AgentConfig
    M->>DB: 重放主 Agent 日志
    DB-->>M: 消息窗口 + 未领取输入
    M->>DB: agents / background_tasks
    DB-->>M: 成员与任务登记
    M->>R: 重建 ContextManager 与队列
    R-->>C: SessionSnapshot
```

读取失败会让装载失败，不再把坏日志当作空历史。残留的 running 子 Agent 和后台任务改为 interrupted；环境快照、hook 注入和记忆检索在下一次上下文组装时重新获取。
