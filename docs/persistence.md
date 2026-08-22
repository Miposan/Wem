# 持久化（事件溯源存储）

> 状态：定稿。2026-08-22 首次成文，同日重写为完整版。
> 本文档是持久化的实施蓝图；实现与文档冲突时，要么改实现要么改文档并注明原因。

## 为什么是事件溯源，不是消息表

最容易想到的存储是「一张 messages 表存对话」。Wem 没这么做：每个 chat_room 存一串按 seq 递增的事件（chat_room_events 表），消息、turn 边界、成员变更、压缩标记全部是事件。「当前对话」是从事件流派生的视图，派生结果缓存在内存（ChatRoom 结构）。

选事件溯源的理由，每条都有实际后果：

**压缩不改写历史。** 如果存的是消息列表，压缩（把早期对话摘成摘要）就得删改旧行。事件流的解法：追加一条 CompactBoundary 事件（带摘要消息），派生时跳过被遮蔽段、在头部插入摘要——原始事件永远在盘上，你随时可以「看看压缩前到底说了什么」（审计可回放）。这是上下文管理（context-manager.md）能成立的地基。

**崩溃恢复有依据。** turn 是跨多条事件的过程（turn_start → 消息 → 工具结果 → turn_end）。进程被杀时 turn 断在中间——派生时能检测到（有 start 没 end），启动时统一补 turn_end(interrupted)（repair_unclosed_turns，daemon 启动跑一次）。消息表模式下这个状态没法表达。

**多类型事件统一在一条时间线。** 成员加入（AgentJoined 带完整 agent 配置）、元数据（workspace）都是事件——恢复会话时从同一条流里读出全部状态，不需要第二张表对齐。

代价也要说清楚：派生要遍历事件流（冷启动装载一次 O(n)，之后内存缓存）；事件类型多了之后派生逻辑要维护每种的解释。个人工具的会话量级（几千条事件）下这个代价可以接受。

## 房间物化：没聊过的不占库

create_chat_room 只建内存态：生成 uuid、预注册成员，不写数据库。首条用户消息到达时才「物化」——写 meta 事件（workspace）、写成员表（AgentJoined 事件，agent 配置随事件持久化）、开索引行（chat_rooms 表）。

为什么：TUI 启动就建房间（接续校验后没有可接续的就新建），用户可能看一眼就退出。没聊过的房间物化了也只是一堆空行，还污染会话列表。物化的触发条件是「真的有内容了」。

物化配置从 ActiveRoom 的无锁快照读——append 回调是同步的，不能碰 tokio Mutex（chat_room/manager.rs 头注释记录了这个约束的由来）。

## 派生规则与恢复

**derive_messages**（chat_room_repo.rs）：遍历事件流产出消息列表。Message 事件按序产出；CompactBoundary 之后的消息被遮蔽段跳过、头部插摘要。一个微妙点：Assistant 消息可能带 Thinking 块——派生保留（UI 展示思考链折叠），投影时按协议规矩回传。

**load_chat_room**（惰性装载）：daemon 重启后不预装载任何房间（冷启动，换启动速度）；客户端 resume 某房间时才走这条链：读事件流 → 恢复 workspace（meta 事件）和主 agent 配置（AgentJoined 事件）→ 派生消息 → 驻留内存。派生逻辑和 derive_messages 同一条——恢复和压缩后的视图刷新不会两套解释。

## schema：七张表

| 表 | 内容 | 备注 |
|---|---|---|
| chat_rooms | 房间索引行：workspace、消息计数、title | title 从首条消息派生（摘要无 title 的兜底） |
| chat_room_events | 事件流：chat_room_id、seq、type、payload、actor、时间戳 | 按房间按 seq 有序；type 列区分事件类型 |
| chat_room_participants | 成员表 | |
| knowledge_documents | 知识库文档 | |
| knowledge_blocks | 知识库块 | 平铺存储，见 knowledge.md |
| block_tree_index | 块树派生索引 | 可重建的非权威数据 |
| knowledge_blocks_fts | 全文搜索虚表 | FTS5 |

SQLite 单库（wem.db，WAL 模式——多进程并发读写的基础），路径 [database].path 配置，默认数据根下。锁策略：全局连接池加锁（repo/init.rs 的 lock_db），写操作串行——个人工具的写并发不需要更复杂的方案。

## 装载策略与内存态

冷启动 + 惰性装载的完整生命周期：daemon 起来时库是冷的（只跑崩溃修复）→ 客户端 resume 触发 load_chat_room → 房间驻留内存（ActiveRoom：room 派生视图缓存 + runtime 状态 + context manager）→ 后续读写全走内存，落库经 persist 回调（append-only）→ 房间销毁（destroy）时从内存移除加删库。

**persist 回调是唯一写入路径**（ChatRoomManager 的 append_chat_room_event）：loop 不直接碰数据库，写历史经注入的回调。这个设计让 loop 可测试（回调换成内存收集器）也让物化逻辑（首条消息触发）集中在一处。

## 已知边界：线性流，不是树

事件流是线性的：不支持从历史节点分叉（fork）、跳回重写、平行试验两条路线。Pi 和 Codex 的会话都是 append-only 树（每条 entry 带 id/parentId，fork 从任意节点分叉、navigateTree 跳回历史续写）。「回到十分钟前重新来」我们做不到。

这是模型级差距。升级成树是存储层重构（schema、派生、恢复全动），收益是「会话分支实验」这类能力。决策记录：值得但必须单独立项，不在功能迭代里顺手改（pi 笔记第 5 节）。
