# 工具扩展与插件协议

## 插件协议解决什么

插件是工具能力的发布单位。它把一组 operation 组织在一个稳定 id 下，向模型和客户端声明能力，向宿主声明并发和可见性。插件自己管理领域状态；宿主只管理目录、实例存活状态、调用句柄和外部控制面。

```mermaid
flowchart TB
    model["模型"] -->|"operation 调用"| toolset["AgentToolSet<br/>当前 Step 快照"]
    registry["ToolRegistry<br/>插件 manifest + operation"] --> toolset
    toolset --> executor["统一执行链"]
    executor --> pluginhost["PluginHost<br/>Session 内实例状态"]
    executor --> permission["PermissionEngine"]
    executor --> tasks["TaskRegistry<br/>外部控制面"]
```

子 Agent 的 `spawn_agent`、`send_to_sub_agent`、`send_to_main` 等运行时协议操作不属于任何来源，仍由会话域单独注入。

## 语义协议

核心协议对象在 `wem-protocol`：

```text
PluginManifest        插件 id、版本、标题和 operation 清单
PluginOperationSpec  operation 声明、可见性与并发类别
PluginInvokeOutcome  Completed(PluginResult) / Accepted(handle)
PluginEvent          状态、进度、输出、通知、完成与失败
PluginState          Running / Stopped / Failed
```

operation 可见性分三类：

```text
Model     进入 AgentToolSet，可被模型调用
Client    只给客户端管理界面调用
Internal  只给宿主或插件自己使用
```

并发声明分三类：

```text
Safe        可并入并发批
Exclusive   同一插件内串行
Resource(k) 按资源 key 串行，不同资源可并发
```

内置实现当前仍复用既有 `Tool` 执行体，`ToolRegistry` 负责把它们投影成插件 manifest；`ToolPlugin` trait 是外部插件的语义端口，不绑定 stdio 或 WebSocket 传输。

## 实例与状态

- 全局目录是 `ToolRegistry`；
- 每个 Session 有一个 `PluginHost`；
- 内置来源常驻目录，首次 operation 调用时进入 `Running`；
- 插件内部状态和存储由插件自己决定，宿主不提供 KV、snapshot 或恢复协议；
- 卸载时有运行中调用则拒绝，旧 Step 快照继续执行完。

`source_list` / `source_get` 显示当前角色和工具白名单可发现的来源与 operation；被角色或白名单隐藏的名称不下发。核心来源直接进入 `AgentToolSet`；Web 和 MCP 这类可选来源默认只出现在目录中，调用 `source_set_enabled` 后在下一个 Step 展开 schema。工具 schema 预算不足时，已启用但未展开的来源标记为 deferred。

## Shell 来源

`builtin:shell` 是第一个完整的来源，保留唯一 operation：`shell_exec`。

它支持两种使用方式：

```text
前台命令      等待一段时间，超时自动转后台
后台命令      立即返回任务句柄，完成时通知 Agent
```

Shell backend 由 daemon 配置解析：Windows 默认 PowerShell，可配置 PowerShell、pwsh 或 cmd；Unix 默认 `sh`，可配置 bash 等 POSIX 解释器。`source_list / source_get` 会显示当前 backend 和应使用的语法，`shell_exec` 的工具说明使用同一来源。`shell_exec` 不是并发安全工具，同一批里前台命令串行执行，后台任务独立运行；输出、状态和停止入口由 `TaskRegistry` 统一暴露。

### 交互进程能力已移除

`shell_exec` 曾经有过第二种形态：起一个跨工具调用存活的进程，用 `process_id` 续读输出、用 `stdin` 喂输入，用来驱动 REPL 或调试器。这条链路已经整条删除，原因三条：

- 没有 PTY。Windows 侧当初只能走管道，`stdin` 交互实际只在 Unix 成立；行式交互对 REPL 的体验也差（提示符与回显错位、颜色码污染输出）。
- 行式 REPL 价值低。查文档、跑测试这类需求由一次性命令加 `run_in_background` 就能覆盖。
- 重构后接线丢失。2026-10 的运行时重构删去了进程创建点，消费端全部失效，工具提示却还在承诺 `process_id`，模型因此被教着用一个不存在的能力。

现在工具只有一种调用形态：给一条命令。前台等待（默认 5 秒、上限 10 秒）后仍未结束就转后台；长命令用 `run_in_background` 直接起任务，输出用 `task_output` 增量读，停止用 `task_terminate`。

将来真要接交互进程，有三个现成的接入点：

1. 解析侧：`ShellInvocation` 是枚举，加一个变体并在 `shell_exec/args.rs` 里解析；工具参数 struct 同步加字段（schema 自动跟随），`shell_exec/facts.rs` 决定把哪些参数当命令事实交给权限引擎。
2. 任务域：新增 `TaskKind`，并为该实体实现 `TaskOutputSource` 与 `TaskRecord.stop`。登记行、`task_output`、`task_terminate`、完成通知都由现有机制提供，`tasks/registry.rs` 不按种类分派。
3. 资源侧：`ExecutionResources` 加回一个资源槽（`for_session` 里装配），会话销毁时在 `SessionManager::destroy_loaded_session` 补一处清理。

需要真正的终端语义（TUI 程序、进度条、颜色）时，引 `portable-pty`（Unix PTY）与 ConPTY（Windows）实现同一组 trait。ConPTY 有三个已知问题：子进程退出后输出管道不返 EOF、初始化产生 DSR 噪音、master 提前 drop 导致生命周期脆弱。

## MCP

MCP 工具按 `mcp:<server>` 成为来源。连接失败不影响其他来源；调用失败会清理连接并重连一次。并发上的约束是：连接状态锁只用于取句柄，网络调用期间不持锁，多个只读 MCP operation 可以并发。

运行期 `tools/list_changed` 会重新发现工具并按 server 原子替换；ToolRegistry 递增 generation，Session 元数据收到新的 tools_generation。当前 Step 继续使用旧快照，下一 Step 使用新集合。

## 外部插件后续

第三方插件需要补：

```text
manifest 文件与签名
安装授权与版本升级
stdio / WS transport adapter
文件、网络、secret 的能力代理
卸载时的资源收降策略
```

这些属于外部插件阶段；内核先保持语义协议稳定，不把传输细节混进插件生命周期。
