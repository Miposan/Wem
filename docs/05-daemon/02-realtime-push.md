# 实时推送：显式订阅与原子快照

实时推送解决两件事：客户端要看到正在发生的过程；断线或漏收后要能回到正确状态。前者靠在线事件，后者先试补发、补不齐再靠快照。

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

`AgentStreamEvent` 在线事件带 `session_id`、`agent_id`、`epoch`、`seq`。序号在同一纪元内单调。纪元只在流被新建时换：会话闲置卸载再重建时事件流被原样认领，纪元不变、序号接着走（订阅归连接，不随会话对象消亡），所以序号缺口只来自断线或丢帧。

快照和事件流之间不留缝：订阅时先挂上转发任务，再取快照，取完把「同一 `epoch` 且 `seq` 不超过快照水位」的事件丢掉（`api/wire/stream/subscription.rs` 的 `SnapshotWatermark`）。顺序是先接住、再按水位去重，不是先丢一段再补。

客户端打开或重连时的顺序：

1. `session.subscribe` 取得 `SessionSnapshot`；
2. `agent.subscribe` 取得主 Agent 快照；
3. 观察子 Agent 时按 agent id 再订阅；
4. 发现断线、epoch 变化或序号缺口，重新订阅并用快照整体替换本地状态。

## 断线补发：先补，补不齐再取快照

内核给每条流记最近 512 条事件（`wem-agent` 的 `AgentEventStream`）。订阅带 `since = {epoch, seq}` 时，先补发 seq 之后的那一段，再接实时流；补发的最后一条就是水位，实时流里和它重叠的不再发一遍（`api/wire/stream/subscription/watermark.rs` 的 `resume_or_snapshot`）。四种情况补不了，交回空、客户端按快照整体重建：纪元对不上（内核重启过）、隔得太久（要的那条已经被挤出环）、报的序号比最新的还靠后、环里引用的正文在账本里取不到。

补发环不在内存里给大正文存第二份。工具调用开始、结束这两类事件的参数与输出在账本里有原文（落盘先于发事件），环里只记调用 id 和一小截界面摘要，补发时按 id 回账本取、按发出时的同一个式子拼回来。账本里没有对应记录的事件（文字与思考增量、阶段、用量、审批请求）原样记在环里——它们本来就小，只有审批参数、排队输入的正文这少数几种可能较长。

## 历史读取

`agent.history` 以不透明 cursor（`AgentHistoryPage` 的 `next_cursor`，客户端原样带回）分页读取 `AgentMessageLog`。客户端历史显示原始消息和压缩、清空、回退、`run_ended` 边界；`MessageView` 只保存模型下一轮使用的有效消息，不作为界面历史来源。

## 每条连接只有一个写者

每条连接只有一个 writer 任务。RPC 应答、Agent 事件、Session 元数据和知识库通知都写入该连接的有界队列（`api/wire/stream/sink.rs` 的 `CONNECTION_OUTBOX`）。队列满时 `notify` 等待而不是丢帧，慢客户端只让它自己这条连接滞后，别的连接照常。socket 写失败说明连接已经没了，转发任务随之退出，客户端重连后靠快照恢复。真正会丢数据只有一种情况：广播被这条连接追不上（`Lagged`），这时经 `agent.error` 通知客户端重取状态。

## 通知分工

- `agent.event`：已订阅 Agent 的过程流；
- `session.metadata`：已订阅 Session 的 roster、队列和 工具面代际；
- `agent.error`：会话级错误，包括 `session.send` 受理后的启动失败和广播丢帧后让客户端重取状态的提示；
- 知识库变更由 `document.changed` / `document.deleted` 承载，带着工作空间的句柄和文档 ID；打开或关闭一个工作空间发 `workspaces.changed`。接口处理完一次改动会发，监听扫出磁盘上的变化也会发。
