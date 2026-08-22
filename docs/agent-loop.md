# Agent Loop 执行引擎（loop_runner）

> 状态：定稿。2026-08-22 首次成文。
> 本文档是执行引擎的实施蓝图；实现与本文冲突时，要么改实现要么改文档并注明原因。

## 一次用户消息进来之后发生什么

用户消息经 chat_room.send 到 hub，hub 启动一轮 AgentLoop（每次消息创建一个 loop 实例）。loop 的主循环四步：

1. prepare_turn：锁 runtime 读 agent 配置，从模型注册表解析路由（模型名 → provider 端点），ContextManager 组装上下文（system prompt、历史视图、预算预判——超阈值先压缩）
2. stream_model_response：调 LLM 流式，收文本、思考链、工具调用
3. execute_tools：工具批次执行（见下）
4. 无工具调用 → 结束（发 RunSettled）；有 → 回到 1

不限步数，靠模型不再调用工具自然结束。保护：连续 4 轮工具调用全部失败（权限拒绝不算失败）就终止，防模型死循环烧 token。

## 取消：令牌跟随轮次，不跟随房间

取消令牌（CancellationToken）在 runtime 上，每轮 start_chat_stream 换新令牌。用户 Ctrl+C 取消的是「这一轮」，下一轮拿到新令牌，房间可以继续用。

为什么必须换：令牌是一次性信号，cancel 后永久生效。曾经不换，第一次中断之后所有后续对话一起步就退出——中断一次房间就废了（2026-08-20 修复）。

中断时如果 assistant 已经带了 ToolUse 落盘，loop 补一条「已取消」的 ToolResult，守住配对不变量（背景见 protocol.md）。

## 工具批次执行

流程：截断防御 → 权限检查 → 并发执行 → 同序回正 → 落库。

**截断防御**：args 解析失败的调用直接判错不执行（输出被 token 上限截断时参数是半截 JSON，执行结果不可预期），补错误 ToolResult 回传模型让它重发。每个 ToolUse 都有对应 ToolResult，配对不破。这个检查覆盖全部协议——半截 JSON 必然 parse 失败，不用跟踪各家的 finish_reason。

**并发**：同批次只读工具并行（上限 8），写工具串行。执行返回完成序。

**同序回正**：Anthropic 协议要求 tool_result 与 tool_use 同序，并发返回的完成序要按调用序排回来（reorder_tool_results）。

**落库**：结果按 id 配对落进事件流（一批合并成一条 user 消息，与 assistant 的 ToolUse 一一对应相邻），同时发 ToolCallEnd 事件给 UI。

## 每轮重读的配置

agent 配置（模型名、温度、工具白名单）每轮从 runtime 锁里重读——中途 /model 切模型，下一轮就生效（不需要等整个任务结束）。模型注册表也是每轮重新解析，热重载换 provider 配置后下一轮吃到。

唯一在 turn 开始时定格的是路由结果（TurnInput 的 provider）：同一轮里组装计量和实际请求要对着同一个端点，热重载落在 turn 中途时不错位。

## 事件与 phase

事件目录见 protocol.md。loop 维护 phase 状态机（Initializing → PreparingTurn → StreamingModel → ExecutingTools → 循环或 Completed），转换必须走有向图（can_transition），非法转换报错——防状态被改乱的编译期防线。

turn 边界（工具批次完成处）发 TurnEnd；整个运行结束发 RunSettled。

## 后台任务

shell_exec 的 run_in_background 模式立即返回任务 id，完成时经 BackgroundTaskManager 的通知通道触发两件事：广播 SystemNotice（UI 提示条）加启动新 turn 让模型消化结果。watch_background_tasks 在 daemon 启动时常驻消费这个通道。通知只在 turn 成功启动时广播一次——房间忙时回队重试，否则每 500ms 重复广播同一条刷屏。

## 与其他模块的分工

- hub：房间生命周期、loop 的启动入口
- chat_room/manager：事件流落库（persist 回调注入）、runtime 状态
- context/：组装、压缩、计量（loop 只调 assemble 拿结果）
- tool_executor：工具执行管线（execute_tools 在这个文件）
- system prompt 的文案在 prompt.rs，编排在 context/system.rs——loop 不拼 prompt

规划中的方向（见 pi-agent-design-notes.md）：服务端 steer 队列（Running 时消息入队、turn 间隙排空，替代客户端排队）；loop 与会话编排分层（裸循环和状态管理拆开，Pi 的 agent-loop/harness 切法）。
