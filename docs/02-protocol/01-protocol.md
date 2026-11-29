# protocol：客户端和内核共用的那份接口（wem-protocol）

## 这一层解决什么问题

三个客户端（终端、网页、VSCode）都连同一个 daemon。它们和 daemon 之间来回传的每一条消息，形状必须两边完全一致：一条消息里有哪些字段、一次请求拿回什么、daemon 什么时候会主动推。这些定义放在 wem-protocol 一个 crate 里，客户端和 daemon 共用。内核也用同一套类型；它和 daemon 在同一个进程里，直接调用，不经过序列化。

这层有**两个面**，各按一件事划分：这个形状出不出线，谁能单方面改它。

**wire，报文形状。** 方法名、请求参数、响应、通知、事件，以及这些消息里出现的所有数据结构（消息、会话摘要、权限决策、快照、知识库的块树）。判据一句话：daemon 的哪个方法或通知带它出线？答不上来的不属于这一面。

**settings，配置文件形状。** `wem.json` 能写下的东西：`agent` 段、`providers`、`mcp_servers`、`hooks`、`context_limits`、`audio`。判据也是一句话：前端表单在 `agent.config.read` 交回的原文里读到它、在 `agent.config.write` 收下的原文里写下它。配置形状同样是接口对象，理由是前端直接读写这份文件：三个界面的设置页按这些字段名渲染表单，把文件原文原样交回，daemon 打码只换值、不换形状。字段名一旦两边不一致，表单就填不上，所以它要跟报文形状一样只有一份、从同一处生成。

反过来说，只在一侧本机干的事不该放进来：读写配置文件（连按什么顺序找它）、取值合法性、打码与还原、找仓库根、起进程、算 git 状态。另一侧不需要知道这些。

数据根、默认端口这类机器环境的约定也不在这里，它们住 `wem-layout`：daemon 侧在 `wem daemon --port` 里改，客户端侧在 `WEM_PORT` 里改，开发构建默认比生产大一档（`wem-layout` 的 `default_port`）。

## 为什么单独成一个 crate

客户端要跟 daemon 通信，但没有必要把内核的代码也编译进来。分开之后有两个好处：内核怎么改，客户端不用重编；接口一改，daemon 和客户端在编译时就报错，不会等跑起来才发现对不上。

客户端因此只依赖这一层。终端界面库的依赖表里只有 wem-protocol，外加 wem-primitives（内容块、角色这类原子，接口层和内核都要用）与零依赖的 wem-layout（机器环境的约定，不是接口）；把界面和服务装成同一个 exe，是入口包（`crates/wem`）的事。

## RPC：编解码和版本

传输层是 WebSocket 上的 JSON-RPC 2.0。编解码（`wire/jsonrpc.rs`）放在这一层，daemon 和客户端共用，两边都不用再写一遍，各自只剩连接管理。信封的形状、错误码、每个方法的参数与返回，不在这里重复。

版本号有两个，管的事不一样：

- `GIT_VERSION` 是编译时取到的 git 哈希，标识「这是哪一次构建」。daemon 是常驻进程，你改了代码没重启，客户端连上的还是旧构建，靠它发现。
- `PROTOCOL_VERSION` 是手写的数字，当前是 1，标识「协议本身改没改」。客户端和 daemon 各自升级之后版本可能差很远，靠它判断两边还能不能对话。做了不兼容的改动就把它加一。

方法名只有一个来源：`wire/rpc.rs` 里的常量表，daemon 的 match 分支按它分派。

## 模块清单

### wire：报文形状（`src/wire/`）

| 模块 | 放什么 |
| --- | --- |
| agent/session | 会话：摘要、完整快照、会话元数据通知、创建请求、会话清单、会话级错误通知 |
| agent/event | 事件目录（AgentEvent）、通知包装（AgentStreamEvent）、会话状态、阶段 |
| agent/message | 消息、消息类别 |
| agent/context | 上下文策略、上下文快照、上下文额度、用户环境 |
| agent/permission | 权限规则、以及「要不要先问用户」的那几种决定 |
| agent/run | 排队输入、一轮的收尾信号与结局 |
| agent/pending | 挂起的审批与提问快照 |
| agent/rewind | 回退点，以及回到快照点的结果 |
| agent/edit_snapshots | 编辑快照点：改文件之前存下的那几份（session.snapshots） |
| agent/files | 会话工作目录的一层内容（session.list_files） |
| agent/model | 模型清单（agent.model.list 与 agent.provider.models） |
| agent/mcp | MCP 来源连不上的原因（agent.mcp.status） |
| agent/snapshot | Agent 快照、历史分页、任务输出 |
| agent/stats | 统计快照 |
| agent/audio | 语音后端、转写请求的形状、语音配置的读写 |
| agent/config | 一个 Agent 的配置（能力面）、模型配置的读写 |
| agent/kind | Agent 的种类与主 Agent 的 id |
| knowledge | 块、块树、改动、接口的形状，以及知识库变更通知的参数 |
| ack | 一次性回执：做完了（Ack）与退订（UnsubscribeAck） |
| server_info | server.info 的返回：构建版本与协议版本 |
| jsonrpc | RPC 编解码、错误码、协议版本号 |
| rpc | 方法名与通知名的常量表（两侧唯一来源） |
| commands | 内置斜杠命令表（名字 + 说明） |
| folder_info | 工作区的形状：folder.info 的返回（FolderInfo）与 folders.list 的行（FolderSummary） |

### settings：配置文件形状（`src/settings/`）

| 模块 | 放什么 |
| --- | --- |
| config | 整份 wem.json 的根（Config）、agent 段、database 段 |
| provider | 端点条目（ProviderInfo）、模型条目（ModelInfo）、wire 的种类 |
| mcp | MCP server 条目 |
| hooks | 生命周期钩子的配置 |
| context | 上下文策略与额度 |
| audio | 语音配置 |
| agent | 主 Agent 的键名规则 |
| secrets | 打码值的前缀（`MASKED_KEY_PREFIX`） |

两份都不出的东西：发给模型的消息投影在 `wem-provider`，注入片段的渲染在 `wem-tui`。

### 返回体也在这里

一个方法收下什么、交回什么，都是接口对象。`{"ok": true}`、`{"snapshots": [...]}`、`{"failures": {...}}` 这些形状如果写在 daemon 的处理函数里，它们就活在类型系统之外：可达性测试看不见，改协议时编译器不提醒，前端那边还得再手抄一份 TS interface。所以每个方法的返回体在这里都有一个类型，daemon 用 `to_value` 把它交出去，前端从生成的 TS 里取。

返回体按内容取名，不按方法取名：`SessionFiles`、`SessionSnapshots`、`McpStatus`、`ModelList`。同一份形状被两个方法交回时（`{ok, cancelled}` 之于两个退订，`{ok, ...}` 之于二十来个没有别的话要说的方法）只有一个类型——形状相同就是同一个东西。

例外只有一处，并且是有意的：`settings.get` / `settings.set` 交回和收下的整份 `settings.json` 由前端自己定义 schema，daemon 原样存取，所以它是 `Value`，不进类型系统。

### 判据写成测试

两条判据都由 `tests/wire_reachability.rs` 盯着：`src/wire/` 里每个 pub 类型都得能回答「哪个 RPC 方法或通知带它出线」，`src/settings/` 里每个都得能从整份 `Config` 够得着（`agent.config.read` 交回的是它渲染出来的原文，`agent.config.write` 收下的也是它）。测试沿类型引用走传递闭包，放进 `src/wire/` 却只从配置文件够得着的类型当场红。

清单之外没有第三类。一个新概念要么是两边传的形状（wire），要么是前端表单读写的那份文件里的形状（settings），要么它根本不该在这一层。

规则不放这一层：取值合法性（`config/validate`）、打码与还原（判定在 `config/validate` 的 `is_masked_key`，还原在 `api/methods/secrets`）、缺省值的计算与落盘（`config/file`）都在写文件的那一端，即 `wem-daemon`。前缀本身是两端约定，`***` 开头的值原样传回表示没改，所以 `MASKED_KEY_PREFIX` 常量留在这里的 `settings/secrets.rs`，判定的那一处留 `wem-daemon/src/config/validate.rs` 的 `is_masked_key`。

数据根、日志、会话目录、配置路径、端口、家目录与文件夹的规范形态也不在这里：它们是「这台机器上的约定」，住 `wem-layout`。跑 git 取分支与变更数同样不在这里：那是内核的采集动作，住 `wem-agent` 的 `folder.rs`。
