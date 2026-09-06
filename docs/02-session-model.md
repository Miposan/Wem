# Session 会话模型设计

> 状态：定稿。2026-08-15 成文，2026-09-06 术语归位（chat_room 曾被用作
> session 概念，全链路正名为 session；chat_room 一词保留给容器概念）。
> 本文档是实施的唯一蓝图；实现与本文冲突时，要么改实现要么改文档并注明原因。

## 术语层级（2026-09-06 拍板）

| 概念 | 定义 |
|------|------|
| **chat_room（对话房间）** | 项目下管理 session 的高级容器。绑定 workspace，承载项目对话的组织、（将来）房间级记忆与上下文。当前以 workspace 聚合实现（未实体化），实体化等真实需求 |
| **session（会话）** | 一段对话（本文档主体）。事件流、参与者、压缩、模型路由都挂在 session 上 |

## 模型定义：群聊式共享工作空间

**Session = 围绕一个任务/话题的共享工作空间**，群聊式结构：

```
Session（容器，绑定 workspace）
 ├─ 你（user，群成员）
 ├─ 主 agent A「编码」（peer 级）
 │    └─ A1 / A2（A 拉的子 agent，从属 A，默认收起）
 ├─ 主 agent B「知识管理」（peer 级）
 │    └─ B1（从属 B）
 └─ chat 流（append-only 事件流，全员共写）
```

- **多个主 agent 平级并存**，各自独立 AgentConfig / AgentRuntime，可并行各自的 turn
- 子 agent 从属（`parent_actor` 指向拉它的主 agent），不能再拉人（防爆炸）
- 新建聊天室默认带一个主 agent；后续可拉更多
- 子 agent 在 UI 默认收起（流里只显示「A 拉了 A1 → 摘要」，点开看全程）

### 事件流的 @ 语义

每条事件带 `actor`（发言人：`user` 或 agent_id）+ `audience`（收件人：`None` = 广播，`Some(agent_id)` = 定向 @）。
agent 组装上下文时的过滤规则：@我的 + 我发言的上下文 + 我入群后的广播 + 其他内容的摘要层。
用户插话给干活中的 agent = 定向 @ 注入当前 turn（steer 语义）。

### 概念分层（命名）

| 层 | 名 | 说明 |
|---|----|------|
| 容器 | **Session**（聊天室） | 参与者、workspace 绑定、生命周期 |
| 流 | **chat / events** | 房间里的对话流（append-only） |
| 条目 | **ChatEntry** | UI 层既有名（TUI `ChatEntry`/`ChatState` 不动） |

`session` 一词**全线退役**（UI 概念与存储概念统一为 room/chat 体系）。

## 存储：SQLite 单库，纯 append

```
sessions        （id, workspace, title, message_count, created_at, updated_at）  ← 元数据索引，列表专用
session_events  （room_id, seq, type, actor, audience, data, created_at）        ← 本体，只追加
room_participants （room_id, actor_id, kind, parent_actor, joined_at）             ← 成员表
```

- **事件流是唯一真相**：消息、摘要、内存态、索引全部是它的投影（三家共识：codex "SQLite is a rebuildable view" / CC "transcript as source of truth" / deepseek "消息历史永远从日志派生"）
- seq 单调递增；单 daemon 单写者，**顺序即因果**（不做 CC 式全链表）
- 轻量因果：分叉/派生类事件带引用字段（`parent_actor`、预留 `fork_point_seq`）
- 不上 FTS；会话检索需求出现时再加列

### 事件类型

| type | 载荷 | 说明 |
|------|------|------|
| `room_meta` | workspace、title | 落盘物化标志（首条消息时写） |
| `agent_joined` | kind（user/main/sub）、parent_actor | 拉人进房 |
| `agent_left` | — | 退房 |
| `turn_start` | actor | — |
| `turn_end` | reason: completed / interrupted / aborted | 崩溃恢复时合成 interrupted 闭合 |
| `user_message` | Message、actor、audience | — |
| `assistant_message` | Message、actor | 含 tool_use / tool_result（Message 内容块） |
| `compact_boundary` | agent_id、shadowed（seq 区间）、摘要 Message | 压缩投影标记，只落在 tool 配对完整边界 |

## 房间生命周期

| 阶段 | 行为 |
|------|------|
| 创建 | daemon 只建内存态 + 生成 id；**首条 user_message 才写 room_meta + participants 落盘**（空房零残留） |
| 活跃 | 常驻内存；事件逐条 append（写盘时机：每 turn 结束批量） |
| 冷却 | 无活跃 turn 且空闲超时的 room 从内存卸载（LRU；后续子 agent 高频生灭时 LRU 只驱逐子 agent 的） |
| resume | 惰性装载：读事件流 → `derive_messages` 折叠派生 → 内存驻留 |
| 压缩 | 追加 `compact_boundary`；**原始历史永不改写**，可回看可审计 |
| 崩溃 | 重启后发现 `turn_start` 无 `turn_end` → 合成 `turn_end(interrupted)` 闭合（deepseek 修复模式） |
| 删除 | 删事件 + 删索引行 + 删成员（归档后续按需加） |

### 派生规则（`derive_messages`）

读事件流 → 遇 `compact_boundary`（对应 agent 视角）跳过被遮蔽 seq 区间、插入摘要消息 → 输出 `Vec<Message>`。
配对不变量：boundary 只落在 tool_use↔tool_result 配对完整边界（Anthropic 协议要求）。
派生结果缓存在 RoomManager 内存（LRU 随房间冷热）。

## 分层定位：材料 / 组装 / 执行

```
材料层   session_events（不可变） + knowledge（记忆系统） + 规则（权限/预算/白名单）
组装层   ContextManager（07-context-manager.md，已实现）：room 视角派生 + 环境注入（git/IDE），预算仲裁
执行层   Agent：吃组装好的上下文跑循环；运行状态（审批、去重）属这层
```

session 改造只动材料层与容器；组装器接口（`derive_messages(room_id, agent 视角)`）为它预留输入边界。

## 命名迁移记录（历史）

| 旧（session 体系） | 新（Session 体系，全称统一） |
|---|---|
| `Session`（历史实体） | `Session`（agent/session/mod.rs） |
| `SessionManager` | `SessionManager` |
| `AgentRuntimeHub` | `AgentHub`（消除与 AgentRuntime 同名不同物） |
| `agent_sessions` / `agent_messages` 表 | `sessions` / `session_events` / `session_participants` |
| RPC `agent.sessions.{create,list,get,destroy,set_model}` | `sessions.{create,list,get,destroy,set_model}` + `session.{send,abort,resolve_permission,update_context}` |
| `SessionSummary` | `SessionSummary` |
| `CreateSessionRequest` | `CreateSessionRequest` |
| `save_messages`（全量重写） | `append`（事件追加，逐条落盘） |
| `restore_from_db`（全量装载） | 删除；`load_session` 惰性装载 |

workspace 绑定与项目锚定：room 按 workspace（目录）分组，`workspace = NULL` 为全局 room（主人格场景预留，不特化）。2026-08 起补齐项目概念（对齐 Codex）：写入前经 `normalize_workspace`（canonicalize + 去 Windows verbatim 前缀）归一；`sessions.list` 支持按 workspace 过滤；`projects.list` 聚合出项目列表（房间数 + 最近活跃）。项目根解析与纯函数在 wem-protocol/src/project.rs（三端共用）。

## 实施边界

已落地：存储结构、事件模型、生命周期（惰性物化/冷启动/惰性 resume/追加式压缩/崩溃修复）、全端命名迁移、单主 agent 的行为路径、项目锚定（workspace 规范化 + 过滤 + 聚合）。
未落地（结构就位、行为后续）：多主 agent 并行 turn、spawn 子 agent 的工具、@ 注入（steer）、多视角压缩（boundary 已带 agent_id 字段）、空闲房间 LRU 卸载、fork。

命名规则：**session 全称贯穿所有公开面**（类型/表/RPC/方法/参数），`session` 一词退役。
