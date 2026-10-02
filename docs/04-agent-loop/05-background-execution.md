# 后台执行：子 agent 池与 bash

> 状态：子 agent 池（待机 / 休眠 / 释放 / fork）已实施。
> 读完这篇你能回答：**主 agent 之外，那些后台跑着的东西是怎么生出来的、怎么管、干完了怎么把结果交回来？**
> 循环本体见 [02-architecture.md](02-architecture.md)，上下文见 [03-context-manager.md](03-context-manager.md)，落盘见 [04-persistence.md](04-persistence.md)。

## 一类位置，两类东西

主 agent 在一个会话里干活，但它不是唯一在干活的。会话名下还挂着两类执行单元：一类是**子 agent**，另一类是**后台命令**（bash）。

它们共用一个位置——都叫「后台」，都走同一套回流机制（干完了通知主 agent），但概念上是解耦的两样东西：不共表、不共享身份体系。

|                | 子 agent                                       | 后台 bash                          |
| -------------- | ---------------------------------------------- | ---------------------------------- |
| 本质           | 智能执行体（AgentRuntime，kind=Sub）           | 哑进程（exec 域的进程条目）        |
| 出生           | spawn_agent 派发 / fork_current 克隆           | shell_exec(run_in_background)      |
| 上下文         | 任务指令（派发）或主 agent 快照（fork）        | 无                                 |
| 能力           | 默认继承主 agent 工具集（排除派发类），可配置  | 发起时的一次审批                   |
| 产出           | 结果交回主 agent                               | 输出落文件                         |
| 登记           | agents 表                                      | background_tasks 表                |
| 存档           | session_events 表（session_id = agent_id）     | 无——哑进程没有事件                 |
| 观察           | 实时广播（自己的通道）+ 存档                   | 输出文件                           |
| 回流           | 完成通知进主 agent 上下文                      | 完成通知进主 agent 上下文          |

bash 的链路已经通了（见 02「后台任务」节）：spawn → 登记 → 完成 → 通知 → 前台新 loop 消化。本文往下讲子 agent，末尾补 bash 需要跟进的两处。

## 子 agent 池

先说清楚子 agent 是什么：它是**持久的执行体**，不是干完即删的一次性任务。主 agent 名下是一个「子 agent 池」，池里的每个子 agent 有记忆（保留上下文），可以反复派活。

池子会在内存和事件流之间换入换出（待机 ↔ 休眠），而这对主 agent 完全透明——这就是操作系统的透明 swap：用的东西一直在手边，谁把它换出去了、什么时候换回来，调用方不用知道。

**三种状态**（`AgentState`）：

| 状态 | 含义 | 内存 |
|---|---|---|
| `Idle` | 待机，等派活 | 在内存 |
| `Running` | 干活 | 在内存 |
| `Hibernated` | 休眠，销毁 runtime（状态在事件流） | 换出 |

**生命周期**：

- 新建（spawn / fork）→ `Running`
- 干完一轮 → `Idle`（待机，不落定）
- 空闲超时（可配）→ `Hibernated`（销毁 runtime，释放内存；状态在事件流）
- 派活 → 目标 `Hibernated` 先从流重放再派（透明唤醒）
- 释放 → 完全删除，腾名额

**名额**：主 agent 名下的子 agent 总数（待机 + 运行 + 休眠都算）≤ `max_sub_agents`（默认 10，可配）。到顶时 spawn / fork 报错，主 agent 据此收敛——释放一个不再需要的，或自己干。鼓励主 agent 主动释放，把池当稀缺资源（prompt 引导 + list_agents 显示占用）。

主 agent 对子 agent 有绝对控制权：查看状态、派活、中止、释放、通信。依据是 `parent` 指向——子 agent 的回答对象是它的启动者。

## 两种出生

子 agent 有两条来路，区别只在出生那一刻：

### 派发：spawn_agent

主 agent 交办一件新任务。

```
spawn_agent(task, tools?, name?)
  → 建 Sub 的 AgentRuntime（id 分配、parent=主 agent、config 继承主、工具集按参数）
  → 建 Sub 的 ContextManager，初始上下文 = 一条任务指令
  → 注册到主 agent 的子 agent 注册表 + agents 表登记
  → spawn AgentLoop（输出端 = 存档，事件走自己的通道）
  → 立即返回 { agent_id, status: running }   ← 异步，主 agent 继续干别的
```

**命名**：`name` 是主 agent 派发时给的可读标签（2–6 词，如「文档审计」），本会话内唯一。它是**稳定身份**——与 `summary`（随产出变的动态摘要）分开：`summary` 出生时是任务头、子 agent 转待机时改写成结果尾部，会漂；`name` 出生后不变。名字用于展示（TUI 执行单元条、完成通知、`task_list`）与寻址（`send_to_agent` / `task_output` / `task_terminate` / `release_agent` 都接受 id 或名字，`id` 命中优先）。缺省无名时回退 `summary`，id 仍是 `sub-<uuid>`，退到幕后。

子 agent 的 system prompt 是专用的：写明它是被派出去执行任务的、产出要交回启动者、不复述给用户。环境与工具说明部分复用主 agent 的模板。

### fork：fork_current

另一种情况是主 agent 手头的活太长，想先让出前台。

```
fork_current()
  → 克隆主 agent 的 runtime（内存快照：保留 config、权限
     （含运行时 allow 规则）、上下文）
  → 改造身份：id 分配、parent=主 agent、kind=Sub；剔除派发工具
  → 注册 + 起子 loop（从快照继续）
  → 主 agent 取消当前 loop 回空闲，前台空出来接新输入
```

和派发的区别在出生处：上下文来自主 agent 快照而非任务指令、权限克隆而非新建、工具集是主 agent 原本的工具集（排除派发类）。转过去之后，两者的运行形态完全相同。

fork 用内存快照克隆；休眠则销毁 runtime，状态留在事件流里，唤醒时从流重放——两条路径共用「持久状态 vs 运行态」的边界，但不共享存储。

### 执行过程去哪

子 agent 的事件**不混进主对话流**，但也不是看不见：

| | 落盘 | 广播 |
|---|---|---|
| 主 agent | session_events（会话叙事） | session 通道，UI 默认显示 |
| 子 agent | session_events（session_id = agent_id） | 自己的通道，UI 按需订阅展开 |

用户回看会话看到的是主线对话（用户说了什么、主 agent 做了什么、子 agent 交回了什么），要看某个子 agent 干了什么就点开它——实时看或事后看存档。

## 工具面

子 agent 的模型面工具只有四个（`spawn_agent` / `fork_current` / `release_agent` / `send_to_agent`，注册在会话域 agent_tools.rs）；**查看 / 读输出 / 终止走通用控制面**（`task_list` / `task_output` / `task_terminate`，与后台命令、持久进程共用一张表）——子 agent 不另开一套查看工具。

| 工具 | 作用 | 归属 |
|---|---|---|
| `spawn_agent(task, tools?, name?)` | 派发新任务；`tools` 缺省继承主 agent（排除派发类），`name` 见上 | 启动 |
| `fork_current()` | 克隆当前上下文到后台，让出前台 | 启动 |
| `release_agent(id_or_name)` | 完全删除，腾名额 | 控制 |
| `send_to_agent(target, msg)` | **双向**：主 → 子（派活 / 追加指令，透明唤醒；target 可传 id 或名字）；子 → 主（target="main"：询问或通告） | 通信 |
| `task_list()` / `task_output(handle)` / `task_terminate(handle)` | 通用控制面：列出 / 读输出 / 终止长任务；handle 对子 agent 可传 id 或名字 | 查看·控制 |

限制一条，可配：

- **池上限**（默认 10，wem.json [agent].max_sub_agents）：待机 + 运行 + 休眠总数到顶时 spawn / fork 报错，主 agent 据此收敛——释放一个或自己干
- **空闲休眠时长**（默认 300 秒，wem.json [agent].idle_timeout_secs）：Idle 超过此时长自动销毁 runtime 释放内存（状态在事件流）

派发类工具（`spawn_agent` / `fork_current`）不给子 agent——树状不生图（显式指定工具集也剔除，不受 override 影响）。

## 通信

send_to_agent 一个工具双向用：主 → 子派活或追加指令；子 → 主（target="main"）询问或通告任务结束。消息**不打断执行**：接收方在下一个决策边界读到，与用户输入的 steer 语义一致。无轮次上限。

主 → 子按目标状态透明分流：

- `Running`：追加指令，下个 step 边界看到
- `Idle`：注入 + 起新 loop（派活）
- `Hibernated`：从事件流重放重建 runtime → 注入 → 起新 loop（唤醒 + 派活，一步完成）

## 通知与回流

子 agent 干完一轮时：

1. 状态回 `Idle`（待机），`last_active` 刷新——不落定，等下次派活
2. 结果摘要写 agents 表 outcome_summary 列
3. 完成通知进主 agent 上下文：**结果摘要 + agent_id**（细节用 `agent_log(id)` 读）
4. 主 agent 起新 loop 消化通知，据此决策

通知走 ContextManager 的组装关口（与所有输入同路），不掉队、可重放。

`MessageSource` 相应加两个值：

| 值 | 覆盖 |
|---|---|
| `SubAgent` | 子 agent 的汇报与落定通知 |
| `System` | 系统通知（bash 完成、维护提示） |

## 持久化

两处落盘，共用一条事件流：

1. **agents 表**（登记）：status 列随生命周期走（running / idle / hibernated），不再是终态
2. **session_events 表**（执行流）：子 agent 的事件入 session_events，session_id = agent_id，与主 agent 共用同一张表、同一种 SessionEvent 载荷

```sql
CREATE TABLE agents (            -- 子 agent 登记
    id TEXT PRIMARY KEY,
    origin_session TEXT NOT NULL,
    parent TEXT NOT NULL,        -- 启动者 agent id
    name TEXT NOT NULL,          -- 主 agent 给的名字（展示 + 寻址；空 = 无名）
    summary TEXT NOT NULL,       -- 任务摘要（列表展示）
    status TEXT NOT NULL,        -- running / idle / hibernated / interrupted
    started_at TEXT NOT NULL,
    settled_at TEXT
);
```

子 agent 的执行流不单开表——session_events 是唯一真相，父子 agent 的事件同构，靠 session_id 区分（主 agent = 会话 id，子 agent = agent_id）。`SessionEvent::LoopStart/LoopEnd` 带 agent_id、`Message` 带 source，本就支持区分。

唤醒 = 从流重放：读子 agent 流的 Meta（恢复 config）+ derive_messages（恢复 context），重建 runtime——与主 agent 的 load_session 恢复同一条路径。休眠只是销毁 runtime，不额外写快照。

重启恢复：残留 running → interrupted（执行随旧 daemon 已死）。休眠子 agent 的状态在流里，重启后的自动恢复是后续课题。

## 观察

Session 的编队表（`Session::roster()`）聚合三处：主 agent（内存）、子 agent（agents 表 + 运行期注册表）、bash（background_tasks 表）。UI 的会话全景视图据此渲染——用户从这里点进某个子 agent 看它的实时流或存档。

## 事件协议跟进

- `AgentEventNotification` 已带 agent_id（None = 主 agent；客户端按它过滤子 agent 的事件流）
- `SessionEvent::LoopStart/LoopEnd` 已带 agent_id

## 实施注记

已落地：子 agent 池全链路（sessions/subagent.rs：出生 / 回待机 / 休眠 / 唤醒 / 释放 / fork / 双向通信）、七个工具（agent_ops.rs）、agents 登记表（agent_repo.rs）、子 agent 事件流入 session_events（session_id = agent_id，删 agent_events 表）、fork 的内存快照（runtime/checkpoint.rs，SubAgentCheckpoint 载体）、AgentControl 回调面（SessionControl 按 id 路由到 Session，依赖倒置）、子 agent 专用 prompt、池上限与空闲休眠配置（wem.json [agent].max_sub_agents 默认 10、idle_timeout_secs 默认 300，启动即生效）、空闲扫描循环（watch_sub_agent_idle）、透明唤醒（send_to_sub_agent 三态分流）、session_cancel 归位 Session、`inject_and_start` 统一注入口。

待做：

- 重启恢复休眠的子 agent：daemon 启动时从 session_events 流重建注册表条目（当前需手动派活触发唤醒）
- fork 后主 loop 收尾目前复用 cancel 路径（stats 记 cancelled），语义上是「让出」而非「取消」，后续可加专门的结束原因

---

**上一篇** [04-persistence.md](04-persistence.md) 讲了会话怎么落盘；这一篇讲主 agent 之外那些执行单元怎么生、怎么管、怎么回流。**下一篇** [06-resilience.md](06-resilience.md)——上面这些路径转到一半出错了怎么办。
