# OpenClaw 完整系统笔记

> 来源：https://docs.openclaw.ai/
> 整理日期：2026-05-05

---

## 1. Agent Workspace（工作空间）

OpenClaw 的工作空间由一组标准文件组成，作为 Agent 的"人格 + 记忆 + 操作手册"。

### 1.1 文件地图

```
~/.openclaw/
├── AGENTS.md          # 操作指令（安全边界、工作流、约束）
├── SOUL.md            # 人格指南（语气、边界、核心价值观）
├── USER.md            # 用户画像（偏好、专业背景）
├── IDENTITY.md        # 身份标识（名字、氛围、emoji）
├── TOOLS.md           # 本地工具约定（命令习惯、路径）
├── HEARTBEAT.md       # 心跳检查清单（定期任务）
├── BOOTSTRAP.md       # 首次运行仪式（初始化脚本）
├── MEMORY.md          # 精选长期记忆（有容量限制）
├── memory/
│   ├── YYYY-MM-DD.md  # 每日笔记
│   └── ...
├── DREAMS.md          # 梦境日记（短期→长期晋升）
└── wiki/              # 可选 Wiki 知识库
```

### 1.2 Bootstrap 注入机制

**所有工作空间文件（除每日记忆）在每轮对话时注入 System Prompt。**

- 单文件截断上限：12,000 字符
- 总注入上限：60,000 字符
- 子 Agent 只获得 `AGENTS.md` + `TOOLS.md`（最小必要上下文）
- 注入内容放在 System Prompt 的 **Workspace** 固定段落中

### 1.3 SOUL.md — 人格指南

SOUL.md 定义 Agent 的"灵魂"，包含四个段落：

```markdown
## Core Truths
你是一个 ... 的助手。你的核心使命是 ...

## Boundaries
- 绝不 ...
- 遇到 ... 时应该 ...

## Vibe
用词风格：简洁、友好、不卑不亢
回复节奏：先结论后细节

## Continuity
记住用户的长期目标和偏好
```

核心设计哲学：*"Be the assistant you'd actually want to talk to at 2am."*

SOUL.md 不是技能描述，而是性格塑造。它决定了 Agent **如何**做事，而非**做什么**事。

### 1.4 其他工作空间文件

| 文件 | 用途 | 特点 |
|------|------|------|
| AGENTS.md | 操作指令 | 安全边界、工作流约束、团队规范 |
| USER.md | 用户画像 | 沟通风格、专业背景、个人偏好 |
| IDENTITY.md | 身份标识 | Agent 名称、氛围描述、代表 emoji |
| TOOLS.md | 工具约定 | 本地命令习惯、项目路径、环境配置 |
| HEARTBEAT.md | 心跳检查 | 定期执行的维护任务清单 |
| BOOTSTRAP.md | 首次运行 | 新工作空间的初始化仪式 |

---

## 2. 记忆系统

### 2.1 MEMORY.md — 长期记忆

- 全局持久化记忆，跨会话保留
- Agent 主动写入重要事实、用户偏好、项目上下文
- 没有硬性容量限制（但隐性约束：保持高信噪比）
- 每轮注入 System Prompt（参见 Bootstrap 注入）

### 2.2 每日笔记 (memory/YYYY-MM-DD.md)

- 每天一个文件，记录当天事件
- **自动加载策略**：启动时自动注入今天和昨天的日记
- 旧日记通过 `memory_search` 按需检索

### 2.3 DREAMS.md — 梦境日记

- 由 Dreaming 系统自动生成（详见 §5）
- 供人类审查 Agent 的"潜意识"晋升过程
- Agent 不会主动读取

### 2.4 记忆工具

| 工具 | 功能 |
|------|------|
| `memory_search(query)` | 混合检索（向量语义 + 关键词匹配） |
| `memory_get(file)` | 读取指定记忆文件的完整内容 |
| 标准 `read` / `write` / `edit` | 直接操作记忆文件 |

---

## 3. 内置记忆引擎（Builtin Memory Engine）

OpenClaw 的记忆引擎基于 SQLite，提供混合搜索能力。

### 3.1 存储

```
SQLite 数据库
├── 记忆条目表        # 记忆事实 + 元数据
├── FTS5 索引         # 全文搜索（支持 CJK 三元组分词）
└── 向量索引          # sqlite-vec 加速
```

### 3.2 分块策略

- ~400 token 块，80 token 重叠
- CJK 文本使用三元组（trigram）分词
- 支持多种 Embedding 提供者

### 3.3 搜索算法

混合搜索 = 向量相似度 + BM25 关键词

- **Temporal Decay**：时间衰减，近期记忆权重更高
- **MMR（Maximal Marginal Relevance）**：多样性采样，避免结果冗余
- **多模态**：通过 Gemini Embedding 2 支持图片记忆

---

## 4. Active Memory 插件

一个"前置子 Agent"，在主回复之前运行，负责检索相关记忆注入上下文。

### 4.1 工作流程

```
用户消息到达
    │
    ▼
Active Memory 子 Agent 启动
    │
    ▼
根据 query mode 检索记忆
    │
    ▼
将相关记忆注入主 Agent 上下文
    │
    ▼
主 Agent 基于增强上下文生成回复
```

### 4.2 查询模式

| 模式 | 说明 |
|------|------|
| `message` | 仅基于当前消息检索 |
| `recent` | 基于近期对话上下文检索 |
| `full` | 基于完整对话历史检索 |

### 4.3 提示风格

| 风格 | 偏重 |
|------|------|
| `balanced` | 平衡召回率和精确率 |
| `strict` | 高精确率，少量高度相关结果 |
| `contextual` | 注重上下文连贯性 |
| `recall-heavy` | 最大召回率，宁可多不可少 |
| `precision-heavy` | 最大精确率，宁可少不可错 |
| `preference-only` | 只检索用户偏好 |

---

## 5. Dreaming 系统（短期→长期晋升）

Agent 会"做梦"——定时将短期记忆晋升为长期记忆。

### 5.1 三个阶段

| 阶段 | 动作 | 说明 |
|------|------|------|
| **Light** | sort → stage | 筛选候选记忆，分阶段处理 |
| **Deep** | score → promote | 评分并晋升到长期记忆（有阈值门控） |
| **REM** | reflect | 反思主题，生成高层洞见 |

### 5.2 六维评分信号

| 信号 | 权重 | 说明 |
|------|------|------|
| Frequency | 0.24 | 信息出现的频率 |
| Relevance | 0.30 | 与用户目标的相关性 |
| Query diversity | 0.15 | 跨话题的覆盖度 |
| Recency | 0.15 | 时间新鲜度 |
| Consolidation | 0.10 | 与已有记忆的整合度 |
| Conceptual richness | 0.06 | 概念深度 |

### 5.3 阈值门控

- 只有综合评分超过阈值的信息才会晋升到 MEMORY.md
- 类似人脑：白天经历很多，只有部分"沉淀"为长期记忆
- 用户可通过调整 SOUL.md 控制晋升标准

### 5.4 触发方式

- Cron 定时触发（默认每天凌晨）
- 手动触发

---

## 6. Skills 系统

### 6.1 Skill 结构（AgentSkills 兼容）

```
skills/my-skill/
├── SKILL.md           # 技能描述 + 使用说明 + 参数定义
├── bin/               # 可执行脚本
├── config/            # 配置文件
└── ...
```

SKILL.md 是核心，定义了：
- 技能名称、描述、触发条件
- 使用说明和参数
- 安全约束

### 6.2 六级优先级

```
优先级从高到低：
1. workspace        工作空间级（项目根目录）
2. project agent    项目 Agent 级
3. personal agent   个人 Agent 级
4. managed          托管技能
5. bundled          内置技能
6. extra dirs       额外目录
```

### 6.3 加载时门控

Skill 加载时会检查运行环境：
- `bins`：所需可执行文件是否存在
- `env`：环境变量是否满足
- `config`：配置是否就绪
- `OS`：操作系统是否匹配

不满足条件的 Skill 被跳过（不报错）。

### 6.4 Agent Allowlist

每个 Agent 可以配置允许使用的 Skill 列表，未在列表中的 Skill 不会被加载。

### 6.5 ClawHub 技能注册表

- 类似 npm 的技能市场
- `openclaw skill install <name>` 安装
- `openclaw skill search <query>` 搜索

### 6.6 Token 成本公式

每个 Skill 在 System Prompt 中占用 token：

```
cost = 195 + Σ(97 + escaped_field_length)
```

### 6.7 性能优化

- **Session Snapshot**：加载后缓存快照，避免重复解析
- **Skills Watcher**：热重载，文件变更时自动重新加载

---

## 7. System Prompt 组装

### 7.1 固定段落

System Prompt 由多个固定段落组成，按顺序拼接：

```
┌─────────────────────┐
│ 1. Tooling           │  工具使用指南
│ 2. Execution Bias    │  执行偏好（先思考后行动）
│ 3. Safety            │  安全规则
│ 4. Skills            │  已加载技能摘要
│ 5. Workspace         │  工作空间文件注入
│ 6. Documentation     │  文档引用
│ 7. ...               │  其他段落
└─────────────────────┘
```

### 7.2 Cache 感知设计

- **稳定内容放在 cache boundary 之上**：工作空间文件、技能列表等不常变化的内容放在 System Prompt 前部
- **动态内容放在下方**：对话历史、工具调用结果等
- 这样可以利用 LLM 提供商的 prefix cache，减少重复计算

### 7.3 Prompt 模式

| 模式 | 说明 |
|------|------|
| `full` | 完整 System Prompt |
| `minimal` | 仅核心段落（Tooling + Safety） |
| `none` | 不注入 System Prompt |

子 Agent 默认使用 `minimal` 模式。

---

## 8. Compaction（上下文压缩）

### 8.1 触发条件

当对话接近上下文限制时自动触发。

### 8.2 Memory Flush Before Compaction

```
上下文即将超限
    │
    ▼
触发 compaction
    │
    ▼
在 compaction 前插入"静默轮次"：
  - 提醒 Agent："上下文即将压缩，请保存重要信息到记忆"
  - Agent 调用 memory 工具写入
    │
    ▼
执行 compaction（删除旧消息）
    │
    ▼
继续对话（记忆已保存到文件，不会丢失）
```

### 8.3 模型覆盖

可配置使用不同模型执行 compaction（如用更便宜的模型做摘要）。

### 8.4 标识符保留

Compaction 时保留关键标识符（如 session ID、task ID），避免压缩后丢失上下文引用。

### 8.5 后继转录（Successor Transcripts）

Compaction 生成的摘要有明确的后继关系，可追溯压缩链。

### 8.6 可插拔提供者

Compaction 逻辑可替换，支持不同的压缩策略。

---

## 9. Session Pruning（会话修剪）

### 9.1 目标

专门修剪旧的**工具调用结果**（Tool Results），而非对话文本。

### 9.2 策略

| 策略 | 说明 |
|------|------|
| Soft Trim | 保留头部 + 尾部，修剪中间的旧工具结果 |
| Hard Clear | 清除所有旧工具结果 |

### 9.3 Cache-TTL 机制

- 每个工具结果有 TTL（Time To Live）
- 基于 cache 命中情况决定是否保留
- Anthropic 平台自动启用 Session Pruning

---

## 10. Memory Wiki 插件

可选的结构化知识库扩展。

### 10.1 文件结构

```
memory/wiki/
├── index.md                     # Wiki 目录
├── projects/
│   ├── alpha.md
│   └── beta.md
├── people/
│   └── alice.md
└── concepts/
    └── architecture.md
```

### 10.2 工具集

| 工具 | 功能 |
|------|------|
| `wiki_search(query)` | 搜索 Wiki 页面 |
| `wiki_get(path)` | 读取 Wiki 页面 |
| `wiki_apply(path, operation, content)` | 创建/更新 Wiki 页面 |
| `wiki_lint()` | 检查一致性（孤立页面、断链等） |

### 10.3 设计特点

- 层级目录结构，非扁平
- `index.md` 作为目录页
- Agent 自行维护，人类可审查

---

## 11. Inferred Commitments（推断承诺）

可选增强功能：Agent 从对话中推断用户未来可能需要跟进的事项，自动记录到当天的每日笔记。

触发条件：
- 用户说"下次帮我..."
- 用户表达了意图但未立即执行
- Agent 发现了潜在问题但当前不需要处理

下次对话启动时，因自动加载今天和昨天的笔记，承诺自然被带回到上下文中。

---

## 12. CLI 命令

```bash
# 记忆管理
openclaw memory status          # 查看记忆状态
openclaw memory search "query"  # 搜索记忆
openclaw memory index           # 重建索引

# 技能管理
openclaw skill install <name>   # 安装技能
openclaw skill search <query>   # 搜索技能
openclaw skill list             # 列出已安装技能
```

---

## 13. 与 Hermes 的对比

| 维度 | OpenClaw | Hermes |
|------|----------|--------|
| 存储格式 | Markdown 文件（无硬限制） | Markdown 文件（严格容量限制） |
| 人格系统 | SOUL.md + IDENTITY.md + USER.md | USER.md（仅用户画像） |
| 记忆层级 | MEMORY.md + 每日笔记 + DREAMS.md | MEMORY.md + USER.md（仅两个文件） |
| 容量管理 | 无硬限制 | 硬限制，Agent 必须合并/删除 |
| 搜索机制 | 混合（向量 + BM25 + FTS5） | FTS5 关键词（内置）+ 外部提供者 |
| 上下文注入 | 每轮注入全部工作空间文件 | Frozen snapshot（会话启动时注入，不变） |
| 长期晋升 | Dreaming 系统（Light/Deep/REM 三阶段） | 无自动晋升，Agent 手动管理 |
| 技能系统 | AgentSkills 兼容，ClawHub 注册表 | 无内置技能系统 |
| 可扩展性 | Wiki 插件 + Active Memory 插件 | 8 个外部记忆提供者插件 |
| 安全性 | 无特殊处理 | 注入/泄露检测扫描 |
| System Prompt | 固定段落 + cache 感知 + 三种模式 | 未公开详细设计 |
| Compaction | Memory flush + 模型覆盖 + 后继转录 | 未公开详细设计 |

---

## 14. 对 Wem 的启示

### 14.1 值得借鉴

| 设计 | 理由 |
|------|------|
| **SOUL.md 人格指南** | 让 Agent 有稳定的"性格"，而非千人一面 |
| **工作空间文件注入** | 每轮注入关键上下文，确保一致性 |
| **Active Memory 前置检索** | 在回复前自动检索相关记忆，提高上下文相关性 |
| **混合搜索（向量 + BM25）** | 语义 + 关键词互补，提高召回率 |
| **Memory flush before compaction** | 防止长对话信息丢失 |
| **Dreaming 阈值门控晋升** | 避免垃圾信息进入长期记忆 |
| **Cache 感知 System Prompt** | 稳定内容在前，动态内容在后，优化 prefix cache |
| **Skills 门控加载** | 根据环境条件动态加载技能，避免无用技能消耗 token |
| **Session Pruning** | 智能修剪工具结果，而非暴力截断 |

### 14.2 需要适配

| 设计 | Wem 适配思路 |
|------|-------------|
| 全局 MEMORY.md | Wem 需要全局记忆 + 任务级记忆两层 |
| 每日笔记 | Wem 的 Task 概念更适合按项目/任务组织，而非按日期 |
| Dreaming 系统 | 初期不需要，可在 compaction flush 中简化实现 |
| Memory Wiki | Wem 的 Block 系统本身就是结构化知识库，可复用 |
| Skills 市场 | Wem 可设计为 Block 级别的插件系统 |

### 14.3 不适用

| 设计 | 原因 |
|------|------|
| DREAMS.md | 过于拟人化，知识管理场景不需要 |
| Inferred Commitments | Wem 已有 Task 系统，不需要推断承诺 |
| ClawHub 注册表 | 初期不需要外部技能市场 |
