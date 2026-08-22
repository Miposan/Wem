# 知识库（block 模型与存储）

> 状态：定稿。2026-08-22 首次成文，吸收 2026-07-31 的块存储重构草案（该草案已随实施完成而删除）。
> 本文档是知识库的实施蓝图；实现与文档冲突时，要么改实现要么改文档并注明原因。

# 定位

知识库是应用无关的块存储基底：笔记、记忆、任务都是它之上的应用，agent 的 doc_read / doc_search 工具也是它的消费者。模型不预设「笔记」语义——块是纯数据结构，结构语义（标题层级、列表嵌套）从数据推导。

## Block 模型：逻辑平铺，索引建树

块的物理存储是平铺的：knowledge_blocks 表一行一个块，没有 parent 外键。树关系（哪个块属于哪个标题下、列表缩进层级）存在 block_tree_index 派生索引表，从内容推导（标题区间、列表的 indent 值），写入时物化、可随时重建。

为什么这样：Markdown 本来就是平铺文本加前缀语义（# 标题、- 缩进）。物理嵌套存储要求搬运子树才能移动块，平铺加索引只需要改索引。块的移动、重排都是位置字段（fractional index）的更新。

## 排序：fractional indexing

块在文档内用分数排序（position.rs，中点法）：两块之间插入新块取两者 key 的中点，不重排兄弟。移动块只改自己的 key。代价是 key 会变长（嵌套插入很深时），中点法在 64 bit 内够用。

## 存储：SQLite 单一真相

SqliteStore（storage/sqlite/，一概念一文件：documents / blocks / position / tree_index / search）实现 DocumentStore 加 BlockStore 契约（trait 在 storage/types.rs）。本地操作直写 SQLite，查询走 SQL 索引，全文搜索走 FTS5 虚拟表（LIKE 兜底）。

存储契约要点：

- 整文档替换（replace_doc_blocks）：TUI 文档视图的原子保存——一次调用替换全部块
- 级联删除：删文档连删块和索引
- 变更通知：StoreEvent（daemon 的 broadcaster 把它推给所有 WS 连接，桌面端文档视图实时刷新）

## Loro CRDT：可选的多端同步

feature = "loro" 启用。LoroBackend 订阅 SqliteStore 的变更流，生成 CRDT update 发给远端；收到远端 update 解析后写回 SQLite。SQLite 始终是本地权威，Loro 是同步插件——坏了删同步状态重放即可，不碰权威数据。

这个分层（权威 + 派生同步）服务于移动端 local-first 加云同步的规划：移动端本地有自己的 SQLite，同步冲突由 CRDT 合并。

## 待完成（来自旧草案的 TODO）

- Loro 后端的 indent 同步模型待按平铺结构重构（旧模型的 Child 语义已移除，同步侧还没跟上）
- 块的树关系同步：block_tree_index 是本地派生，多端的树关系一致性依赖内容同步后各自重建
