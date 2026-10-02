# Session 会话模型设计

> 状态：定稿（2026-10-02 校正术语：代码 / 协议 / 表 / RPC 一律用 session）。
> 实现与文档冲突时，要么改实现要么改文档并注明原因。

## 术语层级

| 概念 | 定义 |
|------|------|
| **session（会话）** | 一段对话（本文档主体，也是代码里的唯一名字）。事件流、参与者、压缩、模型路由都挂在它上 |
| **chat_room（对话房间）** | 早期设想的「管 session 的高级容器」（绑定 workspace、房级记忆）。**代码里不存在此实体**——项目维度当前直接以 workspace 聚合实现，`room` 一词在代码中零出现 |

## 模型定义：群聊式共享工作空间

**Session = 围绕一个任务 / 话题的共享工作空间**，群聊式结构（「房间」是描述这个结构的比喻，代码里的类型叫 `Session`）：

```
Session（容器，绑定 workspace）
 ├─ 你（user，群成员）
 ├─ 主 agent A「编码」（peer 级）
 │    └─ A1 / A2（A 拉的子 agent，从属 A，默认收起）
 ├─ 主 agent B「知识管理」（peer 级）
 │    └─ B1（从属 B）
 └─ chat 流（append-only 事件流，全员共写）
```

- **多个主 agent 平级并存**，各自独立 AgentConfig / AgentRuntime，可并行各自的 loop
- 子 agent 从属（agents 表的 `parent` 字段指向拉它的主 agent），不能再拉人（防爆炸）
- 新建会话默认带一个主 agent；后续可拉更多
- 子 agent 在 UI 默认收起（流里只显示「A 拉了 A1 → 摘要」，点开看全程）

### 事件的发言人与视角

每条事件带 `actor`（发言人：`user` 或 agent_id）。子 agent 的事件另带 `agent_id`（区分主 / 子视角），主 agent 组装上下文时据此过滤出「本视角的流」。

用户插话给干活中的 agent 走 **delivery 投递模式**（`session.send` 的 steer / followUp），不是事件里的某字段——steer 在下一个 step 边界注入当前 loop。（早先设想的 `audience`「定向 @」字段未落地，代码中不存在。）

### 概念分层（命名）

| 层 | 名 | 说明 |
|---|----|------|
| 容器 | **Session**（聊天室） | 参与者、workspace 绑定、生命周期 |
| 流 | **chat / events** | 房间里的对话流（append-only） |
| 条目 | **ChatEntry** | UI 层既有名（TUI `ChatEntry`/`ChatState` 不动） |

术语统一：**代码、协议、表、RPC 一律用 `session`**（`Session` / `sessions` / `session_events` / `sessions.*` / `session.*`）。「房间 / 聊天室」只是描述其群聊式结构时的比喻，不是代码里的名字。

## 存储：SQLite 单库，纯 append

```
sessions        （id, workspace, title, message_count, created_at, updated_at）  ← 元数据索引，列表专用
session_events  （session_id, seq, type, actor, data, created_at）              ← 本体，只追加
```

没有单独的成员表——成员（主 / 子 agent）由事件流派生：`session_meta` 带主 agent 的配置，其余事件带 `agent_id` 区分视角，运行期成员表是内存态（`Session::agents`）。

- **事件流是唯一真相**：消息、摘要、内存态、索引全部是它的投影（三家共识：codex "SQLite is a rebuildable view" / CC "transcript as source of truth" / deepseek "消息历史永远从日志派生"）
- seq 单调递增；单 daemon 单写者，**顺序即因果**（不做 CC 式全链表）
- 轻量因果：循环与派生类事件带 `agent_id`（区分主 / 子 agent 视角）
- 不上 FTS；会话检索需求出现时再加列

### 事件类型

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

## 房间生命周期

| 阶段 | 行为 |
|------|------|
| 创建 | daemon 只建内存态 + 生成 id；**首条 user 消息才落盘**（写 session_meta + 索引行；空房零残留） |
| 活跃 | 常驻内存；事件逐条 append（写盘时机：每 loop 结束批量） |
| 冷却 | 无活跃 loop 且空闲超时的会话从内存卸载（LRU；后续子 agent 高频生灭时 LRU 只驱逐子 agent 的） |
| resume | 惰性装载：读事件流 → `derive_messages` 折叠派生 → 内存驻留 |
| 压缩 | 追加 `compact_boundary`；**原始历史永不改写**，可回看可审计 |
| 崩溃 | 重启后发现 `loop_start` 无 `loop_end` → 合成 `loop_end(interrupted)` 闭合（deepseek 修复模式） |
| 删除 | 删事件 + 删索引行（无成员表可删；归档后续按需加） |

### 派生规则（`derive_messages`）

读事件流 → 遇 `compact_boundary`（对应 agent 视角）跳过被遮蔽 seq 区间、插入摘要消息 → 输出 `Vec<Message>`。
配对不变量：boundary 只落在 tool_use↔tool_result 配对完整边界（Anthropic 协议要求）。
派生结果缓存在运行期 `Session` / `SessionManager` 内存（随房间冷热）。

## 分层定位：材料 / 组装 / 执行

```
材料层   session_events（不可变） + knowledge（记忆系统） + 规则（权限/预算/白名单）
组装层   ContextManager（[agent-loop/03-context-manager.md](agent-loop/03-context-manager.md)）：按 agent 视角派生 + 环境注入（git/IDE），预算仲裁
执行层   Agent：吃组装好的上下文跑循环；运行状态（审批、去重）属这层
```

session 改造只动材料层与容器；组装器接口（`derive_messages(session_id, agent 视角)`）为它预留输入边界。

## 命名迁移记录（历史）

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

workspace 绑定与项目锚定：会话按 workspace（目录）分组，空 workspace 为全局会话（主人格场景预留，不特化）。项目概念（对齐 Codex）：写入前经 `normalize_workspace`（canonicalize + 去 Windows verbatim 前缀）归一；`sessions.list` 支持按 workspace 过滤；`projects.list` 聚合出项目列表（会话数 + 最近活跃）。项目根解析与纯函数在 wem-protocol/src/project.rs（三端共用）。

## 实施边界

已落地：存储结构、事件模型、生命周期（惰性物化 / 冷启动 / 惰性 resume / 追加式压缩 / 崩溃修复）、全端命名迁移、单主 agent 的行为路径、子 agent 池（spawn_agent / fork_current / send_to_agent / release_agent + 待机 / 休眠 / 唤醒，见 [agent-loop/05-background-execution.md](agent-loop/05-background-execution.md)）、steer 与排队（[agent-loop/02-Agent架构概览.md](agent-loop/02-Agent架构概览.md) 末节）、项目锚定（workspace 规范化 + 过滤 + 聚合）。
未落地（结构就位、行为后续）：多主 agent 并行 loop、多视角压缩（boundary 已带 agent_id 字段）、空闲房间 LRU 卸载、@ 定向注入的细粒度语义。

命名规则：**session 全称贯穿所有公开面**（类型/表/RPC/方法/参数），`session` 一词退役。
