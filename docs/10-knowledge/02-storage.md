# 存储

块模型定了三份事实：父是谁、排第几、内容是什么。落成表就是七张：两张权威表记事实，五张派生表供查询，索引按查询形态配，旧库的平铺数据还要迁过来一次。建表集中在 `wem-knowledge/src/schema.rs`（各 `CREATE_*` 常量），连接与 PRAGMA 在 `wem-db`，操作分散在 `wem-knowledge/src/storage/sqlite/` 目录，一概念一文件。

## 一、七张表总览

```
权威（不可重建，真相）
├── knowledge_documents      文档树
└── knowledge_blocks         块树

派生（可重建，缓存）
├── knowledge_blocks_fts     全文搜索
├── knowledge_attributes     自定义属性查询
├── knowledge_refs           引用倒排
├── knowledge_assets         资源登记
└── knowledge_asset_refs     块→资源倒排
```

判别一张表是权威还是派生，只有一个问题：「删掉它，我能从哪张表把它算回来？」算不回来的那张是权威。派生表的重建入口是 daemon 的维护命令（全部表一次重算），平时不存在「部分重建」的操作面。

## 二、权威表

**knowledge_documents**，文档树，维持现状：

```
doc_id          TEXT PRIMARY KEY,
title           TEXT NOT NULL DEFAULT '',
icon            TEXT,
parent_doc_id   TEXT,                    -- NULL = 根；外键自引用
file_ids        TEXT NOT NULL DEFAULT '[]',   -- JSON 数组
tags            TEXT NOT NULL DEFAULT '[]',
created         TEXT NOT NULL,
modified        TEXT NOT NULL,
author          TEXT NOT NULL DEFAULT 'system',
permission      TEXT                     -- 预留（r/w/删保护），本期不实做
```

文档树就是这张表的自引用树。现状的级联删除（删文档连带删块）是应用层写的，改为外键保证。

**knowledge_blocks**，块树，改造后：

```
block_id        TEXT PRIMARY KEY,
doc_id          TEXT NOT NULL,
parent_block_id TEXT,                    -- NULL = 文档根直接子块
block_type      TEXT NOT NULL,
content         TEXT,
properties      TEXT NOT NULL DEFAULT '{}',
ref_id          TEXT,
position        TEXT NOT NULL,
created         TEXT NOT NULL,
modified        TEXT NOT NULL,
author          TEXT NOT NULL DEFAULT 'system',
FOREIGN KEY (doc_id) REFERENCES knowledge_documents(doc_id) ON DELETE CASCADE,
FOREIGN KEY (parent_block_id) REFERENCES knowledge_blocks(block_id) ON DELETE CASCADE
```

相对现状的变化：删 indent 列（嵌套由父列表达）、sort 改名 position（语义从全文档线性序收窄为父内兄弟序）、删 block_tree_index 整张表（它的职责被父列取代）。

打开 PRAGMA foreign_keys（连接建立时执行，SQLite 默认关）。两条外键各配 ON DELETE CASCADE：

- 删父块 → 子树在数据库层面一次删干净。应用层不写递归删除，也不可能留下孤儿块（孤儿 = 引用完整性违规，数据库直接拒绝）；
- 删文档 → 它的全部块行随之消失。

外键对写入的约束同时是校验的一部分：Insert 引用不存在的 parent，数据库层面就拒绝（应用层校验先跑、报错更友好，外键是兜底）。

派生表不加外键：它们的完整性靠「同事务维护 + 可重建」保证，加外键反而让重建流程（先清空再回填）多一道手续。这是权威表和派生表在约束上的刻意不对称。

索引三条：

```
CREATE INDEX idx_kblocks_parent_pos ON knowledge_blocks(doc_id, parent_block_id, position);
CREATE INDEX idx_kblocks_doc_type   ON knowledge_blocks(doc_id, block_type);
CREATE INDEX idx_kblocks_modified   ON knowledge_blocks(modified DESC);
```

- 第一条覆盖最热的查询「取某父的子块按序排」，编辑器组树、AI 投影、大纲遍历、广播后的本地对账全是它。三列联合索引让「WHERE doc_id=? AND parent_block_id=? ORDER BY position」免排序扫描；
- 第二条供类型过滤（找全部标题画大纲缓存、找全部 diagram 清点渲染任务）；
- 第三条供最近变更（文档列表的 modified 排序已有同款，保留）。

现状的 idx_kblocks_doc（单 doc_id 列）被第一条左前缀覆盖，删掉。

## 三、查询形态与表的配合

读路径就四种，各自落在哪张表、走哪个索引：

| 查询 | 入口 | 走哪里 |
|---|---|---|
| 整篇块树 | blocks.list | blocks 按 (parent, position) 取全，内存组树 |
| 单块 | blocks.get / 锚点校验 | blocks 主键直查 |
| 大纲 / 折叠区间 | 前端（已持全树） | 内存遍历标题序列，不查库 |
| 反链 / 属性 / 全文 | 专项 RPC | refs / attributes / fts |

两个刻意的不做：

- **不做「按块 ID 单查」之外的单块热路径**：除锚点校验外，读都是整篇取回。一篇文档千行内，整篇取回 + 内存组树是这个规模下的最优解；分页取块（思源 getDoc 的动态加载 mode/size/start/end）是十万行级文档的问题，等真有那种文档再说。
- **不做大纲物化**：现状的 block_tree_index 表（标题区间 + 缩进推导的父级物化）整个删除。大纲是派生视图（标题级别扫描算法），每次需要时内存算，千行内瞬时。

## 四、派生表逐张

派生表的共同纪律：写入路径在同一个数据库事务里维护（维护点见第五节的矩阵）；损坏时全量重建；永远只回答「查得快」，不回答「真相是什么」。

**knowledge_blocks_fts**（FTS5 虚拟表，现状结构保留）：

```
CREATE VIRTUAL TABLE knowledge_blocks_fts USING fts5(
    block_id, doc_id, content,
    tokenize='unicode61'
);
```

只索引有文本内容的类型（`search.rs` 的 `is_indexable`：paragraph、heading、code_block、list_item、callout 标题、table 源码；图片、分割线、纯容器跳过）。维护点：Insert 加行、Update 先删后插（FTS5 无 UPSERT）、Delete 按子树块 ID 删行。升级方案（external content + 中文分词）是第二期决策，结构变更 = 建新表迁数据一次。

**knowledge_attributes**：

```
CREATE TABLE knowledge_attributes (
    block_id TEXT NOT NULL,
    name     TEXT NOT NULL,
    value    TEXT NOT NULL,
    PRIMARY KEY (block_id, name)
);
CREATE INDEX idx_kattrs_name_value ON knowledge_attributes(name, value);
```

从块的 properties JSON 拆 custom- 前缀键值写入（name 不带 custom- 前缀，查询面干净）。维护点：Update 的属性差集（先删该块全部行再回插，一行块的属性行数是个位数，先删后插最简）。消费：「按属性找块」（blocks.by_attribute RPC，第二期）。

**knowledge_refs**（名字引用的快照 + 解析结果）：

```
CREATE TABLE knowledge_refs (
    block_id     TEXT NOT NULL,     -- 引用方
    doc_id       TEXT NOT NULL,
    ref_text     TEXT NOT NULL,     -- 名字快照（写入时的原始 [[...]] 串）
    display      TEXT NOT NULL DEFAULT '',  -- 显示文字（| 后面那段）
    def_doc_id   TEXT,              -- 解析结果：目标文档（解析失败为 NULL）
    def_block_id TEXT,              -- 解析结果：目标块（文档级引用为 NULL）
    ambiguous    INTEGER NOT NULL DEFAULT 0, -- 重名消歧标记（维护面板用）
    ref_type     TEXT NOT NULL DEFAULT 'block',  -- block | doc
    PRIMARY KEY (block_id, ref_text)
);
CREATE INDEX idx_krefs_def ON knowledge_refs(def_block_id);
```

def_* 是被引用方的冗余（反链面板一次查询免 join，思源同款反范式）。维护点：Update content 时的引用差集。消费：反链面板、引用计数、失效检测。

**knowledge_assets** 与 **knowledge_asset_refs**：

```
CREATE TABLE knowledge_assets (
    asset_hash TEXT PRIMARY KEY,    -- SHA-256 十六进制
    name       TEXT NOT NULL,
    ext        TEXT NOT NULL,
    size       INTEGER NOT NULL,
    created    TEXT NOT NULL
);
CREATE TABLE knowledge_asset_refs (
    block_id   TEXT NOT NULL,
    asset_hash TEXT NOT NULL,
    PRIMARY KEY (block_id, asset_hash)
);
CREATE INDEX idx_kasset_refs_hash ON knowledge_asset_refs(asset_hash);
```

资产本体在文件系统（assets/ 目录），这两张表是登记与倒排。功能第三期上线，但表随第一期一起建（空表不花钱，避免第三期动 schema）。

## 五、维护点矩阵

哪个操作维护哪张派生表的哪些行，一张矩阵收口（编辑管道的执行器照此实现，漏一格就是派生表不一致：可重建兜底，但重建是运维动作，不进正常路径）：

| 操作 | fts | attributes | refs | asset_refs |
|---|---|---|---|---|
| Insert | 文本类型加行 | —（custom 属性随块创建写入） | 解析 content 加行 | ref_id 非空加行 |
| Update | content/类型变：先删后插 | 属性差集 | content 变：差集 | ref_id 变：差集 |
| Move | 跨文档：行 doc_id 批量改 | — | — | — |
| Delete | 子树 ID 删行 | 子树 ID 删行 | 子树 ID 删行 | 子树 ID 删行 |
| 文档级（rename 等） | — | — | def_doc 冗余更新 | — |

「—」表示该操作不触碰该表。矩阵里最贵的格子是 Delete 的四连删：一次外键级联删掉 N 行块，派生删除按同一份子树 ID 列表各跑一条 `DELETE ... WHERE block_id IN (...)`，单事务内完成。

## 六、连接与 PRAGMA

daemon 是唯一进程、单写者。连接参数写在 `repo/schema.rs` 的 `PRAGMAS` 常量里，由 `repo/init.rs` 的 `init_connection` 在建立连接时执行：

```
PRAGMA journal_mode = WAL;        -- 读写不互斥（读走快照，写串行）
PRAGMA foreign_keys = ON;         -- 外键级联生效（默认关！）
PRAGMA synchronous = NORMAL;      -- WAL 下的常规档位（FULL 每事务双 fsync，慢一倍）
PRAGMA busy_timeout = 5000;       -- 偶发的锁竞争等一等而不是立刻报错
PRAGMA cache_size = -64000;      -- 页缓存 64 MB（负值以 KiB 计）
```

现状即 WAL。`PRAGMA foreign_keys` 现状已经打开，但表上没有外键约束，两条外键约束是本次新增。备份 = `VACUUM INTO 'backup.db'`（在线快照，不锁写），由维护命令暴露，配合历史快照形成两层找回。

## 七、迁移

现有库里的块是平铺 + indent 模型，迁移一次到位。daemon 启动时对比 PRAGMA user_version，不匹配走迁移、匹配跳过；迁移整体一个事务，中途失败回滚（旧表还在，重试安全）。

步骤（SQLite 改表用「建新表 → 拷数据 → 删旧表 → 改名」，ALTER 加列可以、改外键要走重建）：

1. **建新块表**（上述结构，临时名 knowledge_blocks_new）。
2. **拷贝 + 块树重建**：旧表按 (doc_id, sort) 读出全量块。列表的栈算法（`knowledge/storage/sqlite/tree_index.rs` 同款）重算每个块的父：
   - indent > 0 的 list / list_item 块，挂到它前面最近的 indent-1 同列表块下；
   - 其余块（含全部标题）parent = NULL（文档根）；
   - heading 区间不迁移为父子：标题本来就是叶子，区块保持兄弟。
3. **position 重生成**：每个父节点下，子块按旧 sort 的相对顺序重新生成 a0、a1、a2…（旧 sort 字符串编码的是全文档序，重挂父后相对序仍对；直接沿用会让 key 无谓地长，重新生成一遍更干净，成本是一次 O(n) 扫描）。
4. **删旧表、改名、建索引**。
5. **派生表全量重建**：attributes、refs、asset_refs、fts 从新权威表重算（迁移本来就是重建派生表的最自然时机）。assets 表不动（登记的是文件系统的资产，与块模型无关）。
6. **user_version 写新值，提交**。

迁移样例（平铺 → 树）前后对照：

```
旧（doc_id, sort, indent）:                新（parent_block_id, position）:
list    a0  0                              list    NULL  a0
li      a2  1                              li      list  a0
li      a4  2    ← indent 2                li      li-a2 a0
list    a6  2                              list    li-a2 a1
li      a8  3                              li      list-a6 a0
para    b0  0                              para    NULL  a1
```

正确性用测试保证：构造平铺样例 → 迁移 → 断言树形（父子链）和顺序（每父内相对序不变）。现有数据是开发期测试数据，不考虑回滚到更旧版本的路径。

## 八、思源的反面参照

思源用了四个 SQLite 库：主内容索引（blocks/spans/assets/attributes/refs/FTS）、块定位（blocktrees，块 ID → 物理位置缓存）、历史 FTS、资源内容 FTS，全部是派生，权威在 .sy 文件。它的表一律无类型、无主键、无约束（SQLite 弱类型惯用法），代价体现在它自己的代码里：

- 修复流水线（model/index_fix.go 的 AutoFixIndex）一半工作在清 blocks 表的重复行，另配 GetDuplicatedRootIDs 专门查重；
- 整套「文件系统 ↔ blocktrees ↔ blocks」三方对账（checkIndex），每次同步后跑，空闲时也定期跑；
- FTS 行与主表 rowid 必须严格对齐，先删 FTS 再删主表，靠纪律不靠约束。

Wem 吸收的教训：

- 真实的主键、非空、外键，「重复行」「孤儿行」这类 bug 整类消失；
- 权威只有一份时，对账这个概念不存在：派生表坏了就重建，五张表全量重算比三方对账便宜也可靠得多；
- blocktrees 那张表是「权威在文件、索引在库」结构的补丁（ID → 路径热路径缓存）；权威就在库里时，它整个多余。

代价是思源「删 temp 目录重建全部索引」的自愈能力，换成了「DDL 走版本号、迁移要写对」。后者便宜得多，而且可测试。

## 设计精华

表结构就是「几份事实」的清单：两张权威表各记一份事实（文档树、块树），五张派生表全是「查得快」的缓存。判断一个列该不该加，先问它是事实还是视图：是视图就进派生表或不落库。判断一张表是不是派生，问「删掉它，我能从哪算回来」。设计存储的终点是一张维护点矩阵：每个操作 × 每张派生表，每格要么写明怎么维护、要么写明为什么不碰；空格就是将来数据不一致的地方。
