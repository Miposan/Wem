# 03 · session：一次对话怎么存、怎么活着

> 状态：定稿（2026-10-02 校正术语：代码 / 协议 / 表 / RPC 一律用 session）。
> 读完这篇你能回答：**「一次对话」在内存里和数据库里分别长什么样？一个会话里可以有几个 agent、它们是什么关系？为什么说「事件流是唯一真相」、这句话又是怎么落地的？一个会话从生到死要经过哪些阶段？**
> 实现和文档冲突时，要么改实现，要么改文档并注明原因——两边不能对不上。

## 术语层级：先把两个词分清楚

讲会话之前，得先说清楚一个容易混的地方，因为它牵涉到代码里有没有一个东西：

| 概念 | 定义 |
|------|------|
| **session（会话）** | 一段对话（本文档主体，也是代码里的唯一名字）。事件流、参与者、压缩、模型路由都挂在它上 |
| **chat_room（对话房间）** | 早期设想的「管 session 的高级容器」（绑定 workspace、房级记忆）。**代码里不存在此实体**——项目维度当前直接以 workspace 聚合实现，`room` 一词在代码中零出现 |

也就是说，「房间」这个词在对话里当比喻可以说，但代码里没有 `chat_room` 这个实体，只有一个 `Session`。

## 会话长什么样：一个群聊式的共享工作空间

**Session 就是围绕一个任务或话题的共享工作空间**，它是一个群聊式的结构（「房间」是描述这个结构的比喻，代码里的类型叫 `Session`）：

```
Session（容器，绑定 workspace）
 ├─ 你（user，群成员）
 ├─ 主 agent A「编码」（peer 级）
 │    └─ A1 / A2（A 拉的子 agent，从属 A，默认收起）
 ├─ 主 agent B「知识管理」（peer 级）
 │    └─ B1（从属 B）
 └─ chat 流（append-only 事件流，全员共写）
```

从这个图能读出几条规矩：

- **多个主 agent 是平级并存的**，各自有独立的 AgentConfig / AgentRuntime，可以并行跑各自的 loop
- 子 agent 是**从属**的（agents 表的 `parent` 字段指向拉它出来的那个主 agent），而且子 agent 不能再拉人（这是为了防止一层层无限往下炸）
- 新建会话默认带一个主 agent；之后可以再拉更多
- 子 agent 在 UI 里默认收起（流里只显示「A 拉了 A1 → 摘要」，点开才看全程）

### 事件里的发言人和视角

每条事件都带 `actor`（发言人，取值是 `user` 或某个 agent_id）。子 agent 的事件另带 `agent_id`（用来区分这是主视角还是子视角），主 agent 组装上下文时，据此过滤出「属于本视角的那条流」。

用户往干活中的 agent 插话，走的是 **delivery 投递模式**（`session.send` 的 steer / followUp），它不是事件里的某个字段——steer 的语义是在下一个 step 边界注入当前 loop。至于早先设想过的 `audience`「定向 @」字段，没有落地，代码里不存在。

### 三层名字：容器、流、条目

| 层 | 名 | 说明 |
|---|----|------|
| 容器 | **Session**（聊天室） | 参与者、workspace 绑定、生命周期 |
| 流 | **chat / events** | 房间里的对话流（append-only） |
| 条目 | **ChatEntry** | UI 层既有名（TUI `ChatEntry`/`ChatState` 不动） |

术语上有一条统一：**代码、协议、表、RPC 一律用 `session`**（`Session` / `sessions` / `session_events` / `sessions.*` / `session.*`）。「房间 / 聊天室」只是描述它群聊式结构时的比喻，不是代码里的名字。

## 存储：一个 SQLite 库，只往里追加

```
sessions        （id, workspace, title, message_count, created_at, updated_at）  ← 元数据索引，列表专用
session_events  （session_id, seq, type, actor, data, created_at）              ← 本体，只追加
```

**没有单独的成员表。** 成员（主 / 子 agent）是从事件流里推出来的：`session_meta` 这条事件带着主 agent 的配置，其余事件带 `agent_id` 区分视角，运行期的成员表是内存态（`Session::agents`）。为什么要这么绕一圈？因为如果单独存一张成员表，它就得和事件流保持同步，多出一份要维护的一致性；从流里推，永远是准的。

往下还有几条具体的取舍：

- **事件流是唯一真相**：消息、摘要、内存态、索引全都是它的投影（这一点三家有共识：codex 说 "SQLite is a rebuildable view"，CC 说 "transcript as source of truth"，deepseek 说「消息历史永远从日志派生」）
- seq 单调递增；单 daemon 单写者，**顺序即因果**（不做 CC 式的全链表）
- 轻量因果：循环与派生类的那些事件带上 `agent_id`（用来区分主 / 子 agent 视角）
- 不上 FTS；等会话检索的需求真出现时再加列

### 事件有哪几种

| type | 载荷 | 说明 |
|------|------|------|
| `session_meta` | workspace、main_agent（AgentConfig） | 落盘物化标志 + 配置真相；首条消息时写，改配置追加（恢复取最后一条） |
| `loop_start` | agent_id | 一轮开始 |
| `loop_end` | reason（completed / interrupted / aborted / failed）、agent_id | 崩溃恢复时合成 interrupted 闭合 |
| `message` | Message、source | 用户 / 助手 / 工具结果**同一种**，靠 `Message.role` 与 `source` 区分（不再是 user_message / assistant_message 两种） |
| `compact_boundary` | agent_id、summary、retained_tail | 压缩投影标记，只落在 tool 配对完整边界 |
| `cleared` | agent_id | 清空对话边界 |
| `task_forked` | task_id、summary | 后台任务出生 |
| `task_settled` | task_id、outcome、summary | 后台任务落定 |
| `input_queued` | id、delivery、message | 忙时入队 |
| `input_claimed` | ids | 入队被消费 / 撤回 |

## 一个会话从生到死

| 阶段 | 行为 |
|------|------|
| 创建 | daemon 只建内存态 + 生成 id；**首条 user 消息才落盘**（写 session_meta + 索引行；空房零残留） |
| 活跃 | 常驻内存；事件逐条 append（写盘时机：每 loop 结束批量） |
| 冷却 | 无活跃 loop 且空闲超时的会话从内存卸载（LRU；后续子 agent 高频生灭时 LRU 只驱逐子 agent 的） |
| resume | 惰性装载：读事件流 → `derive_messages` 折叠派生 → 内存驻留 |
| 压缩 | 追加 `compact_boundary`；**原始历史永不改写**，可回看可审计 |
| 崩溃 | 重启后发现 `loop_start` 无 `loop_end` → 合成 `loop_end(interrupted)` 闭合（deepseek 修复模式） |
| 删除 | 删事件 + 删索引行（无成员表可删；归档后续按需加） |

### 事件怎么变回消息（派生规则）

`derive_messages` 做的事是：读事件流 → 遇到 `compact_boundary`（只看对应 agent 视角的那条）就跳过被它遮蔽的那段 seq 区间、插入一条摘要消息 → 输出 `Vec<Message>`。

这里有一条必须守的不变量：boundary 只落在 tool_use ↔ tool_result 配对完整的边界上（这是 Anthropic 协议的要求）。

派生出来的结果缓存在运行期的 `Session` / `SessionManager` 内存里（跟着房间的冷热一起走：房间热就一直留着，房间冷了跟着卸载）。

## 它站在哪一层：材料 / 组装 / 执行

```
材料层   session_events（不可变） + knowledge（记忆系统） + 规则（权限/预算/白名单）
组装层   ContextManager（[04-agent-loop/03-context-manager.md](../04-agent-loop/03-context-manager.md)）：按 agent 视角派生 + 环境注入（git/IDE），预算仲裁
执行层   Agent：吃组装好的上下文跑循环；运行状态（审批、去重）属这层
```

session 这次改造只动了材料层和容器；组装器的接口（`derive_messages(session_id, agent 视角)`）是为它预留好的输入边界。

## 命名迁移记录（历史）

这套体系改过一次名字，表都跟着换了。把这段记下来，是为了以后翻旧代码或旧提交时能对上：

| 旧（session 体系） | 新（Session 体系，全称统一） |
|---|---|
| `Session`（历史实体） | `Session`（agent/sessions/session.rs） |
| `SessionManager` | `SessionManager` |
| `AgentRuntimeHub` | `AgentHub`（消除与 AgentRuntime 同名不同物） |
| `agent_sessions` / `agent_messages` 表 | `sessions` / `session_events`（无单独成员表） |
| RPC `agent.sessions.{create,list,get,destroy,set_model}` | 拆成 `sessions.*`（房间增删查切模型）+ `session.*`（send/abort/dequeue/resolve_permission/resolve_question/compact/clear/rewind/task_*/list_files/search/roster/update_context 等，完整清单见 rpc.rs） |
| `SessionSummary` | `SessionSummary` |
| `CreateSessionRequest` | `CreateSessionRequest` |
| `save_messages`（全量重写） | `append`（事件追加，逐条落盘） |
| `restore_from_db`（全量装载） | 删除；`load_session` 惰性装载 |

workspace 绑定与项目锚定也一并说清楚：会话按 workspace（目录）分组，空 workspace 就是全局会话（为主人格场景预留，不做特化）。项目这个概念对齐 Codex：写入之前先经过 `normalize_workspace` 归一（canonicalize，再去掉 Windows 的 verbatim 前缀）；`sessions.list` 支持按 workspace 过滤；`projects.list` 把项目列表聚合出来（会话数 + 最近活跃）。项目根的解析和那些纯函数在 wem-protocol/src/project.rs（三端共用）。

## 已经做到哪一步

**已落地：** 存储结构、事件模型、生命周期（惰性物化 / 冷启动 / 惰性 resume / 追加式压缩 / 崩溃修复）、全端命名迁移、单主 agent 的行为路径、子 agent 池（spawn_agent / fork_current / send_to_agent / release_agent + 待机 / 休眠 / 唤醒，见 [04-agent-loop/05-background-execution.md](../04-agent-loop/05-background-execution.md)）、steer 与排队（见 [04-agent-loop/02-architecture.md](../04-agent-loop/02-architecture.md) 末节）、项目锚定（workspace 规范化 + 过滤 + 聚合）。

**未落地**（结构已经就位、行为以后再补）：多主 agent 并行 loop、多视角压缩（boundary 已经带了 agent_id 字段）、空闲房间 LRU 卸载、@ 定向注入的细粒度语义。

命名规则最后再强调一遍：**session 全称贯穿所有公开面**（类型 / 表 / RPC / 方法 / 参数），`session` 一词退役。

---

**上一篇** [02-protocol/01-protocol.md](../02-protocol/01-protocol.md) 讲了协议层放什么；这一篇讲会话本身怎么存、怎么活着。**下一篇** [04-agent-loop/README.md](../04-agent-loop/README.md)——进内核的下一层，看一轮对话（问模型 → 跑工具 → 再问）具体怎么跑。
