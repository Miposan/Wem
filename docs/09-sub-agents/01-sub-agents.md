# 子 Agent

主 Agent 在一条对话里干活时，可能需要同时推进另一件事：查一组依赖、读长文档、验证一个猜测，或者把当前未完成的执行转到后台。子 Agent 就是为这些场景准备的执行者。

分工作主从：主 Agent 负责交互、流转、路由，子 Agent 完成分任务并汇报。子 Agent 不走工具 App 目录，也不在 `TaskRegistry` 里（那张表管的是后台命令），而是会话域的一等对象：有自己的身份、上下文、事件流和生命周期。

```mermaid
flowchart TB
    main["主 AgentRuntime"] --> spawn["spawn_agent / fork_current"]
    spawn --> entry["AgentEntry<br/>成员身份"]
    entry --> runtime["Sub AgentRuntime<br/>可选运行时"]
    entry --> log["AgentMessageLog<br/>key = agent_id"]

    runtime --> loop["AgentLoop"]
    loop --> log
    runtime --> main2["send_to_main<br/>汇报或提问"]
```

## 一、对象拆分

一个子 Agent 由四份东西组成。

| 对象                | 回答什么                           | 存在哪                            |
| ------------------- | ---------------------------------- | --------------------------------- |
| AgentEntry          | 身份、父级、名字、生命周期         | Session 成员表 + `agents` 表    |
| AgentRuntime        | 当前活体和运行状态                 | 内存；休眠时为空                  |
| AgentMessageLog       | 它的对话记录                       | `agent_messages`，键为 agent id |
| AgentConfig         | 当前模型、工具策略和提示词配置     | `agents.config`                  |

这样拆分的直接原因是：身份和事实要长期存在，运行现场只需要活着时存在。休眠销毁 `AgentRuntime`，不丢历史；再次派发时从事件流重建运行时。

## 二、生命周期

```mermaid
stateDiagram-v2
    [*] --> Active : spawn_agent / fork_current
    Active --> Idle : 一轮完成
    Idle --> Active : 派发
    Idle --> Hibernated : 空闲超时
    Hibernated --> Active : 唤醒并派发
    Active --> Released : release_agent / 会话销毁
    Idle --> Released : release_agent / 会话销毁
    Hibernated --> Released : release_agent / 会话销毁
```

状态含义：

| 状态       | 含义                 | AgentRuntime |
| ---------- | -------------------- | ------------ |
| Active     | 正在执行一轮         | 在内存       |
| Idle       | 一轮完成，可继续派发 | 在内存       |
| Hibernated | 空闲过久，换出运行时 | 为空         |
| Released   | 活跃成员身份删除，日志归档 | 为空 |

成员状态和运行状态是两个层次。成员在会话里的生命周期是 `AgentMembershipState`（active / idle / hibernated），落库的 `agents.status` 另有 `interrupted`、`released` 两个终态；一轮执行的进度是 `AgentRunState`（idle / running / waiting_for_user / settled / error）。

配置默认值：

```text
max_sub_agents = 10
idle_timeout_secs = 300
```

两个默认值定义在 `agent/sessions/manager.rs` 的 `SessionManagerConfig`。

池上限统计 Active、Idle 和 Hibernated。到达上限时，主 Agent 需要释放一个成员，或自己执行当前工作。

## 三、两种出生方式

### spawn_agent：另起一个任务

```text
spawn_agent(task, tools?, name?)
  → 分配 agent id
  → 创建 Sub AgentRuntime
  → 初始上下文 = 任务指令
  → 写成员表
  → 启动 AgentLoop
  → 返回 agent_id
```

任务描述是子 Agent 的唯一初始输入。它必须写清目标、边界和期望产出，否则子 Agent 只能猜。

`tools` 缺省继承主 Agent 的候选工具，再应用子 Agent 角色过滤。显式列表只能缩窄主 Agent 已有范围，不能扩展权限。

### fork_current：当前执行让位

```text
fork_current()
  → 克隆主 Agent 当前安全上下文
  → 原 main 变成后台子 Agent
  → 前台 main 回到空闲
  → 用户继续输入
```

spawn 是「另起一条线」，fork 是「这条线转后台，前台腾出来」，用户看到的仍是同一条会话。fork 存在的理由是响应的优先级：用户追问时不必等当前任务跑完，前台腾出来先答用户，原来的执行转到后台继续推进。

fork 发生在工具执行期间时，当前上下文可能包含尚未拿到结果的工具调用。导出 checkpoint 前会先执行与模型出口相同的工具配对修复（`agent/context/validate.rs` 的清洗顺序），移除未闭合调用和修复后变空的消息，再交给子 Agent。

## 四、控制协议

子 Agent 控制动作由会话运行时注入，不属于工具 App 目录：

```text
主 Agent：
  spawn_agent
  fork_current
  send_to_sub_agent
  release_agent
  agent_list

子 Agent：
  send_to_main
```

这些动作必须以 tool call 形式发给模型，因为模型接口只有这个调用面；实现上它们是 `Runtime` 协议操作，不随 BuiltIn / MCP / Plugin 安装或卸载。

工具面规则：

```text
主 Agent 看不到 send_to_main
子 Agent 看不到 spawn_agent / fork_current / release_agent / agent_list
子 Agent 看不到 send_to_sub_agent
子 Agent 看不到 ask_user
```

两张名单对应 `agent/tools/tool_surface.rs` 的 `MAIN_AGENT_EXCLUDED_TOOLS` 与 `SUB_AGENT_EXCLUDED_TOOLS`：白名单能裁掉能力工具，但裁不掉 `send_to_main`，否则子 Agent 跑完交不回结果。

子 Agent 需要用户决策时，通过 `send_to_main` 交给主 Agent，由主 Agent 决定是否提问。

## 五、通信

主 Agent 到子 Agent、子 Agent 到主 Agent 都是单向消息，不支持子 Agent 之间直接通信。

```mermaid
flowchart LR
    main["主 Agent"] -->|"send_to_sub_agent"| queue1["子 Agent 待投递队列"]
    sub["子 Agent"] -->|"send_to_main"| queue2["主 Agent 待投递队列"]
    queue1 --> subloop["子 Agent 下一个 Step"]
    queue2 --> mainloop["主 Agent 下一个 Step"]
```

消息不中断当前 Step。接收方在下一个决策边界读到它，避免拆散 `tool_use` 和 `tool_result` 配对。投递模式由发送方选（`wem-protocol` 的 `DeliveryMode`）：`Steer` 让接收方在下一个 Step 就看到，用于即时纠正；`FollowUp` 排到下一个 loop，缺省用它。

`send_to_main(message)` 是子 Agent 到主 Agent 的正式消息通道，不等待回复。提问、阶段汇报和结果报告都走同一个入口；结果报告必须把完整内容放在 `message` 中，系统原样投递，不额外生成「完成通知」。子 Agent 正常结束前必须调用过 `send_to_main`，否则运行循环会要求它补发。若它在等主 Agent 回答，可以在发完消息后结束当前轮，主 Agent 处理后再通过 `send_to_sub_agent` 唤醒它。

主 Agent 给子 Agent 发消息时，目标状态透明分流：

```text
Running / WaitingForUser：追加指令
Idle：派发并启动
Hibernated：从事件流重建 Runtime，再派发
```

## 六、上下文与历史

子 Agent 有自己的消息窗口和事件流。主对话只看到通过 `send_to_main` 交回的完整报告，不直接展开子 Agent 的完整执行过程。

子 Agent 的上下文额度由 `sub_agent_max_tokens` 单独控制，并始终受当前模型窗口约束。`spawn` 创建的子 Agent 从任务消息开始；`fork` 继承主 Agent 的安全上下文快照，如果快照已经超过子 Agent 额度，第一次组装会按 hard 阈值执行压缩，而不是退回主 Agent 的更大额度。

```text
主 Agent 事件流：
  用户输入
  主 Agent 回复
  子 Agent 完整报告

子 Agent 事件流：
  任务指令
  每一轮模型回复
  每一次工具调用和结果
  生命周期事实
```

想看完整过程时，用 `agent.history` 读取子 Agent 的消息记录（`agent/sessions/session/roster.rs` 的 `agent_history`）。观察视图可以实时订阅子 Agent 事件，主对话窗口不被长过程占满。

## 七、观察与停止

`Session::roster()` 把子 Agent、后台命令和主 Agent 聚合成当前执行单元列表。客户端的执行单元条据此渲染。

统一控制入口：

```text
spawn_agent      派发新子 Agent（返回 id 与名字）
send_to_sub_agent 续聊：给运行中/待机的子 Agent 发新指令
release_agent    释放池位并移出活跃成员表
```

`task_list` / `task_output` / `task_terminate` 只服务 shell 域（后台命令），不列子 Agent（`agent/sessions/agent_tools.rs` 的模块说明）。子 Agent 是对话伙伴：发现用 `agent_list`，续聊用 `send_to_sub_agent`，释放用 `release_agent`，正式结果由 `send_to_main` 交回。

`send_to_sub_agent` 只把新指令送进它的队列，不打断当前执行；`release_agent` 才释放池位并移出活跃成员表。释放后的日志仍可通过归档登记读取。

## 八、持久化与恢复

落盘位置：

```text
agents              成员登记与归档索引
agents.config       子 Agent 当前配置
agent_messages    子 Agent 对话记录
TaskRegistry        内存控制面，不单独落库
```

daemon 重启时：

```text
running 子 Agent → interrupted
休眠子 Agent → 随会话装载回到 Hibernated
runtime → 不重建
```

下次派发时读取子 Agent 事件流，重建上下文和运行时。恢复的是身份与事实，不假装原执行现场仍在内存。

Session 销毁时取消子 Agent、清理成员登记和任务登记，并删除会话数据目录。

## 九、当前边界

已实施：

```text
主/子同型 AgentRuntime
一层子 Agent 池
spawn / fork / release
单向通信
Idle / Hibernated / 唤醒
独立事件流
agent_list 观察、release_agent 停止
roster 聚合
```

刻意不做：

```text
子 Agent 再派生子 Agent
子 Agent 之间直接通信
子 Agent 直接 ask_user
把子 Agent 归入工具 App
把子 Agent 完整上下文塞进主对话
```
