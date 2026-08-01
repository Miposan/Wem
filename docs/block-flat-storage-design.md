# 块存储架构重构：逻辑平铺 + 索引建树

> 状态：**草案，待评审**
> 作者：Mipo
> 日期：2026-07-31
> 影响范围：wem-kernel（存储/模型/API）、wem-cli（终端）、wem-web（编辑器）
> 关联：块系统定位（应用无关的知识管理基底）

---

## 1. 背景与动机

### 1.1 现状

Wem 的文档内容是**物理块树**：`knowledge_blocks` 表有 `parent_block_id` 列，块之间是真实父子关系（heading/list 作为容器，块可嵌块）。前端据此构建物理树渲染，终端据此递归显示。

### 1.2 问题

物理树带来的复杂度与 Markdown 语义冲突：

1. **与 Markdown 双向映射有损**：Markdown 是线性流 + 标记表达结构（`#` 标题、`-` 列表、缩进嵌套）。物理树导成 Markdown 要处理嵌套，Markdown 导回要重建树，来回有损。
2. **编辑负担**：用户要处理"这块属于谁"的嵌套心智，缩进/反缩进/拖拽定位全是复杂度。
3. **数据不干净**：树是"渲染层结构"，不该占用存储层。物理树把派生结构固化成了权威数据。
4. **一个存储多视图难**：笔记用大纲、记忆用引用网络、任务用清单——物理树锁死了单一视角。

### 1.3 参考验证：SiYuan

调研 SiYuan（5 年成熟实践）确认了这个方向可行：

- **权威数据**：`.sy` 文件 = 块有序序列，标题子块不物理存储
- **标题子块推导**：`HeadingChildren` 算法——标题之后到下一个同级/更高级标题之前的连续块区间，运行时遍历收集
- **SQL 索引**：写入时把推导结果**物化**到 `blocks` 表的 `parent_id`/`hpath`/`sort`，带索引，查询走索引
- 关键：**权威平铺 + 派生索引可重建**，编辑改权威，查询走索引

---

## 2. 目标架构

```
┌───────────────────────────┐     ┌──────────────────────────┐
│  知识库权威表（平铺）       │     │  派生索引表（写入时物化）    │
│  knowledge_blocks         │     │  block_tree_index        │
│                           │     │                          │
│  block_id   (PK)          │ ──→ │  block_id  (PK)          │
│  doc_id                   │     │  parent_id               │
│  sort       顺序          │     │  level     标题层级       │
│  block_type               │     │  hpath     /A/A.1       │
│  content                  │     │                          │
│  properties 语义/level     │     │  （可从权威表重建，非权威）│
│  indent     列表缩进       │     └──────────────────────────┘
│  ref_id / 时间戳 / author │
└───────────────────────────┘
        ▲ 编辑改这里（简单）
        │
        └─ 写入时：重算派生索引（块增删改/排序变化）
        └─ 索引损坏：从权威表全量重建
```

**核心原则**：
1. **存储平铺**：块按 `sort` 顺序平铺，无物理父子。`indent` 只记录列表缩进（Markdown 语义）。
2. **索引派生**：树关系（标题子块、列表嵌套）由派生索引表达，写入时物化，可重建。
3. **编辑简单、查询快、一致可恢复**。

---

## 3. 数据模型

### 3.1 权威表 `knowledge_blocks`（改造）

```sql
CREATE TABLE IF NOT EXISTS knowledge_blocks (
    block_id   TEXT PRIMARY KEY,
    doc_id     TEXT NOT NULL,
    block_type TEXT NOT NULL,          -- markdown 语法结构类型
    content    TEXT,
    properties TEXT NOT NULL DEFAULT '{}',  -- 语义属性：level/checked/language/emoji
    ref_id     TEXT,                   -- 资源引用块用
    sort       TEXT NOT NULL DEFAULT 'a0',  -- 顺序（线性，唯一事实）
    indent     INTEGER NOT NULL DEFAULT 0,  -- 列表缩进级别（Markdown 语义）
    created    TEXT NOT NULL,
    modified   TEXT NOT NULL,
    author     TEXT NOT NULL DEFAULT 'system'
);
```

**移除**：`parent_block_id` 列
**新增**：`indent`（列表嵌套用）
**保留**：`sort`（线性顺序，替代原 position 的父子内排序，改为文档级全局顺序）

### 3.2 派生索引表 `block_tree_index`（新）

```sql
CREATE TABLE IF NOT EXISTS block_tree_index (
    block_id  TEXT PRIMARY KEY,
    parent_id TEXT,                    -- 推导的父块（标题/上级列表项），根级为 NULL
    level     INTEGER NOT NULL DEFAULT 0,  -- 标题层级（1-6）或列表嵌套深度
    hpath     TEXT NOT NULL DEFAULT ''    -- 人类路径，如 /A/A.1
);
CREATE INDEX idx_block_tree_parent ON block_tree_index(parent_id);
```

**性质**：纯派生，任何时候可从 `knowledge_blocks` 全量重建。不参与编辑。

### 3.3 Block 领域模型

```rust
pub struct Block {
    pub block_id: String,
    pub block_type: BlockType,
    pub properties: BlockProperties,   // 含 level、checked 等语义
    pub content: Option<String>,
    pub ref_id: Option<String>,
    pub indent: u32,                   // 列表缩进（新增，替代 parent_block_id）
    pub doc_id: String,
    pub created: String,
    pub modified: String,
    pub author: String,
}

// 派生索引视图（供查询/渲染树，非权威）
pub struct BlockTreeIndex {
    pub block_id: String,
    pub parent_id: Option<String>,
    pub level: u32,
    pub hpath: String,
}
```

---

## 4. 推导算法（索引层建树）

写入时对受影响文档重建派生索引。三种推导规则：

### 4.1 标题区间（Heading Children）——SiYuan 算法

```
对文档块按 sort 遍历：
  遇到 heading(level=L) 块 → 后续块收集为它的子块
  直到遇到 heading(level<=L) → 停止
  该区间内所有块的 parent_id = 该 heading
```

```
[heading L1 "A"]        parent=NULL
[paragraph "内容1"]     parent=A
[heading L2 "A.1"]      parent=A
[paragraph "内容2"]     parent=A.1
[heading L1 "B"]        parent=NULL
[paragraph "内容3"]     parent=B
```

折叠 A = 折叠 A 到 B 之前的区间。移动 A = 移动该区间。

### 4.2 列表缩进（List Indent）

```
对文档块按 sort 遍历，维护当前列表上下文栈：
  遇 list_item(indent=i)：
    若 i > 栈顶的 indent → 它是栈顶的子项
    若 i <= 栈顶 indent → 弹出栈直到 indent < i，成为新栈顶的子项
```

```
[indent=0 "第一项"]   parent=NULL
[indent=1 "子项1"]    parent=第一项
[indent=2 "孙项1"]    parent=子项1
[indent=1 "子项2"]    parent=第一项
[indent=0 "第二项"]   parent=NULL
```

### 4.3 普通块

非标题、非列表子项的块 → `parent_id=NULL`（根级）。

### 4.4 重建时机

块**增/删/改/排序变化**时，对该块所属**整篇文档**重算派生索引（文档级重建，个人知识库规模一次 O(n) 扫描可接受）。

---

## 5. 块类型与语义的边界

| 想表达 | 块类型（markdown 语法） | 语义（properties） |
|--------|------------------------|-------------------|
| 标题 | `heading` | `{level: 2}` |
| 待办 | `list_item` | `{checked: false}` |
| 代码 | `code_block` | `{language: "rust"}` |
| 提示 | `blockquote` 或扩展 | `{callout: "💡"}` |
| 任务卡 | `paragraph` | `{role: "task", priority: "high"}` |

- 块类型 = Markdown 语法结构（"长什么样"），保证无损双向映射
- properties = 语义（"是什么"），任意标注，索引层可按语义建树

---

## 6. API 变化（wem-daemon ws.rs）

### 6.1 `blocks.create`

```jsonc
// 现在（有 parent，物理树）
{ "doc_id": "...", "block_type": "paragraph", "content": "...", "parent_block_id": "..." }

// 改为（线性 + indent）
{ "doc_id": "...", "block_type": "paragraph", "content": "...",
  "after": "block_id",    // 可选：插到某块后
  "before": "block_id",   // 可选：插到某块前
  "indent": 0 }           // 列表缩进
```

### 6.2 `blocks.move`

```jsonc
// 现在：after/before/parent 三选一（含 Child）
// 改为：after/before（线性排序）+ indent（列表缩进）
{ "doc_id": "...", "block_id": "...",
  "after": "sibling_id",   // 或 before
  "indent": 1 }
```

去掉 `MoveTarget::Child`，保留 `Before`/`After`（线性），列表嵌套用 `indent`。

---

## 7. 分阶段实施

| 阶段 | 范围 | 内容 | 验证 |
|------|------|------|------|
| **1** | 后端数据层 | schema 改造 + 迁移 + 模型 + store 重写 + 派生索引重建 | CLI + verify-blocks-rpc.mjs |
| **2** | 后端 API | ws.rs 的 blocks.create/move 语义调整 | verify 脚本 |
| **3** | 终端 TUI | docs.rs / main.rs 块树改推导显示 | cargo run 实测 |
| **4** | 前端编辑器 | 类型 + blockTree + 编辑器操作 | Electron 实测 |

每阶段独立可验证，阶段 1 不破坏现有 API（先加索引表，后端内部切换，API 层暂兼容）。

---

## 8. 数据迁移

1. **新库**：直接建新 schema
2. **已有库**（有 `parent_block_id` 数据）：
   - `ALTER TABLE` 加 `indent` 列（默认 0）
   - 从现有 `parent_block_id` + `position` 反推排序/缩进：
     - 保留 `sort`（迁移时按物理树先序遍历重排）
     - 列表缩进从原树深度推导
   - 重建 `block_tree_index`

迁移逻辑在 `repo/init.rs` 或独立迁移脚本，按 schema 版本判断。

---

## 9. 风险与取舍

| 风险/取舍 | 说明 | 对策 |
|-----------|------|------|
| 前端编辑器改动大 | 拖拽/折叠/缩进都依赖物理树 | 阶段 4 单独做，先保 API 兼容 |
| 已有数据迁移 | 原物理树数据需反推 | 迁移脚本 + 全量重建索引 |
| 折叠"章节"是区间操作 | 移动/折叠 = 连续块范围，非物理子树 | 明确区间语义（Markdown 编辑器同款） |
| 放弃"任意块嵌块" | Notion 式 toggle 内嵌多块不做 | 用 properties 结构化或引用替代 |
| 文档间仍用树 | 本文只改**文档内容**，`documents.parent_doc_id` 保持（导航骨架） | 不触碰文档层 |

---

## 10. 开放问题

1. **块内多行**：`Shift+Enter` 块内换行——渲染时多行块如何显示/折叠？（可能影响"每块一行"渲染模型）
2. **排序粒度**：`sort` 用字符串中点法（`a0`/`a0a0`）还是整数重排？（中点法无需重排但会溢出，需定期归一化）
3. **派生索引增量 vs 全量**：写入时对整篇文档重建（简单）vs 增量维护（高效）——先全量，数据量大再优化
4. **前端拖拽语义**：拖到标题下方 = 进标题区间；拖到列表项下方 = 变子项（indent+1）。交互细节待定。

---

## 附：SiYuan 参考

- `kernel/treenode/heading.go:119` — `HeadingChildren`（标题子块推导）
- `kernel/treenode/heading.go:148` — `HeadingParent`（块的父标题）
- `kernel/sql/database.go:818-856` — SQL 索引写入时物化 `parent_id`
- `kernel/sql/database.go:123` — `blocks` 表含 `parent_id`/`hpath`/`sort`
