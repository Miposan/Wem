# Daemon 服务形态（wem-daemon）

> 状态：定稿。2026-08-22 首次成文，同日重写为完整版。
> 本文档是服务层的实施蓝图；实现与文档冲突时，要么改实现要么改文档并注明原因。

## 这份文档管什么

wem-daemon（约 NaN 行）：进程形态、生命周期、鉴权、接口面。它是个薄壳——业务逻辑全在 wem-core，这里只有初始化编排、连接管理和文件监视。打开 ws/ 目录应该只看到转发和投影，看到业务逻辑就是放错了地方（有一个例外：agent.config.read 的 key 打码是服务边界的投影行为，算转发的一部分）。

## 进程模型：一个 exe，两种模式

编译产物只有 wem.exe。两个入口：

- `wem`（默认）：终端界面。启动时探测端口，daemon 没在跑就 spawn 自己加 daemon 参数拉起来
- `wem daemon`：服务模式。完整内核（AgentHub：房间管理、模型路由、工具注册表、hook 引擎）加 HTTP/WS 接口

走到这个形态的路（2026-08-20 拍板）：最初是 wem 和 wem-daemon 两个 exe——TUI 启动要先编译 daemon 再跑 TUI 两步，分发拷两个文件。考虑过单二进制硬链接双名（busybox 模式）和维持双 exe，最后选了子命令（Codex 同款：一个 codex 二进制多子命令）。当时记录的教训：2026-08-14 曾立规矩「一个二进制两种模式是偷懒」，后来认识到那否定的其实是「一个进程身份混杂」（既是服务又是客户端），子命令模式进程身份依然单一——文件入口多和身份单一不冲突。

**服务是唯一的状态权威。** 所有会话、所有 agent 状态在 daemon 里。TUI 和桌面端随时可以崩掉重开——状态不丢，重连接上流。这是多端架构的地基（完整调研见 multi-client-architecture.md）。

## 生命周期：常驻与退休

两种启动方式行为不同：

**手动启动**（直接 wem daemon）常驻到被杀。使用场景：调试看日志（前台跑）、未来放服务器。显式启动显式管理，尊重用户意图。

**被前端拉起**（--managed，TUI 和 Electron 拉起时都带）有退休机制：全部客户端断开、没有任何回复在进行中，连续 60 秒无人回连，优雅退出（axum graceful shutdown，在途请求处理完再走）。

为什么需要退休（这个问题真实踩过）：TUI 退出后 daemon 不再被任何东西需要，但进程还活着——占着 6809 端口（下次编译的新版起不来，编译时「拒绝访问」就是它）、占内存、旧代码的行为还在服务。调研了三家（multi-client-architecture.md 第五节）：Codex 和 Claude Code 靠架构回避（内核在客户端里或云端），只有我们把常驻 daemon 当主路径，所以只有我们需要这个机制。

实现要点：

- **计数靠连接注册表**（WS 连接的 DashMap）加 hub.has_active_work（房间在干活就不算空闲——先把活干完再退）。不依赖客户端「退出时通知」——崩溃、被杀、断电时没人通知，连接断开在操作系统层面必然可见，这是唯一全覆盖的信号
- **60 秒宽限**挡正常重启的间隙：TUI 关了马上重开、桌面端热重载，几秒的断连不该杀 daemon。宽限期里有人回连就重置
- **has_active_work 的 try_lock 技巧**：runtime 锁被 turn 主流程占着本身就说明在干活，锁拿不到直接算活跃

## 鉴权：一条 token

64 位十六进制 token（两个 UUID 拼接），daemon 首次启动生成，存数据目录的 token 文件。WS 握手带 ?token= 参数——为什么用 query 不用 header：浏览器原生 WebSocket 不能自定义 header。对不上回 401。

防的威胁模型：本机浏览器里打开的网页（被恶意页面诱导访问 127.0.0.1:6809）借你的 agent 执行命令。网页拿不到磁盘上的 token 文件，所以进不来。对比信任边界：Electron renderer 经 IPC 找 main 要 token——它是本机应用的一部分，有资格拿。

恒时比较（token_matches）防时序攻击——个人工具上属于顺手做对的级别。

## 版本协商：两个标识各管一件事

- **GIT_VERSION**：build.rs 编译期取 git 短哈希加 dirty 标记。标识构建。客户端启动时和 server.info 对比——不一致说明 daemon 是没重启的旧构建（常驻进程的经典坑：改了代码、cargo build 了，但连着的还是旧的）。TUI 连接时警告，Electron main 同样比对
- **PROTOCOL_VERSION**：手维护常量（当前 1）。标识协议语义。做不兼容协议变更时 +1。个人开发期靠 git 版本就够；发布后客户端和 daemon 各自升级漂移，语义版本才是判断「两端能不能对话」的依据

## 热重载

wem.json 变更自动重载（config_watcher.rs）：文件监视事件 300ms 防抖（保存触发的多个事件归并为一次重载；用户写到一半保存是常见形态，保留旧配置下次保存再试，不报错刷屏）。重载内容：providers、模型注册表、hook 引擎。生效语义：下一轮对话——正在跑的 turn 不中断，跑完自然切换。

两阶段提交：daemon 的 config_watcher 读好新配置（config_file.read_config），把它传给 hub.reload_config 构建新注册表和 hook 引擎，全部成功才替换全局状态和配置快照（config_file.commit_config）。任一步失败保留旧态——避免「全局配置是新的一半、运行时是旧的一半」的分裂状态。core 不碰文件系统，读什么、什么时候读都是 daemon 决定。

不在热更范围（要重启）：MCP 连接（重连的副作用大）、数据库路径、端口绑定。

MCP 连接策略：启动时逐 server 独立连接，单个失败记 warn 跳过（不拖垮其他 server，全部失败也正常启动只是没有 MCP 工具）；运行期断线由 McpTool 调用时按需重连（重新 spawn + 握手）重试一次，工具集签名不变——重连只恢复可用性，列表变更仍要重启。

## 接口面

**HTTP 只剩一个：GET /api/v1/health**，返回 status 加两个版本号，免鉴权（探活发生在拿到 token 之前，且只回状态无敏感数据）。Electron main 的 daemon 探活用。

历史上 HTTP 还承载过 /api/v1/settings（Electron 时代的遗留，Bearer 鉴权中间件加 CORS 一整套就是为它服务的）。2026-08-22 迁到 WS（settings.get / settings.set 两个 RPC，settings.json 的 KV 读写），HTTP 面收缩到只剩 health，require_token 中间件和 CORS 配置随之删除——web 端的 axios 基座也退役了，renderer 全走 WS。

**WS（/ws）承载其余一切**：JSON-RPC 命名空间见 protocol.md。每连接一个 agent 事件转发任务（订阅 hub 的全局事件流，按连接推送）——事件推送与连接解耦，客户端断线重连后新连接自动接上流。

## 模块清单

| 模块 | 职责 |
|---|---|
| daemon_main | wem daemon 子命令入口（日志、init、run_server） |
| init | 初始化序列：config → db → providers → tools → runtime（组件构建的单一入口） |
| server | axum 应用（health 路由 + WS 路由）加退休监控（retire_when_idle） |
| state | AgentState（AgentHub 的薄容器） |
| ws/handler | 连接生命周期、握手鉴权、method 总路由 |
| ws/agent_rpc | chat_rooms / chat_room / agent / projects 命名空间 |
| ws/knowledge_rpc | documents / blocks 命名空间 |
| ws/broadcaster | 知识库变更（StoreEvent）→ 全部连接的 notification 广播 |
| settings | settings.json 读写（后端不关心 schema，前端管校验） |
| config_file | wem.json 的查找、解析、快照、原子写（2026-08-27 从 protocol 下沉） |
| config_watcher | 文件监视、防抖、读新配置传给 hub.reload_config |
| logging | 文件日志（daily 滚动）加 dev 模式控制台输出 |
