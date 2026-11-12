# 对话日志（AgentEventLog）

`AgentEventLog` 是一个 Agent 的 append-only 对话日志。`agent_event_logs` 只持久化消息和改变当前对话投影的边界；Agent 配置、生命周期和待处理输入分别由当前状态表保存。

日志属于 Agent，不属于某一次 Run。AgentRuntime 可以创建、休眠和销毁；释放子 Agent 只更新 `agents` 当前状态，不删除对话历史。

## 基本形状

一个 Agent 一份日志，键统一是 `agent_id`。

```rust
pub struct AgentEventLog {
    agent_id: String,
    store: EventStore,
}

pub enum HistoryEvent {
    MessageAppended {
        message: Message,
        cause: Option<EventCause>,
    },
    ConversationCompacted {
        summary: Message,
        retained_tail: Vec<Message>,
        base_len: usize,
    },
    ConversationCleared,
    ConversationRewound {
        target_seq: i64,
        snapshot_point: Option<String>,
        reason: String,
    },
    // 以下两条是输入账本写入指令，持久化到 agent_inputs。
    InputEnqueued {
        id: String,
        delivery: DeliveryMode,
        message: Message,
    },
    InputClaimed { ids: Vec<String> },
}
```

`InputEnqueued` / `InputClaimed` 仍是运行时的写入指令，但写入 `agent_inputs` 待处理输入表，不进入 `agent_event_logs`。消息真正进入对话时，另写 `MessageAppended`。

```mermaid
flowchart LR
    runtime["AgentRuntime"] -->|"append"| log["AgentEventLog<br/>key = agent_id"]
    runtime -->|"输入账本"| inputs["agent_inputs<br/>待处理输入"]
    runtime -->|"当前配置 / 状态"| agents["agents<br/>主/子 Agent 当前状态"]
    inputs --> queue["运行时投递队列"]
    log --> replay["replay()<br/>ConversationHistory"]
    replay --> context["ContextWindow"]
    replay --> display["界面历史"]
    replay --> rewind["回退点"]
```

## 事件边界

| 事件                      | 记录什么                                 |
| ------------------------- | ---------------------------------------- |
| `MessageAppended`       | 用户输入、模型回复、工具结果、通知或汇报 |
| `ConversationCompacted` | 旧消息折成摘要并保留尾部                 |
| `ConversationCleared`   | 对话从边界处重新开始                     |
| `ConversationRewound`   | 有效历史折回目标边界                     |

Agent 定义、配置变更、释放状态和待处理输入都不属于这张表。`agents` 保存主/子 Agent 的当前身份、配置和状态；`agent_inputs` 保存尚未进入对话的用户输入。

消息里的 `cause` 说明来源，不引入重复的事件类型：

```rust
pub enum EventCause {
    UserRequest { request_id: String },
    SubAgentReport { agent_id: String },
    TaskCompleted { task_id: String },
}
```

后台任务状态不写进这份日志。任务完成需要进入对话时，写一条 `MessageAppended`，`cause` 指向任务 id；任务观察、进度和停止入口归 TaskRegistry。

## 写入规则

日志写入是强承诺：

```rust
impl AgentEventLog {
    pub fn append(&self, event: HistoryEvent) -> Result<i64, StoreError>;
}
```

执行顺序固定：

1. 构造 `HistoryEvent`；
2. 事务写入日志并更新索引；
3. 把事实应用到内存投影；
4. 广播 `AgentEvent` 实时事件。

写入失败时当前 Step 失败，不能继续修改 `ContextWindow`。读取失败时返回 `StoreError`，不能把坏日志伪装成空历史。

释放子 Agent 不写对话日志。`agents.status` 改为 `released`，随后移除内存成员并让 TaskRegistry 登记行落定；已有对话日志保持只读归档。

## 重放

对话日志的 `replay()` 只返回对话读面：

```rust
pub struct ConversationHistory {
    pub messages: Vec<Message>,
    pub rewind_points: Vec<RewindPoint>,
}
```

重放规则：

1. `MessageAppended` 进入消息历史；
2. `ConversationCompacted` 把旧段替换为摘要和保留尾部，并保留当时投影里 `base_len` 之后的消息；这些消息来自摘要快照之后、压缩事件之前已经追加的条目；
3. `ConversationCleared` 清空之前的有效消息；
4. `ConversationRewound` 把有效历史折回目标边界。

模型上下文和界面历史可以使用不同投影。压缩后，模型上下文使用摘要；历史展示可以展开原文。清空和回退同时影响两者，避免已放弃路径继续参与当前对话。

## 生命周期

主 Agent 随 Session 出生和销毁。子 Agent 有三个阶段：

这些状态和当前 `AgentConfig` 都保存在 `agents` 表。状态转换不产生对话记录；只有对话内容变化时才写 `agent_event_logs`。

| 阶段          | AgentRuntime | 活跃成员表        | 日志       |
| ------------- | ------------ | ----------------- | ---------- |
| Active / Idle | 存在         | 在 `sub_agents` | 可追加     |
| Hibernated    | 销毁         | 在 `sub_agents` | 可重放恢复 |
| Released      | 销毁         | 已移除            | 只读归档   |

```mermaid
stateDiagram-v2
    [*] --> Active: spawn / fork
    Active --> Idle: 本轮完成
    Idle --> Hibernated: 空闲超时
    Hibernated --> Active: 唤醒
    Active --> Released: release
    Idle --> Released: release
    Hibernated --> Released: release
    Released --> [*]: Session 销毁
```

释放后的 `agent_id` 不能再接收消息、唤醒或追加工具结果。主对话中的 `agent_id` 只是历史引用；查看完整过程时，通过 `agents` 归档行找到对应日志。

Session 销毁时删除主日志、全部子日志、成员登记、任务登记和会话数据目录。归档跟随 Session 的生命周期，不单独长期保留。

## 外部数据

日志只记录对话内容和投影边界。

| 数据            | 存放处                          |
| --------------- | ------------------------------- |
| 文件原文快照    | SnapshotStore                   |
| 大工具输出      | 会话数据目录                    |
| 图片附件        | 会话数据目录                    |
| 后台任务控制面  | TaskRegistry / background_tasks |
| Agent 当前配置  | `agents.config`               |
| Agent 生命周期  | `agents.status`               |
| 待处理输入      | `agent_inputs`                |
| 环境快照        | 组装上下文时重新采集            |
| Run / Step 状态 | AgentRuntime                    |
| 流式增量        | AgentEvent 实时事件             |

日志中的消息可以携带路径、快照点或任务 id；读取详情时再访问对应存储。
