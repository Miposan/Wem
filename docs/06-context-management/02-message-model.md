# 消息模型

进程重启后要恢复对话，压缩要重拼上下文，客户端要一条条渲染，这几件事读的都是同一份数据。Wem 把它收成一种结构：`Message`。清空、回退和运行结束另存为辅助历史索引，不是内容消息。

## 一条 Message

一条消息由四样东西组成：

```rust
pub struct Message {
    pub sender: MessageSender,
    pub kind: MessageKind,
    pub content: Vec<ContentBlock>,
    pub created_at_ms: i64,
}
```

`sender` 回答“谁发的”。它是开放字符串，App、工具、子 Agent 和插件可以定义自己的命名空间。`kind` 回答“这条消息在上下文里是什么”，它保持封闭，因为 Provider 投影和恢复逻辑只理解有限几种语义。`User`、`Assistant` 和 `ToolResult` 是模型与工具之间的问答；`SubAgent` 是子 Agent 交回的汇报，`Notice` 是运行时注入的提醒，这两类进对话流给用户看；`Environment`、`Hook` 和 `Compact` 只在装配和恢复时使用。

```rust
pub enum MessageKind {
    User,
    Assistant,
    ToolResult,
    Environment,
    Hook,
    Compact,
    SubAgent,
    Notice,
}
```

`created_at_ms` 是 UTC Unix 毫秒。时间属于消息本身，不依赖数据库行；消息进了内存视图、输入队列或 App 通道，仍然可以按它排序和筛选。

## 内容块

```rust
pub enum ContentBlock {
    Text {
        text: String,
    },
    Thinking {
        text: String,
        signature: Option<String>,
    },
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    ToolResult {
        tool_use_id: String,
        content: Vec<ContentBlock>,
        is_error: bool,
        artifact: Option<ToolArtifactRef>,
    },
    Image {
        path: String,
    },
}
```

一条消息可以混合多种块。模型的一次回复通常是“思考 + 正文 + 若干工具调用”；同一轮的工具结果合并进一条 `ToolResult` 消息。

消息是持久事实的最小单位，压缩时还会把它们派生成更大的原子工作单元（`ContextUnit`）。包含 `ToolUse` 的 assistant 消息与其 `ToolResult` 收在同一个单元里，上下文折叠不会把这对消息拆到摘要区和热尾部两侧。

`ToolArtifactRef` 记录完整结果的落盘路径和原始字节数。它属于结果事实，不混进预览文本；模型投影时转成一行可读路径，界面可以直接显示，也可以用它打开文件。这样后续裁剪不会把全文入口从字符串尾部截掉。

## 进入模型前的上下文

历史记录中的 `Message` 不会直接成为完整请求。每个 Step 先组成有序的 `ModelContext`：

```mermaid
flowchart TB
    ctx["ModelContext.entries"]
    ctx --> env["Environment"]
    ctx --> msg["Message"]
    env --> system["System"]
    env --> tools["ToolSet"]
    env --> runtime["Runtime"]
    env --> hook["Hook"]
    msg --> user["User"]
    msg --> assistant["Assistant"]
    msg --> tool["ToolResult"]
```

`ContextType::Environment` 包含 System、ToolSet、Runtime 和 Hook；`ContextType::Message` 只包含对话消息。这个分类由 `ContextEntry` 的变体决定，不额外存一份类型字段。

`MessageKind::Environment` 和 `MessageKind::Hook` 是装配过程中的来源标记。Composer 分别把它们转成 `ContextEntry::Runtime` 与 `ContextEntry::Hook`；环境更新不写历史。普通用户、助手和工具结果留在 `ContextEntry::Message`。

工具定义以 `ToolSet` 整体进入环境，不在事件流中展开成普通消息。每一步都从当前 AppRegistry 重新解析工具集，所以运行期安装、刷新或卸载工具从下一步生效。

`ProviderMessage` 只存在于 Provider 边界：

```rust
pub struct ProviderMessage {
    pub role: Role,
    pub content: Vec<ContentBlock>,
}
```

投影规则固定：

| `MessageKind` | Provider role |
|---|---|
| `assistant` | `assistant` |
| 其余上下文消息 | `user` |

System 与 ToolSet 不参与这条消息投影。Provider 的 system 字段由 `System` 和首次 `Runtime` 组成，工具声明从 `ToolSet` 取得，其余 `Message`、`Hook` 和后续 `Runtime` 按 `ModelContext.entries` 的顺序投影。

## 历史操作

清空、回退和运行结束保存在辅助历史索引中，不属于 `MessageKind`：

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

`Compact` 的摘要本身仍是一条 `Message`；边界（`replaced_through_seq`，取代到哪一条为止）属于 `HistoryAction`。Message 列表保存内容，历史操作只改变读取这份列表的方式。这组类型定义在 `wem-rs/crates/wem-core/src/agent/sessions/history.rs`。

## 发送者扩展

标准发送者：

```text
user
assistant
system
tool
environment
hook
```

扩展发送者使用带前缀的 id：

```text
app:shell
tool:mcp/github
agent:sub-123
plugin:review
```

Provider 不读取 `sender` 决定角色，只看 `kind`。这样工具和 App 可以增加发送者，不会破坏 Anthropic、Chat 和 Responses 的消息约束；客户端仍可以根据 `sender` 分类显示、筛选和统计。
