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

- Session 订阅只负责元数据：roster、排队输入、App generation。
- Agent 订阅只负责一个 Agent 的过程流；主 Agent 和子 Agent 互不串流。
- 每条连接可订阅多个 Agent；断线后由客户端重建订阅。
- daemon 没有“所有会话全局广播”；未订阅的数据不会进入这条连接。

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

客户端打开或重连时的顺序：

1. `session.subscribe` 取得 `SessionSnapshot`；
2. `agent.subscribe` 取得主 Agent 快照；
3. 观察子 Agent 时按 agent id 再订阅；
4. 发现断线、epoch 变化或序号缺口，重新订阅并用快照整体替换本地状态。

## 历史读取

`agent.history` 以 opaque cursor 分页读取 `AgentMessageLog`。客户端历史显示原始消息和压缩、清空、回退、`run_ended` 边界；`MessageView` 只保存模型下一轮使用的有效消息，不作为界面历史来源。

## 连接出口

每条连接只有一个 writer 任务。RPC 应答、Agent 事件、Session 元数据和知识库通知都写入该连接的有界队列；队列满或 socket 写失败时丢弃该连接的后续推送，由客户端重连后快照恢复。一个慢客户端不能阻塞其他连接。

## 通知分工

- `agent.event`：已订阅 Agent 的过程流；
- `session.metadata`：已订阅 Session 的 roster、队列和 App generation；
- `agent.error`：`session.send` 受理后的启动失败；
- 知识库变更仍由 `document.*` / `block.*` 通知承载。
