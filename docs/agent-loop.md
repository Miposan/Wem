# Agent Loop 执行引擎（loop_runner）

> 状态：定稿。2026-08-22 首次成文，同日重写为完整版。
> 本文档是执行引擎的实施蓝图；实现与文档冲突时，要么改实现要么改文档并注明原因。

## 这份文档管什么

loop_runner.rs 加 tool_executor.rs，约 900 行，是「一次用户消息进来，agent 怎么干活」的全部逻辑：调模型、执行工具、落库、发事件、响应取消。周边模块（hub 启动 loop、context 组装输入、chat_room 落库）各自有文档，本文只讲循环本身。

读这篇不需要先读源码，但每个设计点都标了代码位置，方便对着看。

## 先走一遍完整流程

你在 TUI 输入「帮我修一下失败的测试」，回车。之后发生的事：

**第 1 步：进入循环。** hub 的 start_chat_stream 做三件事：检查房间状态（Running 就拒绝——排队是客户端的事，规划迁到服务端，见「排队与 steer」节）、换一个新的取消令牌、spawn 一个 AgentLoop 实例跑 run()。每次消息一个新实例，不跨消息复用。

**第 2 步：prepare_turn（loop_runner.rs 的 prepare_turn）。** 做四件事：

- 锁 runtime 读 agent 配置（模型名、温度、工具白名单、工作目录）——每轮重读，这就是中途 /model 切模型下一轮生效的机制
- 从模型注册表解析路由：模型名 → provider 端点。空模型名回退默认模型
- 设置上下文窗口：模型的 ctx 声明（wem.json 里模型条目的 ctx 字段）覆盖全局默认 200k，调 ContextManager::set_window_for_model
- ContextManager.assemble 组装上下文：预算预判（估算超阈值先压缩再组装）、system prompt（模板加环境快照）、历史消息视图、工具定义

产出一个 TurnInput：模型、端点、system、消息列表、工具定义。这个结构在 turn 开始时定格——同一轮里组装计量和实际请求对着同一个端点，热重载落在 turn 中途时不会错位。

**第 3 步：stream_model_response。** 调 provider 的 stream()，收三种流式事件：文本增量（立即广播 TextDelta，UI 实时渲染）、思考链（Thinking 事件）、工具调用（跨多个 delta 拼参数 JSON，结束后广播 ToolCallBegin）。网络失败走重试（指数退避，重试策略在 retry.rs），带 usage 校准上下文计量。

**第 4 步：没有工具调用就结束。** 模型给了纯文本回答，落库、发 TurnEnd 加 RunSettled、phase 转 Completed。

**第 5 步：有工具调用，进入 execute_tools（见「工具批次」节）。** 执行完落库，回到第 2 步——模型看到工具结果，决定继续调用还是收工。

循环不限步数，靠模型不再调用工具自然结束。这是刻意的：编码任务常常要十几轮读写文件，硬上限会截断正常工作。防失控靠「连续失败保护」：连续 4 轮工具调用全部失败（权限拒绝不算——用户把关是正常的）就终止，防止模型死循环烧 token。每个 ToolCallEnd 事件里带结果，UI 上工具卡显示红点，用户能看到模型在撞墙。

## 取消：令牌跟随轮次

场景：模型正在跑一个 5 分钟的 shell 命令，你按 Ctrl+C。

链路：TUI 发 abort RPC → hub 的 abort_chat_room → runtime.cancel.cancel() → loop 在三个检查点感知（每个 turn 开始、流式 select、工具执行 select）→ 中断收尾。

关键设计：**取消令牌挂在 runtime 上，每轮 start_chat_stream 换新的**。CancellationToken 是一次性信号，cancel 之后永久生效。曾经令牌挂在房间上、从不更换——第一次 Ctrl+C 之后，后续所有对话一起步就检查到「已取消」直接退出，中断一次房间就废了。2026-08-20 修复：换成「这一轮」的语义，abort 中止当前轮，下一轮新令牌，房间继续用。

中断时还有一个补偿：如果 assistant 消息已经带着 ToolUse 落了盘（模型发起了调用但工具还没执行），loop 补一条「已取消」的 ToolResult。否则历史里留下孤儿 ToolUse，下次组装上下文时 Anthropic 端点直接 400（tool_use 和 tool_result 必须配对，完整约束见 protocol.md）。

## 工具批次执行

场景：模型一次返回三个调用——读文件 A、读文件 B、跑一条 grep。

**截断防御（先于一切）。** 每个调用的 args 先试 parse：解析失败的不执行，直接产出一条错误 ToolResult（「参数无效，疑似输出被截断」）。场景：模型输出被 token 上限截断，参数是半截 JSON——执行它结果不可预期，判错回传让模型重发更干净。这个检查覆盖全部协议，因为半截 JSON 必然 parse 失败，不用去跟踪各家 finish_reason 的差异。判错的调用也产出 ToolResult，配对不破。

**权限检查。** 每个调用过 PermissionEngine（细节见 tools-and-permissions.md）：bypass 模式下 deny 规则和危险路径仍然拦截。Ask 决定广播 PermissionRequired 事件给客户端，loop 挂起等审批（oneshot channel）；用户的选择经 apply_approval 落规则。

**并发执行。** 只读工具并行（buffer_unordered，上限 8——同批次读 5 个文件不该串行等 5 倍时间），写工具串行。执行返回完成序。

**同序回正。** Anthropic 协议要求 tool_result 与 tool_use 同序。并发返回的是完成序，reorder_tool_results 按原始调用序排回来。这不是理论风险——deepseek 的 anthropic 端点实测严格校验顺序，乱序直接 400。

**落库。** persist_tool_results 把整批结果合并成一条 user 消息（与 assistant 的 ToolUse 一一对应相邻——Anthropic 要求全部 tool_result 在紧跟的下一条 user 消息里，不能拆多条），经 persist 回调写进事件流，同时每个结果发 ToolCallEnd 事件。结果摘要上限 16KB：diff 类要完整（UI 看不全改动就没意义），超大结果（整文件读取）截断——那是给模型看的，UI 只要摘要。

## turn 边界事件

工具批次完成处发 TurnEnd；整个运行真正结束发 RunSettled。为什么是两个事件：RunSettled 之前 loop 可能自己再转起来（自动压缩触发、未来的排队消息），TurnEnd 给 hook 系统提供每个 turn 的边界信号。UI 只消费 RunSettled 恢复输入态。语义对齐 Pi 的 agent_end / agent_settled（调研背景见 pi-agent-design-notes.md 第 2 节）。

## 后台任务

场景：模型跑 cargo test，预计 10 分钟，它选了 run_in_background。

shell_exec 立即返回任务 id，模型继续干别的。BackgroundTaskManager（exec/background.rs）托管进程：输出写临时文件，完成时经通知通道触发 hub 的 watch_background_tasks 常驻循环——广播 SystemNotice（UI 提示条「任务 xxx 完成」）加启动新 turn 让模型消化结果。

一个细节：通知只在 turn 成功启动时广播一次。房间忙时通知回队每 500ms 重试，如果广播不幂等就会刷屏。

## 排队与 steer（规划中）

现状：回复进行中 send 直接拒绝（ChatRoomBusy），TUI 客户端自己做了单槽排队（消息存本地，RunSettled 时转正）。问题：排队只发生在 TUI，Web 没有；排本地意味着恢复要靠客户端。

规划（Pi 的三态投递，见 pi 笔记第 1 节）：chat_room.send 加投递模式参数——steer（下一个 turn 前注入，模型立刻看到你补充的话）、followUp（agent 干完这轮活自动接着处理）、nextTurn。loop 在 turn 间隙排空服务端队列（Pi 的实现是两个回调槽 getSteeringMessages / getFollowUpMessages，loop 只约定排空时机不管队列在哪）。落地后客户端排队删掉，三端统一。

## 模块边界（谁管什么）

| 模块 | 职责边界 |
|---|---|
| loop_runner | 循环本体：turn 编排、事件广播、取消响应、失败保护 |
| tool_executor | execute_tools：权限检查、并发执行、重排 |
| hub | loop 的启动入口、房间生命周期、abort |
| chat_room/manager | 事件落库（persist 回调）、runtime 状态（令牌、配置） |
| context/* | 一切组装相关：prompt、历史视图、压缩、计量。loop 只调 assemble 拿 TurnInput |
| prompt.rs / context/system.rs | 文案模板 / system prompt 编排（loop 不拼 prompt） |

一个长期方向（记录在案）：loop_runner 现在 700+ 行一层，Pi 的切法是裸循环（agent-loop.ts，无状态）和会话编排（harness/，状态与持久化）分两层。下次大动 loop 时照这个方向拆。
