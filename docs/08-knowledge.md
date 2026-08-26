# 知识库（block 模型与存储）

> 状态：定稿。2026-08-22 首次成文，同日重写为完整版。吸收 2026-07-31 的块存储重构草案（该草案随实施完成已删除）。
> 本文档是知识库的实施蓝图；实现与文档冲突时，要么改实现要么改文档并注明原因。

## 定位：应用无关的存储基底

知识库回答的问题不是「笔记怎么存」，是「结构化内容怎么存」。笔记、记忆、任务都是它之上的应用（block_system_positioning 记录的定位讨论），agent 的 doc_read / doc_search 工具也是它的消费者。模型不预设应用语义——块是纯数据结构，结构含义（标题层级、列表嵌套）从数据推导。

### Block 模型：物理平铺，逻辑建树

最直觉的块存储是嵌套的：每个块有 parent_id，块树直接存成表。Wem 反着做：**knowledge_blocks 表一行一个块，没有 parent 外键**。树关系（这个块属于哪个标题下、列表缩进第几层）存在 block_tree_index 派生索引表——从块内容推导（标题建立区间、列表的 indent 字段算层级），写入时物化、可随时重建。

为什么这么设计（2026-07-31 重构拍板，block-flat-storage 草案的推导）：

**Markdown 本来就是平的。** # 标题、- 缩进都是行前缀语义，物理结构就是平铺文本。嵌套存储要求先把 Markdown 拟合进树——转换有损（不规范的嵌套怎么办），来回转换出 bug。

**移动块的成本天差地别。** 嵌套模型里把一个块（连同子树）移到另一个位置要动所有后代；平铺模型只改这一个块的位置字段。编辑器的拖拽、重排高频操作在平铺上是 O(1)。

**树关系可以推导就不该存储。** parent_id 是内容推导的冗余——标题下面的块自然属于这个标题。存冗余就要维护一致性（移动标题时子块的 parent 全改），推导则永远正确。tree_index 表只是查询优化（物化派生结果避免每次推导），坏了删了重建即可——表头注释明确标了「可重建，非权威」。

### 排序：fractional indexing

块在文档内的顺序用什么表达？自增序号（插入要重排后面全部）、时间戳（同一毫秒冲突）都不行。fractional indexing（position.rs，中点法）：每个块一个字符串 key，两块之间插入新块取两者 key 的中点。

效果：插入和移动只生成一个新 key、只写一行；兄弟顺序由 key 排序天然决定。代价是 key 会随插入深度变长——中点法 64 bit 内支撑几十次连续插入，文档编辑场景够用。

### 存储层：SQLite 权威 + 契约抽象

storage/sqlite/（一概念一文件）实现 DocumentStore 和 BlockStore 两个 trait（契约在 storage/types.rs）：

- documents.rs：文档 CRUD、级联删除
- blocks.rs：块 CRUD、定位创建（「在块 X 之后插入」）、整文档替换（replace_doc_blocks——TUI 文档视图的原子保存，一次调用换掉全部块，中间态不可见）
- position.rs：fractional key 生成
- tree_index.rs：树索引重建
- search.rs：全文搜索（FTS5 虚拟表为主、LIKE 兜底——FTS 对中文分词的兼容性有限，兜底保证搜得到）

设计原则（storage/mod.rs 头注释）：本地操作直写 SQLite、查询走 SQL 索引 O(log n)、变更发 StoreEvent 通知。**StoreEvent 是实时性的基础**——daemon 的 broadcaster 订阅它推给全部 WS 连接，桌面端文档视图实时刷新（另一个端改了文档，你的视图跟着变）。

### Loro CRDT：可选的同步插件

feature = "loro" 启用（编译期开关，不开就没有这段代码）。LoroBackend 订阅 SqliteStore 的变更流，把变更翻译成 CRDT update 发给远端；收到远端 update 解析后写回 SQLite。

架构立场：**SQLite 是本地权威，Loro 是派生的同步通道**。这个分层（而不是「Loro 是存储、SQLite 是缓存」）的理由：CRDT 的合并语义复杂，出问题时（同步 bug、冲突解决不对）删掉同步状态从权威数据重放就能恢复——权威数据从未被 CRDT 内部状态绑架。

服务于移动端规划（local-first + 云同步）：移动端本地有自己的 SQLite，同步冲突由 CRDT 合并解决（mobile_architecture 记录的方向）。多端同时编辑同一文档的场景下，CRDT 的无冲突合并是唯一不用中心仲裁的方案。

### 待完成（继承自旧草案的 TODO，按优先级）

- **Loro 的 indent 同步模型**：块已平铺化（物理无父子），Loro 同步侧还在用旧模型的 Child 语义——平铺重构后同步路径没跟上（loro_backend.rs 的 TODO 标注了三处）
- **树关系一致性**：tree_index 是本地派生，多端同步后各端各自重建——理论上内容一致则索引一致，但没有端到端验证过
