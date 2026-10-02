# Wem 架构总览

> 状态：定稿（2026-10-02）。
> 讲**结构**：仓库怎么切、有哪些 crate 与模块、怎么启动。**不讲 agent 执行细节**（循环、上下文、压缩那些在 agent-loop/）；crate 之间的接口契约在同目录 [interfaces.md](interfaces.md)。
> 读者假定会编程、懂 Rust，但不了解本项目。

## 一句话

Wem 是个人 AI 工作台：一个 coding agent + 知识库。一个**常驻内核**（daemon）持有全部状态，多个客户端（终端 TUI、Electron 桌面端、VSCode 插件）通过 WebSocket 连它，共享同一份会话与数据。

## 仓库结构

```
wem-rs/        Rust 后端——内核与全部业务逻辑（四个 crate）
wem-web/       Electron 桌面端（React + shadcn/ui）
wem-vscode/    VSCode 插件端（TypeScript）
docs/          设计文档（本夹 architecture/ 是总览与接口）
```

## 运行形态：一个内核，多端共享

编译产物只有一个 `wem.exe`，子命令分发（进程身份单一——一个进程要么是客户端、要么是内核）：

- `wem`（默认）— 终端客户端。启动时探测端口，内核没在跑就 spawn 自己加 `daemon` 子命令拉起，然后 WS 连上去
- `wem daemon` — 服务模式：完整内核 + HTTP/WS 接口
- `wem run -p "<提示>"` — 非交互执行（脚本 / CI）

**内核由客户端驱动**：全部客户端断开、连续 10 秒无人回连就自动退出（不留孤儿进程）。桌面端与 TUI 拉起的是同一个入口。

## 分层与依赖

```
wem-protocol   纯类型契约（三端共享的协议）
     ▲
wem-core       内核业务逻辑
     ▲
wem-daemon     进程形态与接口（薄壳）
     ▲
客户端          wem-tui（终端）· wem-web（桌面）· wem-vscode（编辑器）
```

- **protocol 是契约**：客户端和内核共享的类型都在这层，**零执行逻辑**。TUI / 桌面端**只依赖 protocol、不依赖 core**——内核怎么改，客户端不用重编；协议一变，两端编译时立刻报错。
- **core 是内核**：所有业务逻辑在这里。
- **daemon 是薄壳**：打开 `ws/` 只应看到转发和投影，看到业务逻辑就是放错了地方。
- 分层单向：上层只用下层。

## crate 与模块地图

### wem-protocol（约 2000 行，纯类型）

三端共享的约定：消息长什么样、有哪些事件、RPC 怎么编解码、配置怎么读写。

| 模块 | 放什么 |
|---|---|
| `message` | 消息与内容块（Text / Thinking / ToolUse / ToolResult / Image…） |
| `event` | `AgentEvent`（循环对外广播的事件）、`Phase`、`AgentState` |
| `rpc` | RPC 方法名常量（**唯一来源**，daemon 与客户端都引它） |
| `jsonrpc` | JSON-RPC 2.0 编解码、错误码、`PROTOCOL_VERSION` |
| `session` | `AgentConfig`、建房请求、`SessionRoster`、`DeliveryMode`、`MessageSource` |
| `config` | 配置文件类型、读、API key 打码 |
| `permission` | 权限规则与决策四态 |
| `knowledge` | `Block`、`Document` |
| `provider` | `ProviderInfo`、`ModelInfo`、`WireApi` |
| `context` | `ContextPolicy`、默认窗口 |
| `injection` | 环境注入片段格式 |
| `paths` | 数据 / 配置 / 日志路径 |
| `project` | 项目锚定（项目根、项目名、git 状态） |
| 其他 | `hooks`、`stats`、`commands`（命令表）、`audio` |

### wem-core（内核）

| 模块 | 放什么 |
|---|---|
| `agent/runtime/` | 执行体：`AgentRuntime`（agent.rs）、循环驱动、工具批次执行、checkpoint |
| `agent/context/` | 上下文组装：组装管线、压缩、环境注入、系统提示、计量、校验、项目说明书 |
| `agent/sessions/` | 会话：`Session`（房间）、`SessionManager`（会话表 + 装配）、事件定义与流、子 agent 池、watchers、快照 |
| `agent/tools/` | 工具：`Tool` trait、注册表、各工具实现、文件守卫、危险命令判定、MCP、工具面裁剪 |
| `agent/permission/` | 权限引擎：判定链、规则、危险路径 / 命令安全 |
| `agent/provider/` | 模型接入：三家客户端（Chat / Responses / Anthropic）+ 模型发现、注册表、重试 |
| `agent/tasks/` | 统一长任务登记表（子 agent / 后台命令 / 进程） |
| `agent/exec/` | 后台进程（起 shell、PTY / 管道、输出落盘） |
| `agent/hooks.rs` · `agent/stats.rs` | hook 引擎 · 统计 |
| `knowledge/` | 知识库：`DocumentStore` / `BlockStore` 契约、SQLite 实现、Loro 同步后端 |
| `repo/` | SQLite 访问：schema、初始化、会话 / 子 agent / 后台任务的 repo |
| `audio/` · `config.rs` · `error.rs` · `util/` | 语音输入 · 全局配置 · 错误 · 小工具 |

### wem-daemon（服务形态）

| 模块 | 职责 |
|---|---|
| `daemon_main` | `wem daemon` 子命令入口 |
| `init` | 初始化序列：config → db → providers → tools → 会话管理器（组件构建的单一入口） |
| `server` | axum 应用（health + WS 路由）+ 退休监控 |
| `state` | `DaemonState`（持有会话管理器的薄容器） |
| `ws/` | 连接生命周期、握手（回环绑定 + Origin 校验）、各命名空间路由（agent / knowledge / audio）、变更广播 |
| `config_file` · `config_watcher` | wem.json 的查找 / 解析 / 原子写 · 文件监视热重载 |
| `settings` · `logging` | settings.json 读写 · 文件日志 |

### wem-tui（终端客户端 + 主二进制）

| 模块 | 职责 |
|---|---|
| `main.rs` | CLI 定义 + 命令分发（TUI / daemon / run） |
| `process.rs` | 确保内核在跑（ensure_daemon） |
| `run.rs` | 事件主循环（键 / 鼠标 / tick → 状态 → 绘制） |
| `ws_client.rs` · `daemon_api.rs` | WS 连接实现 · 客户端对后端的抽象接口 |
| `headless.rs` | `wem run` 非交互执行 |
| `app/` | 状态机（输入、对话、agent 通信、按键、执行单元、滚动…） |
| `ui/` | 渲染层（布局、对话、输入框、提问、审批、执行单元条、主题…） |
| `commands.rs` · `ide_context.rs` · `markdown_blocks.rs` | 斜杠命令 · IDE 上下文采集 · Markdown 解析 |

### wem-web（桌面端）

Electron 三层：**main**（Node，进程与 daemon 生命周期管理）、**preload**（桥接）、**renderer**（React + shadcn/ui，全走 WS）。与 TUI 是同协议的另一端。

### wem-vscode（编辑器插件）

TypeScript 扩展：聊天面板（复用 web 的渲染栈，经宿主转发连 daemon）+ 编辑器集成 + IDE 上下文 IPC。

## 启动流程

**`wem daemon`（内核）**

```
daemon_main::run_daemon(host, port)
  → 初始化日志
  → init 序列：读配置 → 开数据库（含崩溃修复：未闭合的 loop 补闭合）
             → 构建 provider 注册表 → 构建工具注册表 → 建会话管理器
  → server::run_server：起 axum（GET /api/v1/health + /ws）+ 退休监控
```

**`wem`（终端客户端）**

```
main.rs 解析参数
  → run_tui：ensure_daemon(port)（探测端口，没在跑就 spawn `wem daemon --host --port`）
  → WS 连 ws://127.0.0.1:<port>/ws
  → run()：事件循环（双速 tick：活跃 80ms / 空闲 500ms）
```

桌面端 / VSCode 端同理：先确保 daemon 在跑，再连同一端口。

## 数据与配置放哪

- **开发**（debug 编译或 `WEM_ENV=dev`）：全部收在仓库根 `.wem_develop/`——配置、数据库、日志
- **生产**（release 编译或 `WEM_ENV=prod`）：`~/.wem/`
- 环境变量：`WEM_ENV`（模式）、`WEM_DATA_ROOT`（数据根搬家）、`WEM_CONFIG`（指定配置文件）、`WEM_PORT`（连接端口）

## 编译与运行

```bash
cd wem-rs
cargo run -p wem-tui            # 起终端客户端（自动拉起内核）
cargo test --workspace          # 测试
cargo clippy --workspace --all-targets   # 零警告是 baseline
```

## 下一步

- 想知道各 crate 之间怎么对接（trait / 公开入口）：[interfaces.md](interfaces.md)
- 想知道 agent 内部怎么跑（循环、上下文、工具批次、持久化）：见 `docs/agent-loop/`
