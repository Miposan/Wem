# Wem

个人 AI 工作台：AI coding agent + 知识库。一个常驻内核（wem-daemon），多端客户端（终端 TUI / Electron 桌面端 / VSCode 插件）共享同一份数据和会话。

## 仓库结构

- `wem-rs/` — Rust 后端：内核与全部业务逻辑
  - `crates/wem-protocol` — 协议层：客户端与内核共享的类型、配置读写、数据路径、token
  - `crates/wem-core` — 内核：agent 循环、chat_room、provider（三协议接入）、工具、知识库
  - `crates/wem-daemon` — 服务模式库（HTTP/WS 服务器），由 wem 的 daemon 子命令链接
  - `crates/wem-tui` — 终端客户端库
  - `crates/wem` — 入口包与主二进制 `wem`（默认进 TUI；`wem daemon` 进服务模式）
- `wem-web/` — Electron 桌面端（React + shadcn/ui）
- `wem-vscode/` — VSCode 插件
- `docs/` — 设计文档（chat_room 模型、context manager、block 存储等）

## 启动

### 终端 TUI（日常入口）

```bash
cd wem-rs
cargo run -p wem
```

编译产物只有一个 `wem.exe`（终端客户端与服务模式同一份二进制，对齐 Codex 的单二进制形态），一条命令全部编译到位。

运行模型：`wem` 默认是终端客户端，连接常驻后台（没在跑就自动拉起，spawn 自己加 `daemon` 子命令）。开多个终端就是多个客户端共享同一批会话。后台由客户端驱动——**全部客户端断开、连续 10 秒无人回连就自动退出**（不留孤儿进程；这是唯一形态，没有「手动常驻」的例外）。判定只看 WS 连接数，正在跑的任务不阻止退休；被中断的任务由下次启动的孤儿修复收尾。

模型 key 需要在启动的终端里设置（PowerShell）：

```powershell
$env:DEEPSEEK_API_KEY = "sk-..."
```

也可以不设环境变量，在 `.wem_develop/wem.json` 的 provider 里直接写 `api_key`。

### 桌面端（wem-web）

```bash
cd wem-web
npm install
npm run dev
```

开发模式自动找 `wem-rs/target/debug/wem.exe`（没在线就以 daemon 子命令拉起），改完 Rust 代码 `cargo build` 后重启桌面端即用新版。`WEM_DAEMON_BIN` 环境变量可指定别的 wem 可执行文件路径。

### 单独跑 daemon（调试用）

```bash
cd wem-rs
cargo run -p wem -- daemon
```

端口按构建模式取默认值：debug 构建 6810、release 构建 6809（`wem-protocol` 的 `default_port`），`WEM_PORT` 可覆盖。健康检查（免鉴权，带版本号）：`http://127.0.0.1:6810/api/v1/health`（开发构建）。

## 数据放哪（开发 / 生产两套）

- 开发模式（debug 编译，或 `WEM_ENV=dev`）：全部收在仓库根 `.wem_develop/` 下——`wem.json` 配置、`wem.db` 数据库、`logs/` 日志、`token` 鉴权钥匙。删掉整个文件夹即重置开发数据
- 生产模式（release 编译，或 `WEM_ENV=prod`）：数据在 `~/.wem/`（Windows 是 `C:\Users\<用户名>\.wem\`）
- 环境变量：`WEM_ENV` 显式指定模式、`WEM_DATA_ROOT` 把数据根整个搬家、`WEM_CONFIG` 直接指定配置文件

## 模型配置

启动 TUI 后输入 `/config`：

1. 配 provider：标识（id）、接口地址（base_url）、协议（wire）、API key
2. 编辑页按 `r` 从服务商拉取模型列表——拉取成功说明地址和 key 都配对了（兼作连接测试）
3. 列表第一行「默认模型」按 Enter 选定新会话用的模型

key 的两种给法：provider 的 `api_key` 字段（明文，优先）或 `env_key` 环境变量名（key 不落盘）；两者都不给适用于本地无鉴权端点（如 ollama）。

## 测试与检查

```bash
cd wem-rs
cargo test --workspace
cargo clippy --workspace --all-targets   # 零警告是 baseline
```
