# Daemon 服务形态（wem-daemon）

> 状态：定稿。2026-08-22 首次成文。
> 本文档是服务层的实施蓝图；实现与本文冲突时，要么改实现要么改文档并注明原因。

## 进程模型

编译产物只有一个 wem.exe。默认进终端界面；wem daemon 子命令进服务模式。终端界面启动时探测端口，没发现服务就 spawn 自己加 daemon 参数把它拉起来。

服务模式包含完整的内核（wem-core 的 AgentHub：房间管理、模型路由、工具注册表、hook 引擎），是唯一的状态权威。桌面端（Electron）也连它——找 wem.exe、以 daemon 参数拉起、走同一条 WS 协议。

这是参考 Codex 的单二进制形态（一个 codex 二进制多子命令）之后拍板的（2026-08-20，binary_composition_root 记录）：进程身份单一、文件入口可以多个。

## 生命周期：常驻和退休

服务有两种启动方式，行为不同：

**手动启动**（直接跑 wem daemon）常驻，直到进程被杀。调试看日志、以后放服务器都用这种。

**被前端拉起**（--managed 标志，TUI 和 Electron 拉起时都带）有退休机制：客户端全部断开、没有任何回复在进行中，连续 60 秒无人回连，就优雅退出。宽限期挡住正常重启的间隙（TUI 关了再开、桌面端热重载）。

为什么需要退休：TUI 退出后服务不再被任何东西需要，留着就是孤儿进程——占端口（下次编译的新版起不来）、占内存。这个问题的调研记录在 multi-client-architecture.md 第五节。

实现要点：daemon 自己数 WS 连接（连接注册表）加查 hub.has_active_work（房间在干活就不算空闲），不依赖客户端退出时通知——连接断开在操作系统层面必然可见，客户端崩溃、被杀、断电全覆盖。

## 鉴权

一条 64 位十六进制 token（两个 UUID 拼接），存在数据目录的 token 文件里，daemon 首次启动时生成。WS 握手带 ?token= 参数（浏览器 WebSocket 不能自定义 header，所以用 query），对不上回 401。设计目的：浏览器网页拿不到磁盘上的 token 文件，就进不来本机端口借 agent 执行命令。

## 版本协商

两个标识配合用：

- GIT_VERSION：git 短哈希加 dirty 标记，build.rs 编译期生成。标识构建。客户端启动时和 server.info 对比，不一致说明 daemon 是没重启的旧版（服务是常驻进程，改完代码不重启就连着旧的）
- PROTOCOL_VERSION：手维护的常量（当前 1）。标识协议语义。做不兼容的协议变更时 +1

## 热重载

wem.json 变更时自动重载（config_watcher.rs），300ms 防抖（保存后静默窗口，事件风暴归并为一次）。重载内容：providers、模型注册表、hook 引擎。生效语义：下一轮对话（正在跑的 turn 不中断）。不在热更范围（要重启）：MCP 连接、数据库路径。

reload 走两阶段提交（hub.reload_config）：先构建全部新配置，全部成功才替换状态，任一步失败保留旧态——避免「全局新配置配运行时旧状态」的分裂。

## 接口面

HTTP 只剩一个：GET /api/v1/health（返回 status 和两个版本号，免鉴权——探活发生在拿到 token 之前，且只回状态无敏感数据）。历史上 HTTP 还承载过 settings 端点，2026-08-22 迁到 WS 后删除（settings.get / settings.set 两个 RPC），require_token 中间件和 CORS 配置随之退役。

其余全部走 WS（/ws）上的 JSON-RPC，命名空间目录见 protocol.md。服务模块本身不含业务逻辑——只有转发和投影（例如 agent.config.read 的 api_key 打码是服务边界的投影行为）。

## 模块清单

| 模块 | 职责 |
|---|---|
| daemon_main | wem daemon 子命令入口（日志、初始化、run_server） |
| init | 初始化序列：config → db → provider → tools → runtime |
| server | axum 应用（health 路由 + WS 路由 + 退休监控） |
| state | AgentState（AgentHub 的容器） |
| ws/handler | 连接生命周期 + method 总路由 |
| ws/agent_rpc | chat_rooms/chat_room/agent/projects 命名空间 |
| ws/knowledge_rpc | documents/blocks 命名空间 |
| ws/broadcaster | 知识库变更 → 全部连接的 notification 广播 |
| settings | settings.json 读写（KV 存储，前端管 schema） |
| config_watcher | 文件监视 + 防抖 + 热重载 |
| logging | 文件常驻日志（daily 滚动）+ dev 控制台 |
