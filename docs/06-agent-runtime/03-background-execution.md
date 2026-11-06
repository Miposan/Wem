# 后台执行：子 agent 池与 bash

## 一类位置，几类执行单元

主 agent 在一个会话里干活，但它不是唯一在干活的。会话名下统一管理三类执行单元：**子 agent**、**后台命令**和**持久进程**。它们都登记到 `TaskRegistry`；后台命令与持久进程结束、子 Agent 完成一轮时都会产生通知。

它们共用一个位置——都叫「后台」，都走同一套回流机制（干完了通知主 agent），但概念上是解耦的两样东西：不共表、不共享身份体系。

|                | 子 agent                                       | 后台 bash                          |
| -------------- | ---------------------------------------------- | ---------------------------------- |
| 本质           | 智能执行体（AgentRuntime，kind=Sub）           | 哑进程（exec 域的进程条目）        |
| 出生           | spawn_agent 派发 / fork_current 克隆           | shell_exec 显式后台 / 前台等待超时 |
| 上下文         | 任务指令（派发）或主 agent 快照（fork）        | 无                                 |
| 能力           | 默认继承主 agent 工具集（剔除派发类），可配置  | 发起时的一次审批                   |
| 产出           | 结果交回主 agent                               | 输出落文件                         |
| 登记           | agents 表                                      | background_tasks 表（含发起 agent） |
| 存档           | 历史消息流（同一张消息表，键 = agent_id）      | 无——哑进程没有事件                 |
| 观察           | 实时广播（自己的通道）+ 存档                   | 输出文件                           |
| 回流           | 完成通知进主 agent 上下文                      | 完成通知进主 agent 上下文          |

`shell_exec` 的新命令从一开始就走后台执行体。缺省前台等待 5 秒：等待期内完成，输出直接作为工具结果返回，不写 `background_tasks`，也不生成 `bg-*.txt`；超过 5 秒，同一条命令不终止、不重启，而是补写持久登记、返回任务句柄并继续运行。显式 `run_in_background` 则从启动时立即建立后台任务档案。

## 子 agent 是池子

子 agent 是**持久的执行体**，不是干完即删的一次性任务。主 agent 名下是一个「子 agent 池」，池里的每个子 agent 有记忆（保留上下文），可以反复派活。

池子会在内存与历史消息流之间换入换出（待机 ↔ 休眠），而这对主 agent 完全透明：用的东西一直在手边，谁把它换出去了、什么时候换回来，调用方不用知道。

```mermaid
stateDiagram-v2
[*] --> Active : spawn_agent / fork_current
    Active --> Idle : 干完一轮（待机：留在内存，可反复派活）
    Idle --> Hibernated : 空闲超过 idle_timeout_secs（默认 300 秒）<br/>销毁 runtime，状态留在历史消息流
    Idle --> Active : 派活
    Hibernated --> Active : 派活（透明唤醒：从流重放重建 runtime）
    Idle --> [*] : release_agent / 会话销毁
    Hibernated --> [*] : release_agent / 会话销毁
```

**池里会经过的三种状态**（取自 `AgentLifecycle`）：

| 状态 | 含义 | 内存 |
|---|---|---|
| `Idle` | 待机，等派活 | 在内存 |
| `Active` | 干活 | 在内存 |
| `Hibernated` | 休眠，销毁 runtime（状态在历史消息流） | 换出 |

**生命周期**：

- 新建（spawn / fork）→ `Active`
- 干完一轮 → `Idle`（待机，不落定）
- 空闲超时（可配）→ `Hibernated`（销毁 runtime，释放内存；状态在历史消息流）
- 派活 → 目标 `Hibernated` 先从流重放再派（透明唤醒）
- 释放 → 完全删除，腾名额

**名额**：主 agent 名下的子 agent 总数（待机 + 运行 + 休眠都算）≤ `max_sub_agents`（默认 10，可配）。到顶时 spawn / fork 报错，主 agent 据此收敛——释放一个不再需要的，或自己干。池是稀缺资源（prompt 引导 + `task_list` 显示占用），鼓励主 agent 主动释放。

主 agent 对子 agent 有绝对控制权：查看状态、派活、中止、释放、通信。依据是 `parent` 指向——子 agent 的回答对象是它的启动者。

## 两种出生

子 agent 有两条来路，区别只在出生那一刻：

### 派发：spawn_agent

主 agent 交办一件新任务。

```
spawn_agent(task, tools?, name?)
  → 建 Sub 的 AgentRuntime（id 分配、parent=主 agent、config 继承主、工具集按参数）
  → 建 Sub 的 ContextManager，初始上下文 = 一条任务指令
  → 注册到会话的成员表 + agents 表登记
  → spawn AgentLoop（输出端 = 存档，事件走自己的通道）
  → 立即返回 { agent_id, status: running }   ← 异步，主 agent 继续干别的
```

**命名**：`name` 是主 agent 派发时给的可读标签（2–6 词，如「文档审计」），本会话内唯一。它是**稳定身份**——与 `summary`（随产出变的动态摘要）分开：`summary` 出生时是任务头、子 agent 转待机时改写成结果尾部，会漂；`name` 出生后不变。名字用于展示（执行单元条——界面上显示「谁在跑」的那一行；完成通知；`task_list`）与寻址（`send_to_agent` / `task_output` / `task_terminate` / `release_agent` 都接受 id 或名字，`id` 命中优先）。缺省无名时回退 `summary`，id 仍是 `sub-<uuid>`。

子 agent 的 system prompt 是专用的：写明它是被派出去执行任务的、产出要交回启动者、不复述给用户。环境与工具说明部分复用主 agent 的模板，行为准则用精简版。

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

和派发的区别在出生处：上下文来自主 agent 快照而非任务指令、权限克隆而非新建、工具集是主 agent 原本的工具集（剔除派发类）。转过去之后，两者的运行形态完全相同。

fork 用内存快照克隆；休眠则销毁 runtime，状态留在历史消息流里，唤醒时从流重放——两条路径共用「持久状态 vs 运行态」的边界，但不共享存储。

### 执行过程去哪

子 agent 的事件**不混进主对话流**，但也不是看不见：

| | 落盘 | 广播 |
|---|---|---|
| 主 agent | 历史消息流（会话叙事） | 会话通道，UI 默认显示 |
| 子 agent | 历史消息流（键 = agent_id） | 自己的通道，UI 按需订阅展开 |

用户回看会话看到的是主线对话（用户说了什么、主 agent 做了什么、子 agent 交回了什么），要看某个子 agent 干了什么就点开它——实时看或事后看存档。

## 工具面

会话域的 agent 工具共四个（注册在 `sessions/agent_tools.rs`）：

| 工具 | 作用 | 归属 |
|---|---|---|
| `spawn_agent(task, tools?, name?)` | 派发新任务；`tools` 缺省继承主 agent（剔除派发类），`name` 见上 | 启动 |
| `fork_current()` | 克隆当前上下文到后台，让出前台 | 启动 |
| `release_agent(id_or_name)` | 完全删除，腾名额 | 控制 |
| `send_to_agent(target, msg)` | **双向**：主 → 子（派活 / 追加指令；target 可传 id 或名字）；子 → 主（target="main"：询问或通告） | 通信 |

**查看 / 读输出 / 终止走通用控制面**（`task_list` / `task_output` / `task_terminate`，与后台命令共用一张任务表）——子 agent 不另开一套查看工具。

限制两条，都可配：

- **池上限**（默认 10，wem.json [agent].max_sub_agents）：待机 + 运行 + 休眠总数到顶时 spawn / fork 报错，主 agent 据此收敛——释放一个或自己干；
- **空闲休眠时长**（默认 300 秒，wem.json [agent].idle_timeout_secs）：Idle 超过此时长自动销毁 runtime 释放内存（状态在历史消息流）。

**子 agent 拿不到三类工具**：派发类（`spawn_agent` / `fork_current`——树状不生图）与 `ask_user`（提问只给主 agent，子 agent 有事问主 agent）。这个剔除在每个 Step 解析 `AgentToolSet` 时统一施加，显式指定工具集也绕不过。

## 通信

`send_to_agent` 一个工具双向用：主 → 子派活或追加指令；子 → 主（target="main"）询问或通告任务结束。消息**不打断执行**：走待投递队列，接收方在下一个 step 边界读到（与用户即时纠正的 steer 同一档）。来回没有轮次上限。

```mermaid
flowchart TB
    main["main：send_to_agent(target, msg)"]
    split{"target 当前状态"}
    run["Running / WaitingApproval<br/>追加指令（steer 档），下个 step 边界看到"]
    idle["Idle<br/>投递 + 起新 loop（派活）"]
    hib["Hibernated<br/>从历史消息流重放重建 runtime，再投递 + 起 loop"]
    deliver["都汇到 deliver 入口"]
    main --> split
    split -- Running / WaitingApproval --> run --> deliver
    split -- Idle --> idle --> deliver
    split -- Hibernated --> hib --> deliver
```

主 → 子按目标状态透明分流，三条路最后都汇到投递入口 `deliver`：

- `Running` / `WaitingApproval`：追加指令，下个 step 边界看到（steer 档）；
- `Idle`：投递 + 起新 loop（派活）；
- `Hibernated`：从历史消息流重放重建 runtime → 投递 + 起 loop（唤醒与派活一步完成）。

## 通知与回流

子 agent 干完一轮时：

1. 状态回 `Idle`（待机），刷新最近活跃时刻——不落定，等下次派活；
2. 结果摘要写 agents 表 outcome_summary 列；
3. 完成通知进主 agent 上下文：**结果摘要 + agent_id**（要看细节，模型用 `task_output` 读那个子 agent 的输出）；
4. 主 agent 起新 loop 消化通知，据此决策。

通知与其他输入同一条路——经待投递队列进主 agent，不掉队、可重放。消息的来源标成 `SubAgent`（子 agent 的汇报与落定通知）；bash 完成、维护提示这类系统通知标成 `Notice`。

## 持久化

两处落盘：一份登记表，一条执行流。

1. **agents 表**（登记）：status 列随生命周期走（running / idle / hibernated / interrupted）——都是池语义的非终态，子 agent 可反复派活；
2. **消息表**（执行流）：子 agent 的消息入同一张消息表，键 = agent_id，与主 agent 共用同一种消息格式。

```sql
CREATE TABLE agents (            -- 子 agent 登记
    id              TEXT PRIMARY KEY,
    origin_session  TEXT NOT NULL,   -- 归属会话
    origin_agent    TEXT NOT NULL,   -- 发起后台命令的 agent
    parent          TEXT NOT NULL,   -- 启动者 agent id（恒 "main"）
    name            TEXT NOT NULL,   -- 主 agent 给的名字（展示 + 寻址；空 = 无名）
    summary         TEXT NOT NULL,   -- 任务摘要（列表展示）
    status          TEXT NOT NULL,   -- running / idle / hibernated / interrupted
    outcome_summary TEXT,            -- 落定摘要（结果尾部）
    started_at      TEXT NOT NULL,
    settled_at      TEXT
);
```

子 agent 的执行流不单开表——消息表是唯一真相，父子的事件同构，靠流的键区分（主 agent 用会话 id，子 agent 用自己的 id）。轮次边界不落流，区分只用「键 + 消息的 actor 列」。

唤醒 = 从流重放：读子 agent 流的最后一条 Meta（恢复 config）+ `derive_messages`（恢复消息窗口），重建 runtime——与主 agent 的装载恢复同一条路径。休眠只是销毁 runtime，不额外写快照。

重启恢复：残留 running 的子 agent 标成 interrupted（执行随旧 daemon 已死）；休眠子 agent 的登记行随会话装载挂回成员表（runtime 为空），首次派活时按需重建。

## 观察

`Session::roster()` 聚合会话里的执行单元：主 agent 与全部子 agent 取自内存成员表（休眠的标 `hibernated`），后台任务取自任务登记表（滤掉子 agent，剩下的是后台命令与持久进程）。界面的会话全景视图据此渲染——用户从这里点进某个子 agent 看它的实时流或存档。
