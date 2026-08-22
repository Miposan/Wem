# 持久化（事件溯源存储）

> 状态：定稿。2026-08-22 首次成文。
> 本文档是持久化的实施蓝图；实现与文档冲突时，要么改实现要么改文档并注明原因。

## 模型：append-only 事件流

会话不是存「消息列表」，是存事件流。每个 chat_room 一串按 seq 递增的事件（chat_room_events 表），消息、turn 边界、成员变更、压缩标记全部是事件。当前视图（对话消息列表）从事件流派生，派生结果缓存在内存（ChatRoom 结构），写入只追加、不改写历史。

这个模型的直接收益：

- 压缩不改写历史：CompactBoundary 事件标记「此前的消息被摘要遮蔽」，派生时跳过被遮蔽段、在头部插入摘要消息。原始事件永远在盘上
- 审计可回放：任何时刻可以从事件流重建完整历史
- 崩溃修复有依据：见下

代价：派生要遍历事件（冷启动装载一次，之后内存缓存）。

## 房间物化

create_chat_room 只建内存态（预留 uuid，不落盘）；首条用户消息到达时才物化——写 meta 事件（workspace）、成员表（agent 配置随 AgentJoined 事件持久化）、开房间索引行。没聊过的房间不占数据库。

## 派生规则（derive_messages）

遍历事件流：Message 事件按顺序产出消息；CompactBoundary 之后的消息被遮蔽段跳过、头部插摘要。恢复会话（load_chat_room）走同一条派生，从 AgentJoined 事件恢复主 agent 配置。

## 崩溃修复（repair_unclosed_turns）

daemon 启动时跑一次：有 turn_start 但没有对应 turn_end 的房间，补一条 turn_end(interrupted)。turn 中断（进程被杀）后模型不会再收到工具结果，补边界让派生视图和上下文组装从干净状态开始。

## schema

七张表（schema.rs）：chat_rooms（索引行：workspace、消息计数、title）、chat_room_events（事件流，type 列区分事件类型）、chat_room_participants、knowledge_documents、knowledge_blocks、block_tree_index。SQLite 单库（wem.db，WAL 模式），路径由 [database].path 配置，默认数据根下。

## 装载策略：冷启动

daemon 重启不预装载任何房间。客户端连上、resume 某房间时才 load_chat_room（读事件流、派生、驻留内存）。个人工具的会话数不大，惰性装载换启动速度。

## 已知边界（未来方向）

事件流是线性的：不支持从历史节点分叉（fork）或跳回重写。Pi 和 Codex 的会话都是 append-only 树（每条 entry 带 parentId），「回到十分钟前重新来」做不到。这是模型级差距，动一次是存储层重构，已列为单独立项（见 pi-agent-design-notes.md 第 5 节）。
