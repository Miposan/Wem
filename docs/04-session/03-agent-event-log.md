# AgentEventLog

`AgentEventLog` 是一个 Agent 的 append-only 行为日志。它记录配置、消息、输入账本和对话边界；`ContextWindow`、界面历史、回退点和待处理输入都从它重放。

日志属于 Agent，不属于某一次 Run。AgentRuntime 可以创建、休眠和销毁；日志在 Agent 生命周期内只追加，释放子 Agent 只结束活跃身份，不删除历史。

## 基本形状

一个 Agent 一份日志，键统一是 `agent_id`。

```rust
pub struct AgentEventLog {
    agent_id: String,
    store: EventStore,
}

pub enum HistoryEvent {
    AgentDefined {
        parent: Option<String>,
        name: String,
        config: AgentConfig,
    },
    AgentConfigUpdated {
        config: AgentConfig,
    },
    MessageAppended {
        message: Message,
        cause: Option<EventCause>,
    },
    InputEnqueued {
        id: String,
        delivery: DeliveryMode,
        message: Message,
    },
    InputClaimed {
        ids: Vec<String>,
    },
    ConversationCompacted {
        summary: Message,
        retained_tail: Vec<Message>,
    },
    ConversationCleared,
    ConversationRewound {
        target_seq: i64,
        snapshot_point: Option<String>,
        reason: String,
    },
    AgentReleased {
        summary: String,
    },
}
```

`HistoryEvent` 是持久事实。实时界面事件单独叫 `RuntimeEvent`，例如文字增量、思考增量和工具进度；它们不写进日志。

```mermaid
flowchart LR
    runtime["AgentRuntime"] -->|"append"| log["AgentEventLog<br/>key = agent_id"]
    log --> replay["replay()<br/>AgentHistory"]
    replay --> context["ContextWindow"]
    replay --> display["界面历史"]
    replay --> queue["待处理输入"]
    replay --> rewind["回退点"]
```

## 事件边界

| 事件 | 记录什么 |
|---|---|
| `AgentDefined` | Agent 出生时的父级、名字和配置 |
| `AgentConfigUpdated` | 配置变更 |
| `MessageAppended` | 用户输入、模型回复、工具结果、通知或汇报 |
| `InputEnqueued` | 忙碌时收到的输入 |
| `InputClaimed` | 输入被消费或撤销 |
| `ConversationCompacted` | 旧消息折成摘要并保留尾部 |
| `ConversationCleared` | 对话从边界处重新开始 |
| `ConversationRewound` | 有效历史折回目标边界 |
| `AgentReleased` | 子 Agent 结束活跃身份 |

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
4. 广播 `RuntimeEvent`。

写入失败时当前 Step 失败，不能继续修改 `ContextWindow`。读取失败时返回 `StoreError`，不能把坏日志伪装成空历史。

跨 Agent 的事实用批量写入。释放子 Agent 时，下面四件事在同一个事务里完成：

1. 子日志追加 `AgentReleased`；
2. 主日志追加汇报 `MessageAppended`；
3. `agents` 登记行改为 `Released`；
4. 会话列表索引更新。

事务成功后，内存成员表移除这个子 Agent，TaskRegistry 登记行落定。事务失败则释放失败，原状态保持可继续操作。

## 重放

`replay()` 返回完整读面，不只是消息列表：

```rust
pub struct AgentHistory {
    pub config: AgentConfig,
    pub lifecycle: AgentLifecycle,
    pub messages: Vec<Message>,
    pub pending_inputs: Vec<PendingInput>,
    pub rewind_points: Vec<RewindPoint>,
}
```

重放规则：

1. `AgentDefined` 建立初始配置，后续 `AgentConfigUpdated` 覆盖配置；
2. `MessageAppended` 进入消息历史；
3. `InputEnqueued` 进入输入账本，`InputClaimed` 移除对应输入；
4. `ConversationCompacted` 把旧段替换为摘要和保留尾部；
5. `ConversationCleared` 清空之前的有效消息；
6. `ConversationRewound` 把有效历史折回目标边界；
7. `AgentReleased` 结束生命周期，日志转为只读归档。

模型上下文和界面历史可以使用不同投影。压缩后，模型上下文使用摘要；历史展示可以展开原文。清空和回退同时影响两者，避免已放弃路径继续参与当前对话。

## 生命周期

主 Agent 随 Session 出生和销毁。子 Agent 有三个阶段：

| 阶段 | AgentRuntime | 活跃成员表 | 日志 |
|---|---|---|---|
| Active / Idle | 存在 | 在 `sub_agents` | 可追加 |
| Hibernated | 销毁 | 在 `sub_agents` | 可重放恢复 |
| Released | 销毁 | 已移除 | 只读归档 |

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

释放后的 `agent_id` 不能再接收消息、唤醒或追加工具结果。主日志中的 `agent_id` 只是历史引用；查看完整过程时，通过 `agents` 归档行找到对应日志。

Session 销毁时删除主日志、全部子日志、成员登记、任务登记和会话数据目录。归档跟随 Session 的生命周期，不单独长期保留。

## 外部数据

日志记录行为事实和引用，不保存大块数据。

| 数据 | 存放处 |
|---|---|
| 文件原文快照 | SnapshotStore |
| 大工具输出 | 会话数据目录 |
| 图片附件 | 会话数据目录 |
| 后台任务控制面 | TaskRegistry / background_tasks |
| 环境快照 | 组装上下文时重新采集 |
| Run / Step 状态 | AgentRuntime |
| 流式增量 | RuntimeEvent |

日志中的消息可以携带路径、快照点或任务 id；读取详情时再访问对应存储。
