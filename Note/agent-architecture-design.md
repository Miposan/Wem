# Agent 架构设计 — Task & Memory 体系

> 2026-05-05 设计讨论

## 1. 核心理念

Agent 拥有**两种模式**，以 task 为核心管理上下文：

- **Free 模式**（默认）— 全局唯一的浮动状态，Router 路由每条消息
- **Focus 模式** — 绑定特定 task 的深度工作状态

## 2. 两种模式

### Free 模式（全局唯一）

```
Agent 默认状态
├─ 无 session 概念，全局唯一
├─ Router 每条消息分类：
│   ├─ DIRECT_ANSWER    → 直接回答
│   ├─ CREATE_TASK      → 创建新 task
│   ├─ RESUME_TASK      → 临时加载 task 上下文
│   └─ CONTINUE_TASK    → 继续当前活跃 task
├─ 消息：临时（对话结束即忘）
├─ 记忆：持久（/wem/memory/，跨对话积累）
└─ 通过工具操作 task 和 memory（可读写）
```

Router 返回 RESUME_TASK 时：
- 加载 task 的 markdown 导出作为 system prompt 临时补充
- Agent 回答后消息留在 Free 模式，不归档到 task
- task 本身可通过工具被修改（显式操作，非自动归档）

### Focus 模式（per-task）

```
session_id = task_id
├─ 无 Router
├─ 消息持久化到 agent_messages（按 task_id）
├─ 上下文压缩 + 可关闭可恢复
├─ 支持分层压缩：截断 tool result → LLM 摘要 → 摘要回写 task
└─ /task free 退出回到 Free 模式
```

### 模式切换

```
Free → Focus:  /task focus <id>  或 Router 创建 task 后可选自动进入
Focus → Free:  /task free        或 task 完成
```

### 对比

|  | Free | Focus |
|---|---|---|
| 存在性 | 全局唯一 | per-task，可多个（同时只有一个活跃） |
| session_id | 无 | = task_id |
| Router | 每条消息 | 不调用 |
| 消息存储 | 临时 | 持久化（agent_messages） |
| 上下文压力 | 低 | 高（需要压缩） |
| 可恢复 | 不可恢复 | 按 task_id 恢复 |
| 记忆 | /wem/memory/ 持久 | 同左 |

## 3. 存储架构

block_system `/wem` 挂载点：

```
/ (ROOT_ID)
└── wem/
    ├── soul.md              ← Agent 人格定义
    ├── memory/              ← 长期记忆（跨对话持久）
    │   ├── project-context.md
    │   └── user-preferences.md
    ├── tasks/               ← 任务管理
    │   ├── T001-重构session.md
    │   └── T002-实现路由器.md
    └── skills/              ← 技能定义
```

各司其职：

| 存储 | 用途 | 生命周期 |
|---|---|---|
| block_system `/wem/tasks/` | task 结构化内容（上下文、元信息） | 持久 |
| block_system `/wem/memory/` | agent 长期记忆 | 持久 |
| agent_messages 表 | Focus 模式对话记录 | 按 task_id 持久 |
| TodoStore（内存 + DB） | 当前 task 的步骤清单 | 随 session |
| Free 模式对话消息 | 临时对话上下文 | 对话结束即忘 |

## 4. Task 生命周期

### 状态模型

```
                ┌──────────┐
     create ──→ │  active  │ ←── resume
                └────┬─────┘
                     │ 切换到其他 task / 一轮对话结束
                     ↓
                ┌──────────┐
                │   idle   │ ←── resume
                └────┬─────┘
                     │ agent 标记完成 / 用户指令
                     ↓
                ┌──────────┐
                │ completed│
                └──────────┘
```

状态存在 Document block 的 `properties["status"]`，便于查询过滤。

### 四个阶段

**Generation（创建）**
- Router 分类为 CREATE_TASK → `/wem/tasks/` 下新建 Document
- `properties: { status: "active" }`
- 自动加载为当前上下文

**Routing（路由）**
- Router prompt 包含任务列表及状态
- 四种决策：DIRECT_ANSWER / CREATE_TASK / RESUME_TASK / CONTINUE_TASK

**Management（管理）**
- 切换 task 时自动互转 active ↔ idle
- Agent 通过工具管理：todo_write（步骤）、doc_ops（内容）、task_complete（完成）

**Removal（移除）**
- Agent 调用 task_complete → status = completed
- 全部 todo completed 时自动触发
- Completed task 保留在 /wem/tasks/，可查历史

### 完整流程示例

```
用户: "帮我重构 session 模块"
→ Router: CREATE_TASK: 重构 session 模块
→ 创建 task, status=active
→ Agent 开始工作, todo_write 生成步骤清单
→ UI 右侧: 切换到 TODO 面板

用户: "先从 runtime.rs 开始"
→ Router: CONTINUE_TASK
→ 不切换, 直接继续

用户: "对了, 帮我查一下那个登录 bug"
→ Router: CREATE_TASK: 查登录 bug
→ 当前 task → status=idle
→ 创建新 task, status=active

用户: "继续重构 session"
→ Router: RESUME_TASK: ab5f...
→ 当前 task → status=idle
→ 目标 task → status=active
→ 加载该 task 的上下文
```

## 5. 多模型支持

### ModelRegistry

按角色分发 Provider + 模型：

| 角色 | 用途 | 配置 |
|---|---|---|
| Router | 输入分类（小模型） | `[agent.router]` |
| Worker | 任务执行（大模型） | `[agent]` 默认配置 |

配置示例（wem.toml）：

```toml
[agent]
provider = "openai_compatible"
api_key = "sk-xxx"
base_url = "https://api.example.com/v1"
model = "gpt-4"

[agent.router]
model = "qwen2.5:7b"
base_url = "http://localhost:11434/v1"
```

## 6. Focus 模式上下文管理

### 上下文窗口布局

```
┌─────────────────────────────────────┐
│ System Prompt                        │
│   ├─ soul.md（人格）                  │
│   ├─ Tool descriptions               │
│   └─ Task context（task 文档导出）     │
├─────────────────────────────────────┤
│ Summary（早期对话的压缩摘要）          │
├─────────────────────────────────────┤
│ Recent Messages（最近 N 轮对话）       │
│   ├─ User/Assistant messages         │
│   └─ Tool calls & results            │
└─────────────────────────────────────┘
```

### 分层压缩

```
第 1 层：截断过长的 tool result（零成本）
         ↓ 仍然超限
第 2 层：LLM 摘要早期对话
         摘要写回 task Document 的"历史"区域
         ↓ 仍然超限
第 3 层：只保留 task context + summary + 最近 2 轮
```

### Resume 流程

```
1. 读取 task Document → markdown 导出作为 system prompt
2. 从 agent_messages 加载该 task 的历史消息
3. 如果历史超限 → ContextManager 自动压缩
4. 注入上下文 → 开始对话
```

## 7. 已实现模块

| 模块 | 文件 | 说明 |
|---|---|---|
| ModelRegistry | `agent/model_registry.rs` | 多模型注册与选择 |
| Router | `agent/router.rs` | 小模型路由分类 |
| ContextLoader | `agent/task_context.rs` | 从 block_system 加载 task 上下文 |
| Wem Workspace | `block_system/service/wem.rs` | /wem 挂载点初始化 + task CRUD |
| Task Tools | `agent/tools/task_ops.rs` | task_list / task_get / task_create |
| Todo Tools | `agent/tools/todo_ops.rs` | todo_write / todo_read（步骤清单） |
| Config | `config.rs` | AgentConfig + RouterConfig |

## 8. 待实现

- [ ] Free 模式 API（chat_free，全局唯一，无 session）
- [ ] Focus 模式 API（chat_focus，session_id = task_id，消息持久化）
- [ ] 模式切换（Free ↔ Focus）
- [ ] Task 状态管理（properties["status"]，active/idle/completed 切换）
- [ ] task_complete 工具（Agent 主动标记完成）
- [ ] CONTINUE_TASK 路由决策
- [ ] Focus 模式上下文压缩 + 摘要回写
- [ ] Focus 模式 Resume（按 task_id 恢复对话）
- [ ] CLI 命令（/task focus <id>, /task free, /task done）
- [ ] CLI UI 适配（Free 显示 Tasks 列表，Focus 显示 Todo 面板）
- [ ] Agent 记忆管理（/wem/memory/ 读写工具）
