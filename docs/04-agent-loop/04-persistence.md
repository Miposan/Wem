# 持久化（事件溯源存储）

> 状态：定稿。
> 读完这篇你能回答：**一段对话到底以什么形式存在盘上？为什么不是老老实实一张消息表？进程崩了、会话被压缩过，怎么还能把「当前对话」还原出来？**
> 实现与文档冲突时，要么改实现要么改文档并注明原因。

## 参照系：四家的会话存储

先说我们看的四家是怎么存的，因为「存成一串事件」这个选择是对着它们比出来的。

**存储形态，两家文件两家库。** Codex 的会话是 rollout 文件：codex_home/sessions/ 目录下一个会话一个 JSONL，只追加，恢复就是重放；多端共享靠文件冷共享。Claude Code 同样是本地 JSONL，但条目之间用 parentUuid 链成链表：工具结果的父指针指向发起它的 assistant 消息，压缩截断物理链时保留 logicalParentUuid 保持逻辑可溯——用只追加的文件表达了因果树。Pi 走得更远，会话就是显式的树：每条记录带 id/parentId，支持从任意历史节点分叉（fork）、跳回历史节点重写（navigateTree），分支切换时插入摘要。

**dsh 与我们同构**：持久通道是 append-only 的 session/event，遥测是持久事件的 1:1 镜像（接收端按 (session.id, event.seq) 去重），inbox 的 pending 变更也是持久事件——重放时队列状态一并还原。这印证了一个判断：事件流带 seq 之后，对账、遥测、评测回放都是免费派生的；我们已有 SQLite 加 seq，缺的只是把广播层（AgentEvent）也对齐上序号。

对照我们的现状：SQLite 单库存事件流（比文件方案多了并发与查询能力，个人工具的写并发也压得住）、惰性物化、repair_unclosed_turns 崩溃修复，都在四家的最佳实践带上。差距同样是两处：广播事件无序号（对账缺失），线性流不是树（Pi 和 Codex 可分叉——决策记录见文末）。

## 为什么是事件溯源，不是消息表

最容易想到的存储是「一张 messages 表存对话」。Wem 没这么做：每个 session 存一串按 seq 递增的事件（session_events 表），消息、loop 边界、成员变更、压缩标记全部是事件。「当前对话」是从事件流派生的视图，派生结果缓存在内存（ContextManager 的 context 字段，见 [03-context-manager.md](03-context-manager.md)）。

为什么绕这一下？选事件溯源的理由，每条都有实际后果：

**压缩不改写历史。** 如果存的是消息列表，压缩（把早期对话摘成摘要）就得删改旧行。事件流的解法：追加一条 CompactBoundary 事件（带摘要消息），派生时跳过被遮蔽段、在头部插入摘要——原始事件永远在盘上，你随时可以「看看压缩前到底说了什么」（审计可回放）。这是上下文管理（[03-context-manager.md](03-context-manager.md)）能成立的地基。

**崩溃恢复有依据。** loop 是跨多条事件的过程（loop_start → 消息 → 工具结果 → loop_end）。进程被杀时 loop 断在中间——派生时能检测到（有 start 没 end），启动时统一补 loop_end(interrupted)（repair_unclosed_turns，daemon 启动跑一次）。消息表模式下这个状态没法表达。

**多类型事件统一在一条时间线。** 元数据（workspace + 主 agent 配置，都在 Meta 事件里）、消息、压缩边界都是事件——恢复会话时从同一条流里读出全部状态，不需要第二张表对齐。

代价也要说清楚：派生要遍历事件流（冷启动装载一次 O(n)，之后内存缓存）；事件类型多了之后派生逻辑要维护每种的解释。个人工具的会话量级（几千条事件）下这个代价可以接受。

## 会话物化：没聊过的不占库

create_session 只建内存态：生成 uuid，不写数据库。首条用户消息到达时才「物化」——写一条 Meta 事件（workspace + 主 agent 配置）、开索引行（sessions 表）。

为什么要这么绕：TUI 启动就建会话（接续校验后没有可接续的就新建），用户可能看一眼就退出。没聊过的会话物化了也只是一堆空行，还污染会话列表。物化的触发条件是「真的有内容了」。

物化配置从 Session 的无锁快照读——append 回调是同步的，不能碰 tokio Mutex（session/manager.rs 头注释记录了这个约束的由来）。

## 派生规则与恢复

**derive_messages**（session_repo.rs）：遍历事件流产出消息列表。Message 事件按序产出；CompactBoundary 之后的消息被遮蔽段跳过、头部插摘要。一个微妙点：Assistant 消息可能带 Thinking 块——派生保留（UI 展示思考链折叠），投影时按协议规矩回传。

**load_session**（惰性装载）：daemon 重启后不预装载任何会话（冷启动，换启动速度）；客户端 resume 某会话时才走这条链：读事件流 → 从 Meta 事件恢复 workspace 和主 agent 配置 → 派生消息 → 驻留内存。派生逻辑和 derive_messages 同一条——恢复和压缩后的视图刷新不会两套解释。

## schema：七张表

| 表 | 内容 | 备注 |
|---|---|---|
| sessions | 会话索引行：workspace、消息计数、title | title 从首条消息派生（摘要无 title 的兜底） |
| session_events | 事件流：session_id、seq、type、payload、actor、时间戳 | 按会话按 seq 有序；type 列区分事件类型 |
| knowledge_documents | 知识库文档 | |
| knowledge_blocks | 知识库块 | 平铺存储，见 [../01-knowledge.md](../07-knowledge/01-knowledge.md) |
| block_tree_index | 块树派生索引 | 可重建的非权威数据 |
| knowledge_blocks_fts | 全文搜索虚表 | FTS5 |

SQLite 单库（wem.db，WAL 模式——多进程并发读写的基础），路径 [database].path 配置，默认数据根下。锁策略：全局连接池加锁（repo/init.rs 的 lock_db），写操作串行——个人工具的写并发不需要更复杂的方案。

## 装载策略与内存态

冷启动 + 惰性装载的完整生命周期：daemon 起来时库是冷的（只跑崩溃修复）→ 客户端 resume 触发 load_session → 会话驻留内存（Session 对象：agent 运行时 + 配置快照 + 事件通道）→ 后续读写全走内存，落库经 persist 回调（append-only）→ 会话销毁（destroy）时从内存移除加删库。

**persist 回调是唯一写入路径**（SessionManager 的 append_session_event）：loop 不直接碰数据库，写历史经注入的回调。这个设计让 loop 可测试（回调换成内存收集器）也让物化逻辑（首条消息触发）集中在一处。

## 已知边界：线性流，不是树

事件流是线性的：不支持从历史节点分叉（fork）、跳回重写、平行试验两条路线。Pi 和 Codex 的会话都是 append-only 树（每条 entry 带 id/parentId，fork 从任意节点分叉、navigateTree 跳回历史续写）。「回到十分钟前重新来」我们做不到。

这是模型级差距。升级成树是存储层重构（schema、派生、恢复全动），收益是「会话分支实验」这类能力。决策记录：值得但必须单独立项，不在功能迭代里顺手改（见 [../pi-agent.md](../11-notes/pi-agent.md) 第 5 节）。

---

**上一篇** [03-context-manager.md](03-context-manager.md) 讲了每步递给模型的上下文怎么组装；这一篇讲这些内容怎么落到盘上、又怎么从盘上还原。**下一篇** [05-background-execution.md](05-background-execution.md)——主 agent 之外，那些后台跑着的子 agent 和命令怎么生、怎么管、怎么把结果交回来。
