# Hermes Agent 记忆系统

> 来源：https://hermes-agent.nousresearch.com/docs/user-guide/features/memory
>       https://hermes-agent.nousresearch.com/docs/user-guide/features/memory-providers
>       https://github.com/NousResearch/hermes
> 整理日期：2026-05-05

## 1. 核心理念

Hermes 的记忆设计强调 **有界（bounded）** 和 **精选（curated）**：
- 记忆空间有限，Agent 必须像人类一样"遗忘不重要的事"
- 记忆不是日志，而是 Agent 主动维护的笔记
- 注重缓存效率（frozen snapshot 保全 LLM prefix cache）

## 2. 内置记忆架构

### 2.1 两个文件

```
~/.hermes/
├── MEMORY.md    # Agent 个人笔记（~2,200 字符 / ~800 tokens）
└── USER.md      # 用户画像（~1,375 字符 / ~500 tokens）
```

| 文件 | 用途 | 容量 |
|------|------|------|
| MEMORY.md | Agent 自己的笔记：偏好、惯例、经验教训 | ~2,200 chars (~800 tokens) |
| USER.md | 用户画像：沟通风格、专业背景、偏好 | ~1,375 chars (~500 tokens) |

### 2.2 Frozen Snapshot 模式

这是 Hermes 最关键的设计决策：

```
会话启动
    │
    ▼
读取 MEMORY.md + USER.md → 拍快照
    │
    ▼
快照注入 System Prompt（前缀部分）
    │
    ▼
整个会话期间，记忆内容不变
    │
    ▼
会话结束后，Agent 可通过 memory tool 修改文件
    │
    ▼
下次会话启动时，读取新版本 → 新快照
```

**为什么冻结？**

| 原因 | 说明 |
|------|------|
| LLM Prefix Cache | System prompt 不变 → Anthropic/OpenAI 的 prefix cache 命中率高 → 省 token + 低延迟 |
| 一致性 | 同一会话中 Agent 对用户的理解一致，不会中途"变了个人" |
| 简单性 | 不需要处理会话内记忆变更的同步问题 |

**代价**：会话内的记忆更新只能在下次会话生效。

### 2.3 文件格式

```markdown
[Memory: 72% used | Last updated: 2026-05-05]

§ This user prefers concise responses without markdown headers.
§ Working on a Rust project called "wem" — a knowledge management tool.
§ Always use British English spelling.
§ Prefers `cargo test` over manual testing.
§ ...
```

- 顶行显示使用率 + 最后更新时间
- 条目之间用 `§` 分隔（而不是换行）
- 扁平结构，无层级

### 2.4 容量管理

- **硬限制**：MEMORY.md 2,200 chars，USER.md 1,375 chars
- Agent 达到容量时必须**合并/删除旧条目**才能添加新条目
- Agent 需要自行判断哪些信息更重要（类似人类的遗忘曲线）
- 这迫使 Agent 保持记忆的高信噪比

## 3. Memory Tool（记忆操作工具）

Agent 通过 `memory` 工具操作记忆文件：

### 3.1 操作类型

| 操作 | 语义 | 示例 |
|------|------|------|
| `add` | 追加新条目 | `memory("add", "User prefers dark mode")` |
| `replace` | 替换匹配文本 | `memory("replace", "prefers vim", "prefers nvim")` |
| `remove` | 删除匹配文本 | `memory("remove", "temporary note")` |

### 3.2 子串匹配

`replace` 和 `remove` 基于**子串匹配**：
- 提供 `old_text`，工具在文件中查找匹配的子串
- 找到则执行操作，找不到则返回错误
- 这比行号更稳健（文件格式可能变化）

### 3.3 安全扫描

写入前会扫描内容，拒绝潜在的注入攻击：
- 检测 prompt injection 模式（如 "ignore previous instructions"）
- 检测数据泄露模式（如 URL、API key）
- 确保记忆内容是安全的、不会影响 Agent 行为的

## 4. Session Search（会话搜索）

### 4.1 存储方式

```
~/.hermes/state.db    # SQLite 数据库
├── sessions 表       # 会话元数据
├── messages 表       # 消息内容
└── FTS5 索引         # 全文搜索索引
```

### 4.2 搜索流程

```
用户提问（含历史查询意图）
    │
    ▼
FTS5 全文搜索 → 匹配的会话片段
    │
    ▼
LLM 对搜索结果进行摘要/筛选
    │
    ▼
将相关历史上下文注入当前对话
```

### 4.3 特点

- 不需要向量数据库，纯 FTS5 关键词搜索
- LLM 辅助筛选，提高相关性
- 搜索结果作为临时上下文，不写入记忆文件

## 5. 外部记忆提供者（Memory Providers）

Hermes 支持通过插件接入外部记忆系统，同时**只允许一个外部提供者处于活动状态**。

### 5.1 提供者概览

| 提供者 | 核心机制 | 特色 |
|--------|----------|------|
| **Honcho** | 辩证式用户建模 | 学习用户思考方式，持续精炼用户心理模型 |
| **OpenViking** | 文件系统层级 + 分层加载 | L0（始终加载）→ L1（相关时加载）→ L2（按需搜索） |
| **Mem0** | 服务端 LLM 提取 | 自动从对话中提取/更新/去重记忆事实 |
| **Hindsight** | 知识图谱 + 反思综合 | 图谱推理 + 自动反思（reflect）生成高层洞见 |
| **Holographic** | 本地 SQLite + HRR 代数 | 向量运算记忆编码 + 信任评分机制 |
| **RetainDB** | 混合搜索 + 增量压缩 | BM25 + 向量搜索 + delta 压缩旧记忆 |
| **ByteRover** | 本地优先 CLI 知识树 | 终端内层级知识管理 |
| **Supermemory** | 语义搜索 + 上下文围栏 + 会话图 | 会话关系图谱 + 上下文隔离 |

### 5.2 值得深入研究的提供者

#### OpenViking — 分层加载

```
L0 (always loaded)     全局核心偏好、身份信息        ~200 tokens
L1 (loaded if relevant) 项目上下文、近期任务          ~500 tokens
L2 (search on demand)   历史对话、深层知识           按需检索
```

- 不同层级有不同的加载策略
- 类似 CPU 的 L1/L2/L3 缓存层级
- 适合 Wem：Block 系统天然有层级（全局→工作区→文档→块）

#### Mem0 — 自动提取

- 服务端运行，LLM 自动从对话中提取记忆事实
- 自动去重和更新（如果偏好从"vim"变成"nvim"，自动更新）
- Agent 无需主动管理记忆
- 缺点：依赖外部服务

#### Hindsight — 知识图谱 + 反思

- 记忆存储为知识图谱（实体-关系-实体）
- 定期执行 reflect：分析图谱，生成高层洞见
- 图谱推理可以回答复杂问题（"A 和 B 的关系是什么？"）
- 最接近"真正理解"的记忆系统

### 5.3 提供者接口模式

```
内置记忆（MEMORY.md + USER.md）
    + 外部提供者（provider-specific tools + context injection）
    = 完整记忆体验
```

- 内置记忆始终可用
- 外部提供者添加额外工具（如 `provider_search`, `provider_store`）
- 外部提供者可以自动注入上下文到 system prompt
- 两者是叠加关系，不是替代关系

## 6. 与 OpenClaw 的对比

| 维度 | OpenClaw | Hermes |
|------|----------|--------|
| 存储格式 | Markdown 文件（无限制） | Markdown 文件（严格容量限制） |
| 记忆层级 | MEMORY.md + 每日笔记 + DREAMS.md | MEMORY.md + USER.md（仅两个文件） |
| 容量管理 | 无硬限制 | 硬限制，Agent 必须合并/删除 |
| 搜索机制 | 混合（向量 + 关键词） | FTS5 关键词（内置）+ 外部提供者 |
| 上下文注入 | 每轮读取 | Frozen snapshot（会话启动时注入，不变） |
| 长期晋升 | Dreaming 系统（自动） | 无自动晋升，Agent 手动管理 |
| 可扩展性 | Wiki 插件 | 8 个外部提供者插件 |
| 安全性 | 无特殊处理 | 注入/泄露检测扫描 |

## 7. 对 Wem 的启示

### 7.1 值得借鉴

| 设计 | 理由 |
|------|------|
| **Frozen snapshot** | LLM prefix cache 效率，一致性保证 |
| **容量管理** | 防止记忆膨胀，强制高信噪比 |
| **子串匹配操作** | 比行号/偏移更稳健的编辑语义 |
| **分层加载（OpenViking）** | 不同重要度的信息用不同加载策略 |
| **安全扫描** | 防止记忆注入攻击 |

### 7.2 需要适配

| 设计 | Wem 适配思路 |
|------|-------------|
| 两个固定文件 | Wem 需要全局记忆 + 任务级记忆，文件数量动态 |
| ~800 token 限制 | Wem 的记忆可以更灵活：全局记忆限容量，任务记忆限条目数 |
| FTS5 搜索 | Wem 已有 SQLite，可直接用 FTS5 |
| 外部提供者 | 初期不需要，但设计接口时预留扩展点 |

### 7.3 不适用

| 设计 | 原因 |
|------|------|
| 单文件扁平结构 | Wem 有 Block 系统，天然支持层级 |
| 严格的 ~1300 token 总限制 | 知识管理场景需要更多上下文空间 |
| HRR 代数（Holographic） | 过于实验性 |
| 知识图谱（Hindsight） | 初期过于复杂，后期可考虑 |

### 7.4 Wem 记忆架构初想

结合 OpenClaw 和 Hermes 的优点：

```
全局记忆
├── GLOBAL.md（Hermes 式精选，有容量限制，frozen snapshot 注入）
└── 搜索索引（FTS5，按需检索）

任务记忆
├── per-task MEMORY（OpenClaw 式 Markdown，附在 Task 上）
├── 自动加载当前任务记忆
└── 通过任务 ID 关联

加载策略（OpenViking 分层）
├── L0: 全局记忆（始终加载）
├── L1: 当前任务记忆（相关时加载）
└── L2: 其他任务记忆（搜索时加载）
```
