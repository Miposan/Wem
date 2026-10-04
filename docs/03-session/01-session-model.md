# 03 · session：人和 agent 讨论的容器

## 会话是什么

会话（session）是**人与 agent 对话的容器**，绑定一个工作目录（workspace）：绑了目录的会话属于那个项目，workspace 为空的会话不属于任何项目，给全局助手用。

容器里装着这段对话的一切：谁参与（成员）、说过什么（历史消息流）、跑过什么（后台任务）、改过哪些文件（快照）。容器自己只是这些东西的**归属**。

```
Session（绑定 workspace）
 ├─ 成员：user（你）、main（主 agent）、main 派出去的子 agent
 ├─ 历史消息流（append-only，全员共写）
 └─ 其他按会话组织的登记：后台任务、文件快照
```

所以它的职责只有四条：

1. **身份**——一个 id，一个工作目录；能指着它说「就是这一段」，并决定它出现在哪个项目下。
2. **生死**——从建出来（首条消息落盘）到销毁；中间可以卸载出内存，之后再原样装回来。销毁是最重的一条：名下的登记行清空，名下还在跑的实体终止。
3. **归属**——作为「按会话组织」的那批状态的归属键；同一个会话里有哪些成员、在跑什么，只有一个答案，就在它名下。
4. **访问界面**——以会话为范围的操作统一从这里进（开一轮、插一句、审批、看名单、控制任务），但它是门面：进门之后干活的是执行器或某个域的服务，它自己不做。

反过来，下面这些不是它的职责：讨论的内容（在历史消息流里，会话只是它的归属键）、一个 agent 怎么跑（那是执行器 `AgentRuntime`）、一次性操作的实现（列文件、检索历史、快照回退各自归域）、装配源与执行侧的行为参数。

一句判据：**会话管「哪些东西以它为归属、它什么时候出生和消失、以它为范围的操作从哪进」，不管「这些操作具体怎么做」。**

代码、协议、表名、RPC 里一律用 session 这个词（`Session` / `sessions` / `session_messages` / `sessions.*` / `session.*`）。

## Session 这个对象

一个会话在内存里就是一个 `Session`（`agent/sessions/session.rs`）：

```rust
pub struct Session {
    /// 会话 id（与 SessionManager 的 map key 同值）
    pub id: String,
    /// 工作空间归属；None = 全局助手会话，不进项目列表
    pub workspace: Option<String>,
    /// 成员登记表：本会话全部 agent 平铺（key = agent id；主 agent 恒为 "main"，
    /// 构造时插入、永不删除——表非空不变量由它保证）
    pub(crate) agents: Arc<DashMap<String, AgentEntry>>,
    /// 会话级生命周期令牌：destroy 时取消，本会话全部 agent（含子 agent）
    /// 的后台维护任务都挂它
    pub session_cancel: CancellationToken,
    /// 本会话的事件广播通道（客户端订阅的就是它）
    event_tx: broadcast::Sender<AgentEvent>,
    /// 装配时注入的外部资源，之后不再回调 SessionManager
    pub(crate) exec: ExecContext,
    /// 连续唤醒预算：空闲会话被任务通知反复唤醒的次数上限，用户输入时重置
    wake_budget: AtomicUsize,
}
```

三条设计上的取舍：

**一、外部资源一律注入，Session 自己不造。** 数据库、模型路由、工具表、hooks、全局统计、子 agent 池上限、全局事件通道、工具回调面，全装在 `ExecContext` 里，建会话时一次传进来。这样测试可以传内存库和假模型，会话代码一行不用改。

```rust
pub struct ExecContext {
    /// 持久化句柄（事件写入的唯一路径；None = 纯内存场景，事件丢弃）
    pub db: Option<Db>,
    /// 模型路由（热重载原地换内容）
    pub registry: Arc<RwLock<ModelRegistry>>,
    /// 工具注册表
    pub tools: Arc<ToolRegistry>,
    /// 生命周期 hooks（热重载原地换内容）
    pub hooks: Arc<RwLock<HookEngine>>,
    /// 全局统计（跨会话累计）
    pub stats: Arc<AgentStats>,
    /// 上下文策略的全局默认（每个 agent 可以各自覆盖）
    pub global_policy: ContextPolicy,
    /// 子 agent 池上限、空闲休眠阈值（热重载共享）
    pub max_sub_agents: Arc<RwLock<usize>>,
    pub idle_timeout_secs: Arc<RwLock<u64>>,
    /// 全局事件汇聚通道：各 agent 的事件带 session_id 与 agent_id 转进来，
    /// daemon 每条连接一个转发任务订阅它
    pub all_events_tx: broadcast::Sender<(String, Option<String>, AgentEvent)>,
    /// 工具回调面（按 session_id 路由到会话）
    pub control: Arc<dyn AgentControl>,
}
```

**二、取消令牌挂在会话上，不挂在 agent 上。** 销毁会话要一次取消本会话所有人（含子 agent）的后台任务；令牌若挂在 `AgentRuntime` 上，每个 agent 各有一个，destroy 只能取消到主 agent 的那一个。

**三、成员表用 `Arc<DashMap>` 共享句柄。** 观察器（watchers）和控制面（control）要并发读写成员表，所以它和 `Session` 同寿命、独立加锁，不和整个会话抢一把锁。

## 成员与状态

成员表里每一行是一个 `AgentEntry`：

```rust
pub(crate) struct AgentEntry {
    /// 这个 agent 的运行体；休眠时为 None（运行体已销毁，唤醒时从历史消息流重放重建），
    /// 主 agent 恒有
    pub runtime: Option<Arc<Mutex<AgentRuntime>>>,
    /// 派发时给的名字，用来寻址；主 agent 恒空
    pub name: String,
    /// 一句话摘要（执行单元条与列表展示用）
    pub summary: String,
    /// 收尾守卫标记：正常跑完时仍是 Running，等收尾闭包处理；
    /// 被取消或中止时提前改掉，收尾闭包见非 Running 就跳过
    pub status: AgentState,
    /// 最近活跃时刻（判空闲休眠用）
    pub last_active: Instant,
}
```

规则：

- **主 agent 恒在**，一个会话一个。它的配置存在会话行上——恢复时读到它，工作目录和主 agent 配置就都拿全了；改配置直接更新那一行。
- **子 agent 由主 agent 派生**（派发或 fork），不能再往下派，防止一层层无限炸开。它们另有一份 `agents` 表登记，用来枚举和重启恢复（重启后还标着 running 的行改成 interrupted）。
- `AgentEntry.status` 和 `runtime` 内部的状态机是两个东西：一个是外部干预标记（谁在收尾），一个是执行状态机（跑到哪一步）。同一个 agent 两处都有状态，别混。

成员表里每一项指向的那个运行体是 `AgentRuntime`。按职责分，它管的是**这一个 agent 现在怎么跑**：这个 agent 的配置、权限引擎、上下文管理器（发给模型的上下文由它组装）、当前状态（Idle / Running / WaitingApproval / Hibernated / Completed / Error）、待审批的调用、排队的输入，以及「这一轮」的取消令牌。会话级的 `session_cancel` 会传它一份，好让后台维护任务挂上去。

一句话分工：**Session 管「这个会话里有哪些 agent、会话活多久」，AgentRuntime 管「这一个 agent 现在怎么跑」。** 两者分开的另一个原因在休眠：子 agent 空闲时整个运行体销毁以省内存，会话还在；如果两者是一体的，就没法只销毁其中一个成员。

## Session 提供的操作

对外的 RPC 落在 `Session` 的方法上，按用途分五类：

| 类别     | 方法                                                                                                                                                                                   |
| -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 推进讨论 | `start_chat`、`inject_and_start`、`dequeue_input`、`abort`、`force_compact`、`clear_conversation`                                                                          |
| 人机交互 | `resolve_permission`、`resolve_question`                                                                                                                                           |
| 管成员   | `spawn_sub_agent`、`fork_current`、`send_to_sub_agent`、`sub_send_to_main`、`complete_sub_agent`、`cancel_sub_agent`、`release_sub_agent`、`hibernate_idle_sub_agents` |
| 看状态   | `messages`、`roster`、`config`、`list_permissions`、`list_snapshots`、`search_history`、`list_files`、`read_task_output`                                               |
| 改设置   | `set_model`、`set_thinking`、`update_user_context`                                                                                                                               |
| 回退     | `rewind_to_snapshot`、`terminate_task`                                                                                                                                             |

## SessionManager：会话的目录

```rust
pub struct SessionManager {
    /// 全部活跃会话（与 SessionControl / watchers 共享句柄）
    sessions: Arc<DashMap<String, Arc<Session>>>,
    /// 装配源：create/load 时注入 Session，也是全局操作的数据面
    exec: ExecContext,
}
```

它不跑对话，只负责四件事：建（create）、装（load，惰性）、卸（冷却时移出内存）、销毁（destroy）。所有会话上的操作都由它转发到对应的 `Session`。

## 什么落盘、什么只在内存

会话在盘上分三处：这段对话本身、它的设置与索引、运行期的事。

| 盘上 | 装什么 |
|------|--------|
| `session_messages` | **这段对话本身**：一条条消息。唯一真相，其余都是它的投影 |
| `sessions` | 设置（工作目录、主 agent 配置）加派生字段（标题、计数、时间） |
| 后台单元登记 | 会话名下跑过的命令与子 agent；进程死了就作废，重启后重来 |

`seq` 在会话内单调递增。一个 daemon 只有一个写者，所以**顺序就是因果**，不需要额外的因果链。

### 流里有什么

只有消息。压缩和清空也是消息的一种形态——一条消息，另外带一句「遮蔽到哪」：压缩带摘要，清空没有。

**谁产生的只记一处**：消息的 `actor` 列，取值是 `user`、某个 agent 的 id 或系统。子 agent 的消息落在自己的流里（键 = agent_id），主 agent 派生时只取自己这条流。

用户中途插话走投递档位（steer / followUp），不是流里的字段：steer 在下一个 step 边界并入当前轮。

## 一个会话从生到死

| 阶段 | 发生什么 |
| ---- | -------- |
| 创建 | 只在内存里建，不落盘；**首条用户消息才落盘** |
| 活跃 | 常驻内存；消息逐条追加，每轮 loop 结束批量写盘 |
| 冷却 | 没有活跃 loop 且空闲超时的会话从内存卸载 |
| 恢复 | 惰性装载：读历史消息流 → 派生成消息 → 驻留内存 |
| 压缩 | 追加一条带遮蔽范围的摘要消息；**原始消息永不改写**，可回看 |
| 崩溃 | 装载时看末尾：停在有调用没结果、有提问没回复的地方，标成中断 |
| 删除 | 删事件和索引行 |

### 消息怎么从流里派生

`derive_messages` 把历史消息流折成消息窗口：遇到带遮蔽范围的消息就跳过被它遮蔽的那段 seq、把它自己（摘要）放在头部，最后输出 `Vec<Message>`。

这里有一条必须守的约束：**折叠只能落在 tool_use 与 tool_result 配对完整的边界上**（Anthropic 接口的要求）。

派生结果缓存在运行期的 `Session` 和 `SessionManager` 里，跟着会话的冷热走：会话热就一直留着，冷了跟着卸载。

## 它在整条链路上的位置

```
材料层   session_messages（历史）+ knowledge（记忆）+ 规则（权限、预算、白名单）
组装层   ContextManager：按 agent 视角从材料里派生 + 注入环境（git、IDE），做预算仲裁
执行层   AgentRuntime：拿着组装好的上下文跑循环
```

会话是材料层：它负责把这段对话如实记下来，不参与上下文怎么组装、循环怎么跑。组装器的入口是 `derive_messages(session_id, agent 视角)`。

## 会话绑在哪个目录

会话按 workspace 分组，`sessions.list` 支持按 workspace 过滤，`projects.list` 把项目聚合出来（每个项目有多少会话、最近活跃时间）。目录在进库之前先过一遍 `normalize_workspace` 归一（canonicalize，再去掉 Windows 的 verbatim 前缀），保证同一个目录的不同写法归到同一个字符串。这些函数和工作区的形状（`WorkspaceInfo`）都在协议层，三个端共用。

## 与实现的差异

设计先行、代码随后，这一节记两者当前的距离。

**已落地**：会话生命周期（惰性物化、冷启动、惰性恢复）、单主 agent 的行为路径、子 agent 池（派发 / fork / 发消息 / 释放，待机与休眠唤醒）、投递入口与排队、项目锚定。

**未落地**：本文的落盘模型（流里只装消息）——现有实现把轮次配置、任务登记、排队账也记进了同一条流（表名仍是 session_events），要按 [02-persistence.md](02-persistence.md) 收拢；崩溃中断的装载推断还没写；空闲会话的 LRU 卸载。

---

**上一篇** [02-protocol/01-protocol.md](../02-protocol/01-protocol.md) 讲了协议层放什么；这一篇讲会话本身怎么存、怎么活着。**下一篇** [02-persistence.md](02-persistence.md)——这段对话怎么落到盘上。再往后 [message-model.md](message-model.md)，看内容以什么单位送给模型。
