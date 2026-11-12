# 对话回退：把当前视图拨回安全边界

一次编码任务走偏时，用户需要的不只是撤回几个文件。模型上下文里可能已经留着失败方案、误判的工具结果和一轮轮追问；如果只把磁盘改回去，模型下一轮仍会沿着旧思路继续。回退要同时处理这两件事：当前对话从哪里重新开始，工作区恢复成什么样子。

Wem 的回退是线性轨迹上的投影操作。事件日志继续追加，旧事实不删除；`Rewound` 事件把当前有效历史折回一个安全边界。这个设计先服务“回到那个点继续聊”，不做多个分支并行和切换。

## 一、三个层次先分开

物理日志回答“发生过什么”。它是审计和恢复的底账，永远 append-only。

有效历史回答“下一轮模型应该看见什么”。它由物理日志重放出来，遇到压缩、清空和回退事件时改变投影。

回退点回答“用户能选择哪里”。内核只把用户消息、助手完整回答这类可理解边界交给客户端；客户端拿到 opaque id，不直接解释数据库序号。

```mermaid
flowchart LR
    physical["物理日志<br/>append-only"] --> fold["折叠投影<br/>压缩 / 清空 / Rewound"]
    fold --> effective["有效历史<br/>模型上下文与界面展示"]
    points["回退点列表<br/>opaque point_id"] --> ui["/rewind 选择器"]
    ui --> execute["session.rewind_conversation"]
    execute --> physical
    execute --> workspace["SnapshotStore"]
```

这条边界让回退可以审计：被放弃的内容仍在物理日志里；同时让后续对话干净：模型和界面都只看当前有效历史。

## 二、一次回退发生什么

用户在 `/rewind` 里看到的是统一回退点，而不是两套“对话点”和“文件快照点”。每个点带一个标题、时间、类型，以及它绑定的文件。一个点可能来自一条用户消息，也可能来自一轮助手回答；如果那一轮发生过文件编辑，同一个点会携带对应的编辑快照。

```mermaid
sequenceDiagram
    participant U as 用户
    participant TUI as /rewind 选择器
    participant D as daemon
    participant S as Session
    participant L as AgentEventLog
    participant W as SnapshotStore

    U->>TUI: 打开回退点列表
    TUI->>D: session.rewind_points
    D->>S: list_rewind_points
    S-->>TUI: point_id / 标题 / 绑定文件
    U->>TUI: 选择一个点
    TUI->>D: session.rewind_conversation(point_id)
    D->>S: rewind_conversation
    S->>S: 检查运行状态、任务与输入
    alt 点上绑定快照
        S->>W: 先保存当前状态，再恢复旧快照
    end
    S->>L: 追加 Rewound
    S->>L: 追加系统消息
    S->>S: 重建 ContextManager 窗口
    S-->>TUI: SystemNotice
```

执行前有四类检查：

1. 主 Agent 必须空闲，没有进行中的 Run。
2. 排队输入、待审批和待提问先处理完。
3. 会话里不能有 Running 状态的后台任务。
4. 子 Agent 先释放。

检查通过后，Session 持有主运行时锁完成回退，避免另一路请求在投影切换时把新消息写进旧现场。

## 三、回退点从哪里来

`AgentEventLog` 先重放当前有效历史，只保留用户能理解的边界：

| 边界 | 含义 | 适用场景 |
|---|---|---|
| 用户消息后 | 保留这次提问，撤掉后续执行 | 重试这一轮 |
| 助手完整回答后 | 保留这轮问答，回到它之前继续 | 从中间某轮换方向 |

候选点会再做一次工具配对校验。落在 `tool_use` 和 `tool_result` 中间的位置不能暴露给用户；那种边界发给 Anthropic Messages 或 DeepSeek Responses 会因为配对缺失被拒绝。

编辑快照绑定到同一轮的用户消息边界。快照在一轮第一次编辑前创建，保存的是该轮开始前的原文；因此回退到这条用户消息时，语义是“保留这次请求，撤掉这轮执行过程和文件改动”。没有绑定快照的点就是纯对话回退。

`point_id` 是 opaque 值。当前实现可以把它映射到线性 `seq`；未来如果轨迹升级成树，它可以映射到树节点 id。客户端始终只做三件事：列点、展示点、把选中的 id 原样送回。

## 四、存储里的形状

回退本身也是一条事实：

```rust
HistoryEvent::ConversationRewound {
    target_seq,
    snapshot_point,
    reason,
}
```

`target_seq` 是当前线性日志里的边界；`snapshot_point` 记录这次一起恢复的编辑快照；`reason` 留给展示和审计。

物理行与有效视图的关系如下：

```mermaid
flowchart TB
    a["seq 2: 用户 A"] --> b["seq 3: 助手 B"]
    c["seq 4: 用户 C"] --> d["seq 5: 助手 D"]
    a --> b
    b --> c
    c --> d
    r["seq 6: Rewound(target=2)"] --> n["seq 7: 系统消息"] --> next["seq 8: 用户新输入"]

    physical["物理日志"] --> a
    physical --> b
    physical --> c
    physical --> d
    physical --> r
    physical --> n
    physical --> next

    effective["当前有效历史"] --> a
    effective --> r
    effective --> n
    effective --> next
```

重放规则很直接：按物理 `seq` 扫描事件，遇到 `Rewound` 时把已重放出的消息视图替换为“截至目标边界”的视图，然后继续应用后续事件。压缩和清空也在这条重放链上生效。

展示、搜索和模型上下文都基于当前有效历史。已经遮蔽的消息仍在物理日志里，但不会出现在当前对话、搜索结果或回退点列表里，也不能再次作为回退目标复活。历史审计需要物理日志时仍可直接查表。

## 五、文件回退与对话回退的配合

文件状态不在对话日志里复制一份。每轮编辑的原文由 `SnapshotStore` 保存，日志里的 `Rewound` 只记录这次使用了哪个快照点。

恢复文件前，内核先把待恢复文件的当前状态另存为一个新快照。因此这次回退自身也可以再撤销；用户尝试另一个方向时不会丢掉刚才的实际状态。

文件与日志的交界由恢复意向文件兜底。内核先写入 `restore-intent.json`，再恢复文件；`Rewound` 边界和后续系统消息在同一个 SQLite 事务里提交。提交成功后删除意向文件；如果中途崩溃，下次打开会话时先检查该意向对应的边界是否已经落账：已提交就重新应用目标快照，未提交就恢复撤销点。

恢复完成后，Session 追加一条系统消息。模型下一轮会知道对话和工作区都被拨回过，不会继续引用已被放弃的修改结论。

会话配置保持当前值。用户中途切换模型、温度或工具白名单后回退对话，不会悄悄把设置也变回旧值；设置是当前工作环境，随着下一次消息继续生效。

## 六、客户端接口

```text
session.rewind_points(session_id)
```

返回当前可选择的点：

```json
{
  "points": [
    {
      "id": "opaque-id",
      "kind": "user_message",
      "created_at": "2026-10-30T10:30:00Z",
      "label": "用户：帮我修失败的主干测试",
      "snapshot_point": "snapshot-id",
      "files": ["D:/repo/src/main.rs"]
    }
  ]
}
```

```text
session.rewind_conversation(session_id, point_id, reason)
```

客户端只传 `point_id`。是否恢复文件、恢复哪个快照，由内核根据点上的绑定关系决定，避免客户端挑选一个与对话边界不一致的快照。

`session.snapshots` 和 `session.rewind` 仍保留文件快照的独立读面，适合工具层调试和兼容旧入口。日常用户入口是统一回退点。

## 七、扩展点

这套接口留给后续三个变化：

1. `point_id` 换成树节点 id，客户端协议保持不变。
2. `Rewound` 上的恢复 artifact 可以从编辑快照扩展为工作区锚点。
3. 回退点列表可以增加更多边界类型，例如任务落定或压缩完成。

这些扩展都不改变用户模型：先列点，选点，内核校验并重建当前世界。
