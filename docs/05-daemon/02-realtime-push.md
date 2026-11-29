# 实时推送：显式订阅与原子快照

实时推送解决两件事：客户端要看到正在发生的过程；断线或漏收后要能回到正确状态。前者靠在线事件，后者靠快照，不用事件补发。

## 订阅模型

```mermaid
flowchart LR
    client["WebSocket 连接"] --> session_sub["session.subscribe"]
    client --> agent_sub["agent.subscribe<br/>可同时订阅多个"]
    session_sub --> snapshot["SessionSnapshot"]
    agent_sub --> agent_snapshot["AgentSnapshot"]
    session_sub --> metadata["session.metadata"]
    agent_sub --> stream["AgentStreamEvent"]
    metadata --> writer["连接 writer<br/>有界队列"]
    stream --> writer
    writer --> socket["唯一 socket 写者"]
```

- Session 订阅只负责元数据：roster、排队输入、工具面代际。
- Agent 订阅只负责一个 Agent 的过程流；主 Agent 和子 Agent 互不串流。
- 每条连接可订阅多个 Agent；断线后由客户端重建订阅。
- daemon 没有「所有会话全局广播」；未订阅的数据不会进入这条连接。

## 事件与快照

`AgentSnapshot` 来自持久消息历史和当前运行态，包含：

```text
运行状态与配置
历史尾部和 history cursor
stream_epoch 与 last_seq
完整 pending approval / question
usage 与 last_run
```

`AgentStreamEvent` 在线事件带 `session_id`、`agent_id`、`epoch`、`seq`。序号只用于判断新鲜程度和断线后的缺口；过程 token 不做补发。

快照和事件流之间不留缝：订阅时先挂上转发任务，再取快照，取完把「同一 `epoch` 且 `seq` 不超过快照水位」的事件丢掉（`api/wire/stream/subscription.rs` 的 `SnapshotWatermark`）。顺序是先接住、再按水位去重，不是先丢一段再补。

客户端打开或重连时的顺序：

1. `session.subscribe` 取得 `SessionSnapshot`；
2. `agent.subscribe` 取得主 Agent 快照；
3. 观察子 Agent 时按 agent id 再订阅；
4. 发现断线、epoch 变化或序号缺口，重新订阅并用快照整体替换本地状态。

## 历史读取

`agent.history` 以不透明 cursor（`AgentHistoryPage` 的 `next_cursor`，客户端原样带回）分页读取 `AgentMessageLog`。客户端历史显示原始消息和压缩、清空、回退、`run_ended` 边界；`MessageView` 只保存模型下一轮使用的有效消息，不作为界面历史来源。

## 每条连接只有一个写者

每条连接只有一个 writer 任务。RPC 应答、Agent 事件、Session 元数据和知识库通知都写入该连接的有界队列（`api/wire/stream/sink.rs` 的 `CONNECTION_OUTBOX`）。队列满时 `notify` 等待而不是丢帧，慢客户端只让它自己这条连接滞后，别的连接照常。socket 写失败说明连接已经没了，转发任务随之退出，客户端重连后靠快照恢复。真正会丢数据只有一种情况：广播被这条连接追不上（`Lagged`），这时经 `agent.error` 通知客户端重取状态。

## 通知分工

- `agent.event`：已订阅 Agent 的过程流；
- `session.metadata`：已订阅 Session 的 roster、队列和 工具面代际；
- `agent.error`：会话级错误，包括 `session.send` 受理后的启动失败和广播丢帧后让客户端重取状态的提示；
- 知识库变更由 `document.changed` / `document.deleted` 承载，带着工作空间的句柄和文档 ID；打开或关闭一个工作空间发 `workspaces.changed`。接口处理完一次改动会发，监听扫出磁盘上的变化也会发。
