# 后台执行：子 agent 与 bash

> 状态：设计定稿并已实施（spawn 型全链路；fork 型待执行体切换重构）。
> 循环本体见 [02-Agent架构概览.md](02-Agent架构概览.md)，上下文见 [03-context-manager.md](03-context-manager.md)，落盘见 [04-persistence.md](04-persistence.md)。

## 一类位置，两类东西

会话名下的执行单元分两类，它们共享"后台"这个位置与回流机制，但概念上解耦——不共表、不共享身份体系：

|                | 子 agent                                       | 后台 bash                          |
| -------------- | ---------------------------------------------- | ---------------------------------- |
| 本质           | 智能执行体（AgentRuntime，kind=Sub）           | 哑进程（exec 域的进程条目）        |
| 出生           | spawn_agent 派发 / fork_current 转后台         | shell_exec(run_in_background)      |
| 上下文         | 任务指令（派发）或主 agent 快照（fork）        | 无                                 |
| 能力           | 默认继承主 agent 工具集（排除派发类），可配置  | 发起时的一次审批                   |
| 产出           | 结果交回主 agent                               | 输出落文件                         |
| 登记           | agents 表                                      | background_tasks 表                |
| 存档           | agent_events 表（执行全程）                    | 无——哑进程没有事件                 |
| 观察           | 实时广播（自己的通道）+ 存档                   | 输出文件                           |
| 回流           | 落定通知进主 agent 上下文                      | 完成通知进主 agent 上下文          |

bash 的链路已经通了（见 02「后台任务」节）：spawn → 登记 → 完成 → 通知 → 前台新 loop 消化。本文往下讲子 agent，末尾补 bash 需要跟进的两处。

## 子 agent 是什么

一个 AgentRuntime，`kind = Sub`，`parent` 记住启动它的 agent。派发即生，干完交回结果即销毁。与之相对，主 agent（`kind = Main`）常驻会话。

会话的名下构成：

```
Session
├─ 主 agent（Main，常驻）—— 唯一接收用户输入、唯一能派发
├─ 子 agent × N（Sub，干完即销毁）
└─ 后台 bash × M
```

主 agent 对子 agent 有绝对控制权：查看状态、终止、通信。依据是 `parent` 指向——子 agent 的回答对象是它的启动者。

## 两种出生

### 派发：spawn_agent

主 agent 交办一件新任务。

```
spawn_agent(task, tools?)
  → 建 Sub 的 AgentRuntime（id 分配、parent=主 agent、config 继承主、工具集按参数）
  → 建 Sub 的 ContextManager，初始上下文 = 一条任务指令
  → 注册到 Session 的编队表 + agents 表登记
  → spawn AgentLoop（输出端 = 存档，事件走自己的通道）
  → 立即返回 { agent_id, status: running }   ← 异步，主 agent 继续干别的
```

子 agent 的 system prompt 是专用的：写明它是被派出去执行任务的、产出要交回启动者、不复述给用户。环境与工具说明部分复用主 agent 的模板。

### fork：fork_current

主 agent 手头的活太长，让出前台。

```
fork_current()
  → 建 Sub 的 AgentRuntime（parent=主 agent）
  → Sub 的 ContextManager 用主 agent 当前上下文快照初始化
  → 当前 AgentLoop 转去服务这个 Sub：runtime / context_manager 切换，
    输出端从 Session 切到 Task（不广播 + 落存档）
  → 主 agent 状态回 Idle，前台空出来接新输入
```

和派发的区别只有两点，都在出生处：上下文来自快照而非任务指令、工具集不变（它就是主 agent 原本在干的事）。转过去之后，两者的运行形态完全相同。

fork 由主 agent 自己触发（它是工具），不需要外部决定器——之前设想的"决定器"退化为 prompt 层面的引导。

### 执行过程去哪

子 agent 的事件**不混进主对话流**，但也不是看不见：

| | 落盘 | 广播 |
|---|---|---|
| 主 agent | session_events（会话叙事） | session 通道，UI 默认显示 |
| 子 agent | agent_events（存档） | 自己的通道，UI 按需订阅展开 |

用户回看会话看到的是主线对话（用户说了什么、主 agent 做了什么、子 agent 交回了什么），要看某个子 agent 干了什么就点开它——实时看或事后看存档。

## 工具面

五个工具（fork_current 随执行体切换落地），分四组：

| 工具 | 作用 | 归属 |
|---|---|---|
| `spawn_agent(task, tools?)` | 派发新任务；`tools` 缺省继承主 agent（排除派发类） | 启动 |
| `list_agents()` | 列出名下子 agent，含历史（id / 状态 / 摘要；查表 + 内存合并） | 查看 |
| `agent_log(id)` | 读某个子 agent 的存档（尾部） | 查看 |
| `cancel_agent(id)` | 终止 | 控制 |
| `send_to_agent(target, msg)` | **双向**：主 → 子（追加指令）；子 → 主（target="main"：询问或通告结束） | 通信 |

限制一条，可配：

- **并发上限**（默认 4，wem.json [agent].max_sub_agents）：到顶时 `spawn_agent` 返回错误，主 agent 据此收敛——等待、自己干、或终止某个

派发类工具（`spawn_agent` / `fork_current`）不给子 agent——树状不生图（显式指定工具集也剔除，不受 override 影响）。

## 通信

send_to_agent 一个工具双向用：主 → 子追加指令；子 → 主（target="main"）询问或通告任务结束。消息**不打断执行**：接收方在下一个决策边界读到，与用户输入的 steer 语义一致。无轮次上限。

```
主 agent ──send_to_agent(sub-id, msg)──▶ 子 agent 的上下文 ──▶ 它的下一个 step 边界并入
子 agent ──send_to_agent("main", msg)──▶ 主 agent 的上下文 ──▶ 注入并按需起新 loop
```

## 通知与回流

子 agent 落定时：

1. 存档收尾（agent_events 写终止标记）
2. 注册表条目保留并标记状态（对齐 bash 的已完成保留策略，超出淘汰）
3. 完成通知进主 agent 上下文：**结果摘要 + agent_id**（细节用 `agent_log(id)` 读）
4. 主 agent 起新 loop 消化通知，据此决策

通知走 ContextManager 的组装关口（与所有输入同路），不掉队、可重放。

`MessageSource` 相应加两个值：

| 值 | 覆盖 |
|---|---|
| `SubAgent` | 子 agent 的汇报与落定通知 |
| `System` | 系统通知（bash 完成、维护提示） |

## 持久化

两张新表，与 background_tasks 解耦：

```sql
CREATE TABLE agents (            -- 子 agent 登记（枚举与重启恢复）
    id TEXT PRIMARY KEY,
    origin_session TEXT NOT NULL,
    parent TEXT NOT NULL,        -- 启动者 agent id
    summary TEXT NOT NULL,       -- 任务摘要（列表展示）
    status TEXT NOT NULL,        -- running / done / failed / cancelled / interrupted
    started_at TEXT NOT NULL,
    settled_at TEXT
);

CREATE TABLE agent_events (      -- 执行存档，与 session_events 同构
    agent_id TEXT NOT NULL, seq INTEGER NOT NULL,
    type TEXT NOT NULL, actor TEXT,
    data TEXT NOT NULL, created_at TEXT NOT NULL,
    PRIMARY KEY (agent_id, seq)
);
```

重启恢复与 bash 一致：残留 running → interrupted（执行随旧 daemon 已死）。

## 观察

Session 的编队表（`Session::roster()`）聚合三处：主 agent（内存）、子 agent（agents 表 + 运行期注册表）、bash（background_tasks 表）。UI 的会话全景视图据此渲染——用户从这里点进某个子 agent 看它的实时流或存档。

## 事件协议跟进

- `AgentEventNotification` 已带 agent_id（None = 主 agent；客户端按它过滤子 agent 的事件流）
- `SessionEvent::LoopStart/LoopEnd` 已带 agent_id
- `TaskForked/TaskSettled` 的 task_id 与 task_events 表：随 fork 实施时改 agent 侧命名

## 实施注记

已落地：spawn 型全链路（hub_sub.rs：出生 / 落定 / 注入 / 终止 / 双向通信）、五个工具（agent_ops.rs）、agents / agent_events 两表（agent_repo.rs）、AgentControl 回调面（hub 投影，依赖倒置）、子 agent 专用 prompt、并发上限配置（wem.json [agent].max_sub_agents，默认 4，启动即生效）、session_cancel 归位 Session、`inject_and_start` 统一注入口（bash 完成通知随之修正为 System 来源）。code-review 修复：存档键归正（AgentLoop 落流键 = agent_id）、取消不被落定覆盖（settle 守卫）、子 agent 审批可批准（resolve_permission 遍历注册表）、destroy 连带停子 loop + 删两表、send 的状态门（AgentState 非 Running 拒收，堵落定窗口丢消息）、tools_override 同样剔除派发类、list_agents 查表含历史。

待做：

- fork 的执行体切换：AgentLoop 的 runtime / context_manager 是构造时注入的不可变字段，转后台需要支持切换（或换成可切换的抽象）——`fork_current` 工具随此项落地
- 子 agent 的快照读取：fork 的 ContextManager 初始上下文来自主 agent 快照，跨流读取形态待定

## bash 跟进（已完成）

- 完成通知改走 `inject_and_start`（source=System），修正此前错标 User
- 与子 agent 共用「注入即回流」语义；SystemNotice 广播保留（UI 提示条）
