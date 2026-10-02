# Wem 架构总览

> 状态：定稿（2026-10-02）。
> 这篇讲整体：Wem 是什么形态、怎么分层、一条消息怎么走完全程、代码放在哪。具体设计看各分域文档（文末「文档地图」）。
> 读者假定会编程、懂 Rust，但不了解本项目。

## 一句话

Wem 是个人 AI 工作台：一个 **coding agent + 知识库**。核心是一个**常驻内核**（`wem-daemon`），多个客户端（终端 TUI、Electron 桌面端、VSCode 插件）共享同一份会话与数据。内核是唯一的状态权威，客户端随时可以崩掉重开、状态不丢。

## 形态：一个可执行文件，两种模式

编译产物只有一个 `wem.exe`（对齐 Codex 的单二进制形态）。三个入口：

- `wem`（默认）— 终端客户端（TUI）。启动时探测端口，内核没在跑就 **spawn 自己**加 `daemon` 子命令拉起来，然后 WS 连上去
- `wem daemon` — 服务模式：完整内核（会话管理、模型路由、工具注册表、hook 引擎）加 HTTP/WS 接口
- `wem run -p "<提示>"` — 非交互执行（脚本 / CI），流式输出到 stdout，退出码反映成败

进程身份单一：文件入口多，但一个进程要么是客户端、要么是内核，不混杂。

**内核退休。** 内核由客户端唤起使用，生命周期跟着客户端走。全部客户端断开、连续 10 秒无人回连就优雅退出（axum graceful shutdown，在途请求处理完再走）。判定只看 WS 连接数——没有客户端就是没有存在理由；正在跑的任务不阻止退休（客户端全关即无人消费结果）。这是「孤儿进程」问题的正面解法：不靠客户端退出时通知（崩溃 / 被杀 / 断电时没人通知），靠操作系统层面必然可见的「连接断开」。

**访问边界。** 内核只监听回环地址（`127.0.0.1`）；`/ws` 握手另校验 `Origin`——无 Origin 的非浏览器客户端（TUI / Electron 宿主 / VSCode 宿主）放行，浏览器来源只允许本机与 `vscode-webview` 前缀。挡的是「本机恶意网页连回环端口借 agent 执行命令」。曾有 token 鉴权，应产品决策整链移除。

细节见 [../09-daemon.md](../09-daemon.md)。

## 分层：依赖单向，下层不知道上层

```
wem-protocol   纯类型契约（三端共享）——消息、事件、RPC、配置、权限、知识 …
     ▲
wem-core       内核业务逻辑——agent 循环、上下文、会话、工具、provider、知识库
     ▲
wem-daemon     进程形态与接口——初始化编排、连接管理、WS/HTTP 路由、热重载
     ▲
客户端         终端 TUI（wem-tui）· 桌面端（wem-web）· VSCode 插件（wem-vscode）
```

- **protocol 是契约**：客户端和内核共享的类型都在这层。TUI / 桌面端**只依赖 protocol，不依赖 core**——内核怎么改，客户端不用重编；协议一变，两端编译时立刻报错，不用等跑起来才发现对不上。
- **core 是内核**：所有业务逻辑。daemon 是薄壳——打开 `ws/` 应该只看到转发和投影，看到业务逻辑就是放错了地方。
- **分层单向**：上层只用下层。验收很机械——在下层文件里搜上层概念的类型名，搜到就是越界。

## 一条消息的一生

从你在 TUI 敲一句话到看见回答，过程如下（这条链贯穿全部 crate）：

```
① TUI 输入框回车
     app/key_handling.rs submit_input → 状态置 pending_outgoing
② run.rs 事件循环消费 → ws_client 发 session.send（JSON-RPC over WS）
③ daemon ws/handler.rs 路由 → SessionManager.start_chat_stream
④ Session.start_chat：空闲直接开工 / 忙时按 delivery 入队（steer | followUp）
⑤ AgentRuntime::run 起一轮 loop：
     ContextManager 组装本次上下文（历史 + 系统提示 + 环境注入，超预算则压缩）
       → provider client 发起流式请求（Chat / Responses / Anthropic 三协议）
       → 文本增量、思考增量、工具调用逐条流出
⑥ 工具批次执行（并发，各自过权限引擎；结果按发起顺序回填）
⑦ 每一步的产物落 session_events（事件流 = 唯一真相），同步广播 AgentEvent
⑧ 事件经「会话通道 → 全局通道 → 每连接转发任务」推成 agent.event notification
⑨ TUI ws_client 收到 → app/agent_events 更新对话状态 → ui 层渲染
```

关键规律：**事件流是唯一真相**，内存态、UI 显示、检索索引全是它的投影。落盘与广播是两个动作，同一个数据源。

## 核心数据模型：会话即房间

一个 **session（会话）= 一个房间**，围绕一个任务 / 话题的共享工作空间：

- 房间里有成员：你（user）+ 一个主 agent（id 恒为 `main`）+ 若干子 agent
- 房间里有一条 **append-only 的事件流**（`session_events` 表），全员共写，seq 单调递增，顺序即因果
- 消息、loop 边界、成员变更、压缩标记……全是事件；`derive_messages` 把事件流折叠成给模型看的消息列表

这个模型带来几件事：**压缩不改写历史**（追加一条 boundary 事件带摘要，原始历史可回看可审计）；**崩溃可闭合**（重启后发现 `loop_start` 无 `loop_end`，合成 `loop_end(interrupted)`）；**惰性物化**（新建会话只建内存态，首条用户消息才落盘；空闲会话从内存卸载，resume 时从流重放）。

细节见 [../02-session-model.md](../02-session-model.md) 与 [../agent-loop/04-persistence.md](../agent-loop/04-persistence.md)。

## Agent 执行：主 / 子 agent 与循环

**主 agent** 是会话的常驻执行体（一个 `AgentRuntime`），独占用户输入。**子 agent** 由主 agent 派发，干完即待机 / 休眠，是持久的「子 agent 池」——待机（Idle）/ 运行（Running）/ 休眠（Hibernated，销毁 runtime 释放内存）三态，唤醒时从流重放重建。池有上限，派发、通信、释放各是一个工具。

**循环每转一圈**：组装上下文 → 调模型 → 若模型要调工具则执行一批 → 回填结果 → 判断是否继续（还有工具 / 排队消息 / 需压缩则再转，否则 `RunSettled`）。

上下文组装分三层，材料层（事件流 + 知识 + 规则）→ 组装层（`ContextManager`：room 视角派生 + 环境注入 git/IDE + 预算仲裁 + 压缩）→ 执行层（`AgentRuntime` 吃组装好的上下文跑循环）。

细节见 [../agent-loop/02-Agent架构概览.md](../agent-loop/02-Agent架构概览.md) 与 [../agent-loop/03-context-manager.md](../agent-loop/03-context-manager.md)。

## 工具与权限

工具统一实现一个 `Tool` trait（`wem-core/agent/tools/interface.rs`）：声明名字、参数 schema、给模型的用法说明、是否只读 / 是否破坏性 / 是否并发安全，以及执行体。注册表在会话建立时确定这个会话能用哪些工具（按角色裁剪——子 agent 拿不到派发类工具，树状不生图）。

**权限** 是调用级防线，每个工具调用过 `PermissionEngine`：判定顺序是 deny 规则 → 危险路径 / 危险命令检查 → allow 规则 → 否则问用户。审批是四态（允许一次 / 始终允许 / 拒绝 / 始终拒绝），bypass 模式下 deny 规则与危险检查**仍然拦截**。另有 OS 级沙箱作为独立立项的第二道防线（草案）。

细节见 [../06-tools-and-permissions.md](../06-tools-and-permissions.md) 与 [../agent-tools/02-工具系统架构.md](../agent-tools/02-工具系统架构.md)。

## 模型接入

provider 是**兼容性接口，不是标准实现**：三家 API（OpenAI Chat Completions、OpenAI Responses、Anthropic Messages）各自有差异与怪癖，客户端各写各的，`Message` / 内容块在协议层统一，翻译规矩写在 `message.rs` 头注释与各家客户端里。模型窗口、思考能力、是否支持图片等由配置的模型条目声明，未声明才用兜底默认。

细节见 [../05-provider.md](../05-provider.md)。

## 多端：三端共用一份协议

- **终端 TUI**（`wem-tui`）— 全键盘、渲染性能讲究，三层分离（app 状态 / ui 渲染 / run 事件循环），双速 tick（活跃 80ms / 空闲 500ms）、布局缓存。见 [../10-tui.md](../10-tui.md)
- **桌面端**（`wem-web`）— Electron 三层（main 进程管理 + renderer React/shadcn + preload），renderer 全走 WS。见 [../11-web.md](../11-web.md)
- **VSCode 插件**（`wem-vscode`）— 第三种客户端：聊天面板（复用 web 渲染栈）+ 编辑器集成 + IDE 上下文 IPC。见 [../vscode/](../vscode/README.md)

三端都通过 WS 连同一个 daemon，用同一套 JSON-RPC（`/ws`，通知体 `agent.event`）。这是「内核是唯一真相」的直接结果：任一客户端断开重连，新连接自动接上流。

## 知识库

独立于会话的一块：文档 → block 树。**物理平铺存、逻辑建树**（block 存 `parent` + fractional index 排序键，标题层级是派生投影），编辑即 block 增删改，可选 Loro CRDT 同步。见 [../08-knowledge.md](../08-knowledge.md)。

## 代码地图

```
wem-rs/
  crates/
    wem-protocol/   契约层（约 2000 行）
      lib.rs          入口 + 版本常量
      message.rs      消息与内容块（投影规矩在头注释）
      event.rs        AgentEvent / Phase / AgentState
      rpc.rs          RPC 方法名常量（唯一来源）
      jsonrpc.rs      JSON-RPC 编解码 + 错误码 + PROTOCOL_VERSION
      session.rs      AgentConfig / 建房请求 / roster
      config.rs       配置类型 + 读 + 打码
      permission.rs   权限规则与决策
      knowledge.rs    Block / Document
      provider.rs      ProviderInfo / ModelInfo / WireApi
      context.rs      ContextPolicy / 默认窗口
      injection.rs    环境注入片段格式
      paths.rs        数据 / 配置 / 日志路径
  + project.rs（项目锚定）· hooks.rs · stats.rs · commands.rs · audio.rs

    wem-core/       内核业务逻辑
      agent/
        runtime/      循环本体（agent.rs）· loop_runner · tool_executor · checkpoint
        context/      上下文组装（manager · pipeline · compact · environment · prompt · validate · usage）
        sessions/     房间模型（session · manager · events · history · control · agent_tools · watchers · snapshots）
        tools/        工具实现（interface · registry · 各 *_ops · apply_patch · file_ops · mcp · danger …）
        permission/   权限引擎（engine · rule · safety · config）
        provider/     三家客户端 + 发现 + 注册表 + 重试
        tasks/        统一长任务登记表（registry · output_sources）
        exec/         后台进程（background · process · manager）
        hooks.rs      hook 引擎
      knowledge/      知识库（storage/sqlite · loro_backend）
      repo/           SQLite 访问（schema · session_repo · agent_repo · background_repo · init）
      audio/          语音输入（本地 / openai）
      config.rs · error.rs · util/

    wem-daemon/     服务形态
      daemon_main.rs  服务子命令入口
      init.rs         初始化序列（组件构建的单一入口）
      server.rs       axum 应用（health + WS）＋ 退休监控
      state.rs        AgentState 薄容器
      ws/             连接生命周期 + 各命名空间路由（handler · agent_rpc · knowledge_rpc · audio_rpc · broadcaster）
      config_file.rs / config_watcher.rs / settings.rs / logging.rs

    wem-tui/        终端客户端 + 主二进制 wem
      main.rs         CLI 定义 + 命令分发
      process.rs      确保内核在跑（ensure_daemon）
      run.rs          事件主循环（键 / 鼠标 / tick → 状态 → 渲染）
      ws_client.rs    WS 连接实现（DaemonApi）
      daemon_api.rs   客户端对后端的抽象接口
      headless.rs     wem run 非交互执行
      app/            状态（input · chat · agent_comm · agent_events · key_handling · units · scroll …）
      ui/             渲染（screen · chat · input · question · approve · units · theme …）
```

## 文档地图

- **先读**：这篇（整体）→ [../01-protocol.md](../01-protocol.md)（契约）→ [../02-session-model.md](../02-session-model.md)（数据模型）
- **agent 内核**（循环 / 上下文 / 持久化 / 后台执行 / 失败路径 / 行为 / 编辑信任）：[../agent-loop/](../agent-loop/README.md)
- **工具系统**（参照调研 + 本系统架构 + 沙箱）：[../agent-tools/02-工具系统架构.md](../agent-tools/02-工具系统架构.md)
- **模型接入**：[../05-provider.md](../05-provider.md)
- **工具与权限**：[../06-tools-and-permissions.md](../06-tools-and-permissions.md)
- **服务形态**：[../09-daemon.md](../09-daemon.md)
- **知识库**：[../08-knowledge.md](../08-knowledge.md)
- **客户端**：终端 [../10-tui.md](../10-tui.md) · 桌面 [../11-web.md](../11-web.md) · VSCode [../vscode/](../vscode/README.md)
- **接下来做什么**：[../roadmap/](../roadmap/README.md)
- **调研输入**（为什么这么设计）：[../notes-multi-client-architecture.md](../notes-multi-client-architecture.md) · [../notes-pi-agent.md](../notes-pi-agent.md)
