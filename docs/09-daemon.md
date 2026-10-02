# Daemon 服务形态（wem-daemon）

> 状态：定稿。
> 实现与文档冲突时，要么改实现要么改文档并注明原因。

## 定位

wem-daemon：进程形态、生命周期、访问边界、接口面。它是个薄壳——业务逻辑全在 wem-core，这里只有初始化编排、连接管理和文件监视。打开 ws/ 目录应该只看到转发和投影，看到业务逻辑就是放错了地方（有一个例外：agent.config.read 的 key 打码是服务边界的投影行为，算转发的一部分）。

## 进程模型：一个 exe，多个子命令

编译产物只有 wem.exe。三个入口（子命令分发，进程身份单一——一个进程要么是客户端、要么是内核）：

- `wem`（默认）：终端界面。启动时探测端口，daemon 没在跑就 spawn 自己加 `daemon` 子命令拉起来
- `wem daemon`：服务模式。完整内核（会话管理、模型路由、工具注册表、hook 引擎）加 HTTP/WS 接口
- `wem run -p "<提示>"`：非交互执行（脚本 / CI），流式输出到 stdout，退出码反映成败

走到这个形态的路：最初是 wem 和 wem-daemon 两个 exe——TUI 启动要先编译 daemon 再跑 TUI 两步，分发拷两个文件。考虑过单二进制硬链接双名（busybox 模式）和维持双 exe，最后选了子命令（Codex 同款：一个 codex 二进制多子命令）。当时的教训：曾立规矩「一个二进制两种模式是偷懒」，后来认识到那否定的其实是「一个进程身份混杂」（既是服务又是客户端），子命令模式进程身份依然单一——文件入口多和身份单一不冲突。

**服务是唯一的状态权威。** 所有会话、所有 agent 状态在 daemon 里。TUI 和桌面端随时可以崩掉重开——状态不丢，重连接上流。这是多端架构的地基（完整调研见 [notes-multi-client-architecture.md](notes-multi-client-architecture.md)）。

## 生命周期：退休（不独立存在）

daemon 由客户端（TUI / 桌面端）唤起使用，生命周期跟着客户端走——不脱离客户端独立存在。全部客户端断开，连续 10 秒无人回连就优雅退出（axum graceful shutdown，在途请求处理完再走）。桌面端与 TUI 拉起的是同一个入口（wem daemon 子命令），没有「手动启动常驻」的例外（2026-10-02 拍板）。

为什么需要退休（这个问题真实踩过）：TUI 退出后 daemon 不再被任何东西需要，但进程还活着——占着 6809 端口（下次编译的新版起不来，编译时「拒绝访问」就是它）、占内存、旧代码的行为还在服务。调研了三家（[notes-multi-client-architecture.md](notes-multi-client-architecture.md) 第五节）：Codex 和 Claude Code 靠架构回避（内核在客户端里或云端），只有我们把常驻 daemon 当主路径，所以只有我们需要这个机制。

实现要点（server.rs 的 retirement_watchdog）：

- **判定只看连接数**（WS 连接的 DashMap）——没有客户端就是没有存在理由：正在跑的任务 / 子 agent 不阻止退休（客户端全关即无人消费结果，留守就是孤儿进程；被中断的任务由下次启动的孤儿修复收尾）。不依赖客户端「退出时通知」——崩溃、被杀、断电时没人通知，连接断开在操作系统层面必然可见，这是唯一全覆盖的信号
- **10 秒宽限**只遮重连抖动：TUI 崩溃的自动重连（退避 1-10 秒）、桌面端热重载都在窗口内救回；超时后客户端下次启动经 ensure_daemon 重新拉起（冷启动约 2 秒，只在无客户端间隙真正发生）。计时器是纯状态（RetirementClock），单测覆盖连续空置语义
- 检查每 2 秒一轮；退休即进程退出，运行中的任务随之中断（事件总线的状态由启动时的 repair_unclosed_turns 与孤儿补物化收尾）

## 访问边界：回环绑定 + Origin 校验

daemon 只监听 127.0.0.1——回环绑定是第一道边界；/ws 握手另校验 Origin：无 Origin 的非浏览器客户端（TUI / Electron 宿主 / VSCode 宿主）放行，浏览器来源只允许本机与 vscode-webview 前缀（挡本机恶意网页连回环端口借 agent 执行命令）。

曾有 token 鉴权（数据目录 token 文件 + WS 握手 ?token= 校验 + 恒时比较），防的威胁是本机浏览器里的恶意网页连 127.0.0.1:6809 借 agent 执行命令。应产品决策整链移除（wem-protocol auth 模块、握手校验、Electron daemon:token IPC、TUI 连接参数一并删除）。若未来要找回这层防护，最小方案是 WS 握手校验 Origin 头（浏览器无法伪造 Origin），不必恢复 token 文件。

## 版本协商：两个标识各管一件事

- **GIT_VERSION**：build.rs 编译期取 git 短哈希加 dirty 标记。标识构建。客户端启动时和 server.info 对比——不一致说明 daemon 是没重启的旧构建（常驻进程的经典坑：改了代码、cargo build 了，但连着的还是旧的）。TUI 连接时警告，Electron main 同样比对
- **PROTOCOL_VERSION**：手维护常量（当前 1）。标识协议语义。做不兼容协议变更时 +1。个人开发期靠 git 版本就够；发布后客户端和 daemon 各自升级漂移，语义版本才是判断「两端能不能对话」的依据

## 热重载

wem.json 变更自动重载（config_watcher.rs）：文件监视事件 300ms 防抖（保存触发的多个事件归并为一次重载；用户写到一半保存是常见形态，保留旧配置下次保存再试，不报错刷屏）。重载内容：providers、模型注册表、hook 引擎。生效语义：下一轮对话——正在跑的 loop 不中断，跑完自然切换。

两阶段提交：daemon 的 config_watcher 读好新配置（config_file.read_config），把它传给 hub.reload_config 构建新注册表和 hook 引擎，全部成功才替换全局状态和配置快照（config_file.commit_config）。任一步失败保留旧态——避免「全局配置是新的一半、运行时是旧的一半」的分裂状态。core 不碰文件系统，读什么、什么时候读都是 daemon 决定。

不在热更范围（要重启）：MCP 连接（重连的副作用大）、数据库路径、端口绑定。

MCP 连接策略：启动时逐 server 独立连接，单个失败记 warn 跳过（不拖垮其他 server，全部失败也正常启动只是没有 MCP 工具）；运行期断线由 McpTool 调用时按需重连（重新 spawn + 握手）重试一次，工具集签名不变——重连只恢复可用性，列表变更仍要重启。

## 接口面

**HTTP 只剩一个：GET /api/v1/health**，返回 status 加两个版本号，免鉴权（只回状态、无敏感数据；鉴权已整链移除）。Electron main 的 daemon 探活用。

历史上 HTTP 还承载过 /api/v1/settings（Electron 时代的遗留，Bearer 鉴权中间件加 CORS 一整套就是为它服务的）。后迁到 WS（settings.get / settings.set 两个 RPC，settings.json 的 KV 读写），HTTP 面收缩到只剩 health，require_token 中间件和 CORS 配置随之删除——web 端的 axios 基座也退役了，renderer 全走 WS。

**WS（/ws）承载其余一切**：JSON-RPC 命名空间见 [01-protocol.md](01-protocol.md)。每连接一个 agent 事件转发任务（订阅内核的全局事件流，按连接推送）——事件推送与连接解耦，客户端断线重连后新连接自动接上流。

## 模块清单

| 模块 | 职责 |
|---|---|
| daemon_main | wem daemon 子命令入口（日志、init、run_server） |
| init | 初始化序列：config → db → providers → tools → runtime（组件构建的单一入口） |
| server | axum 应用（health 路由 + WS 路由）加退休监控（retirement_watchdog） |
| state | DaemonState（持有 SessionManager 的薄容器，ws 与 init 共用） |
| ws/handler | 连接生命周期、握手（回环绑定 + Origin 校验）、method 总路由 |
| ws/agent_rpc | sessions / session / agent / projects 命名空间 |
| ws/knowledge_rpc | documents / blocks 命名空间 |
| ws/audio_rpc | audio.* / config.* 命名空间（语音与配置） |
| ws/broadcaster | 知识库变更（StoreEvent）→ 全部连接的 notification 广播 |
| settings | settings.json 读写（后端不关心 schema，前端管校验） |
| config_file | wem.json 的查找、解析、快照、原子写（从 protocol 下沉） |
| config_watcher | 文件监视、防抖、读新配置传给 hub.reload_config |
| logging | 文件日志（daily 滚动）加 dev 模式控制台输出 |
