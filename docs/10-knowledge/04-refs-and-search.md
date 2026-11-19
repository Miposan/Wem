# 引用与搜索

笔记的价值一半在内容，一半在内容之间的连线：这一块引用了那一块、这个概念在哪些文档里被提起、哪段文字在哪篇里出现过。连线分两种：引用是精确的、显式的，搜索是模糊的、全文的；此外还要能按属性值找块。三个能力都建在派生表上（refs / fts / attributes），原理相同：写入路径维护，查询路径只读表。

## 一、引用

### 书写形式

引用用 markdown 生态的 wiki 链接语法（Obsidian 同款），三种形态：

```
[[文档名]]                  引用整篇文档
[[文档名#标题]]             引用文档里的一个标题块（# 可级联：#一级标题#二级标题）
[[文档名#标题|显示文字]]     同上，引用处显示自定义文字
```

真实的 content 例子：

```
这个结论依赖实验设计，见 [[实验设计#变量控制|实验设计]] 一节。
```

- 文本里只有人可读的**名字**，没有任何 ID：块 ID 是数据库层的概念，永不进 markdown 文本；
- 显示文字省略时，渲染层显示名字本身；链接可点击，跳到目标文档（滚动到标题、高亮）；
- 引用可以出现在任何有 content 的块里，因为引用是行内语法，不是块类型。块级的「整块引用」用 document_ref 块（ref_id 指向整篇文档）。

### 名字解析

解析在写入路径：Update 事务内，content 变化时用同一个解析器扫描全文，产出「引用集合」。每个引用先做名字解析，再写 refs 行：

```
[[文档名]]        → 按标题查 knowledge_documents → doc_id
[[文档名#标题路径]] → 先解析到文档，再在该文档的块树里沿标题路径找到 heading 块 → block_id
解析失败（名字不存在、标题路径走不通）→ 照样记录（def 留空，显示文字保留）
```

重名处理：文档标题不唯一时，解析取「最近修改的匹配」，并把重名情况记进 refs 行的标记位，维护面板据此列出「指向不明确的引用」，用户改名字或改成更长的路径（[[文件夹/文档名]] 前缀）消歧。

refs 行存两样东西：**名字快照**（写入时的原始引用串，含路径与显示文字）和**解析结果**（def_doc_id / def_block_id，可能为空）。两者分开的理由是名字引用的两个关键性质都依赖它：

- **抗改名**：目标文档改标题后，旧名字按「名字快照里的路径 + 目标还在」重解析。文档改名视为「同一篇文档换了标题」，refs 行的 def 指向不变（ID 稳定），引用文本里的旧名字在下次全文重解析或维护命令时批量更新为新名字，引用因此自动跟随改名（Obsidian 同款行为）。标题块的文字改了同理。
- **失效即终态**：目标文档被删，重解析找不到目标，def 清空、渲染显示失效样式。后来又建了同名的新文档也不自动恢复：新文档是新 ID，旧引用保持失效，由用户手动改一次引用（或跑维护命令重解析）接管。失效不会悄悄指向别的块，这是「ID 永不复用」在引用面的体现。

差集规则（Update 时维护 refs 行）：

```
新集合 = 解析(content) 逐个做名字解析
旧集合 = 该块现有 refs 行
对 (block_id, 引用串) 对去重后：
  新有旧无 → INSERT（名字快照 + 解析结果）
  新旧都有 → UPDATE（解析结果可能变了：改名跟随、失效、恢复）
  新无旧有 → DELETE
```

同一块内对同一引用串的多次出现只记一行，思源的 isRepeatedRef 同款规则。

全库重解析的触发点：文档改名 / 删除 / 移动（目录路径前缀变化影响 [[文件夹/文档名]] 形态的引用）时，对本库含引用的块批量重解析。这是名字引用的代价：ID 引用零维护，名字引用要在结构变化时补一轮解析。规模可控（refs 表反查受影响文档，千篇文档内瞬时）。

### refs 表与查询面

knowledge_refs 在 def_block_id 上带索引。def_* 前缀是被引用方的冗余，反链面板一次查询免 join；思源同样反范式（它的 refs 表带 def_block_parent_id、def_block_path 整组冗余列，kernel/sql/block_ref.go）。

三个查询面：

**反链面板**（被谁引用）：

```sql
SELECT r.block_id, r.doc_id, r.display, b.content
FROM knowledge_refs r JOIN knowledge_blocks b ON b.block_id = r.block_id
WHERE r.def_block_id = ? AND r.ref_type = 'block'
ORDER BY r.doc_id, b.position
```

按文档分组显示（前端渲染）。思源还按「引用方在其文档内的内容顺序」排（GetBacklink2 的 Path 树分组），这里的 (doc_id, position) 排序等价。join 用 position 排序时要留神：position 只在同一父下可比，跨父的排序退化成「先序遍历序」，因此块表按 (doc_id, parent, position) 取全后在内存里排（千行级，瞬时）。

**引用计数**：`SELECT def_block_id, COUNT(*) FROM knowledge_refs GROUP BY def_block_id`，服务文档树角标、删除提示与维护面板。

**文档反链**：`WHERE def_doc_id = ?`，回答「哪些文档提到这篇」，供文档信息面板使用。

**失效检测**：名字引用的失效直接看 def 列（解析结果为空即失效，不需要反连接）：

```sql
SELECT block_id, doc_id, ref_text FROM knowledge_refs
WHERE def_block_id IS NULL AND ref_type = 'block'
```

失效清单进维护面板；「指向不明确」（重名标记位）也在这里列出。删除路径不做引用拦截：要保护的用户看引用计数角标。

### 提及（后期）

提及（mention）是「没引用但提到了」：拿块的标题、命名、别名组成关键词，全文搜出提到它但没连线的块，面板列「可能的关联」。思源的做法（kernel/model/backlink.go 的 buildTreeBackmention）：关键词组 OR 查询 FTS → 候选块读 markdown 二次确认（正则在正文里标记 span）→ 排除自身和已引用。Wem 排后期，思路相同，依赖中文分词先落地（关键词的 FTS 匹配质量直接决定信噪比）。

## 二、搜索

### 现状与第一阶段

现状：FTS5 虚拟表 knowledge_blocks_fts，unicode61 分词（按 Unicode 类别切词，CJK 文本整体成一个 token，中文因此是「按字成串」而不是按词），中文靠 LIKE 兜底（子串匹配，能搜到、无相关性排序、全表扫）。这条主通道加兜底的实现在 `knowledge/storage/sqlite/search.rs` 的 `search_blocks`。

第一阶段维持不动。理由：重构主战场在块树，搜索的正确性不受模型变更影响（索引行按 block_id 关联，块树怎么重排它都成立），搜索面只跟着协议改名对齐。

### 升级方案（第二期实施）

两个升级一起做（都要重建 FTS 表，分开做要重建两回）：

**external content 模式**。FTS 表不再复制一份正文，直接挂主表行：

```sql
CREATE VIRTUAL TABLE knowledge_blocks_fts USING fts5(
    content,                                  -- 只有需要索引的列
    content='knowledge_blocks',               -- 正文在主表
    content_rowid='rowid'                     -- rowid 对齐
);
```

省一半体积（现状 content 列在 FTS 表和 blocks 表各存一份）。代价两条纪律：FTS 行的 rowid 必须与主表严格一致（写入时显式指定）；删主表行前必须先删 FTS 行（顺序反了 FTS 行变孤儿）。思源在 kernel/sql/database.go 的注释里把这两条写成纪律，Wem 沿用。重构后块行增删统一走事务执行器，纪律收敛在一处（维护点矩阵），风险可控。

**中文分词**。jieba-rs 注册为 FTS5 自定义 tokenizer（rusqlite 暴露 C 接口注册入口）：

- 中文按词索引（「架构」是独立 token），短语查询准确、bm25 相关性排序有意义；
- 英文/数字按 unicode61 规则不变（jieba 对混合文本友好）；
- 查询侧归一化（大小写折叠、全半角）在 tokenizer 内做，索引和查询走同一函数，因此不会出现「索引了 A、查询的是 a」。

思源的分词器不可迁移：编译进它 fork 的 sqlite 的 C 代码（siyuan tokenizer，case_insensitive / han_insensitive 选项），且开关参数固化在建表语句，切换分词行为要重建全库（RebuildFTSIndex）。Wem 吸收教训：归一化放 tokenizer 内部（不暴露开关）、繁简折叠（简搜出繁）等真实需求再进 tokenizer，进去也不触发重建（行为版本化在建表时定死一次）。

重建流程（升级实施时一次）：建新 FTS 表 → 全量回填（走 is_indexable 规则）→ 删旧表 → 改名。和 schema 迁移同一个模式。

### 查询语法分级

对齐思源的成熟分级（model/search.go 的 FullTextSearchBlock 按 method 分四支），Wem 落三级：

| 级 | 触发 | 形态 | 说明 |
|---|---|---|---|
| 关键词 | 默认 | blocks.search { query, doc_id?, types?, limit } | query 自动加引号按短语查；doc_id 限定范围；types 过滤块类型 |
| 表达式 | query 以 ':' 开头 | ':content:架构 AND NOT doc:' | FTS5 表达式原样透传（AND/OR/NEAR/列过滤/前缀 *） |
| SQL | blocks.query { sql } | 只读 SELECT | 白名单校验：单语句、SELECT only、强制 LIMIT、表白名单（blocks/refs/attributes），思源 /api/query/sql 同款逃生门 |

分级的意义：普通用户永远用关键词；高级查询（按类型、按属性、跨表 join）用表达式和 SQL 表达，内核不为每种过滤组合开一个 RPC 参数：思源的 fullTextSearchBlock 有十几个可选参数（types/kinds/box/path/match/orderBy/groupBy/…），那是没做逃生门的代价。

### 结果形态

搜索结果行：block_id、doc_id、snippet（命中上下文，FTS5 的 snippet() 函数，高亮标记）、rank（bm25）、块的类型和首行。前端渲染成结果列表，点击跳文档滚动到块。大纲定位（结果在文档树的哪个标题下）前端用已持的块树算，不查库。

## 三、属性查询

custom-* 属性进 knowledge_attributes 表后，属性查询是普通索引查询：

```sql
SELECT block_id FROM knowledge_attributes WHERE name = ? AND value = ?
```

工具面一个 RPC（blocks.by_attribute { name, value, doc_id?, limit }），返回块摘要列表。不进 FTS 路径：属性是精确匹配，不走全文。

块的命名（name）、别名、备注要不要像思源那样拆进属性表？先不。思源拆 name/alias/memo/bookmark 全家（kernel/sql/database.go 的 isAttr 白名单），因为它有成熟的标签、书签、命名面板在消费；Wem 的这些面板还没长出来，属性先留在 properties JSON 里读时解析。有真实查询需求（面板、提及关键词）再提升，表已在，迁移是几行。

## 四、思源参照速查

- **refs 全景**：解析四类来源（block-ref、file-annotation-ref、嵌入引用、AV 内引用），Wem 只做第一类 + document_ref；其余类型等对应功能上线再进 refs 表（ref_type 列已预留）。
- **动态锚文本**：思源在事务 commit 内 refreshDynamicRefTexts，被引块改了标题，引用处的动态锚文本跟着变。Wem 的名字引用天然动态一半：显示文字省略时渲染层显示名字，改名后旧名字由重解析批量更新；显示文字写死的（| 后面那段）是引用方的刻意选择，不跟随。
- **搜索主实现**：model/search.go 的 FullTextSearchBlock（1700 行，四 method 分支 + 类型/路径/属性过滤 + snippet + 五种排序），是 Wem 搜索 RPC 参数设计的参照系。取舍原则：关键词参数不超过五个，其余进表达式/SQL 逃生门。
- **嵌入块**：思源的 NodeBlockQueryEmbed 存 SQL，渲染时执行查询。这是第四期「嵌入块」的思源形态，搜索的 SQL 逃生门是它的前置。

## 设计精华

引用和搜索都是派生数据，区别在维护方向：引用在写入路径同步维护（引用是结构的一部分，改内容时就该更新连线），搜索异步维护也不损失正确性（搜索是缓存）。判断一个派生表走哪条路，看它丢一段数据后用户能不能容忍：反链断线不能忍，搜索慢半拍能忍。
