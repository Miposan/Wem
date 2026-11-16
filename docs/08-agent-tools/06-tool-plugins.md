# App 协议与工具扩展

## App 解决什么

App 是工具能力的发布单位。它把一组 operation 组织在一个稳定 id 下，向模型和客户端声明能力，向宿主声明并发和可见性。App 自己管理领域状态；宿主只管理目录、实例存活状态、调用句柄和外部控制面。

```mermaid
flowchart TB
    model["模型"] -->|"operation 调用"| toolset["AgentToolSet<br/>当前 Step 快照"]
    registry["AppRegistry<br/>App manifest + operation"] --> toolset
    toolset --> executor["统一执行链"]
    executor --> apphost["AppHost<br/>Session 内实例状态"]
    executor --> permission["PermissionEngine"]
    executor --> tasks["TaskRegistry<br/>外部控制面"]
```

子 Agent 的 `spawn_agent`、`send_to_sub_agent`、`send_to_main` 等运行时协议操作不属于 App，仍由会话域单独注入。

## 语义协议

核心协议对象在 `wem-protocol`：

```text
AppManifest        App id、版本、标题和 operation 清单
AppOperationSpec  operation 声明、可见性与并发类别
AppInvokeOutcome  Completed(AppResult) / Accepted(handle)
AppEvent          状态、进度、输出、通知、完成与失败
AppState          Running / Stopped / Failed
```

operation 可见性分三类：

```text
Model     进入 AgentToolSet，可被模型调用
Client    只给客户端管理界面调用
Internal  只给宿主或 App 自己使用
```

并发声明分三类：

```text
Safe        可并入并发批
Exclusive   同一 App 内串行
Resource(k) 按资源 key 串行，不同资源可并发
```

内置实现当前仍复用既有 `Tool` 执行体，`AppRegistry` 负责把它们投影成 App manifest；`ToolApp` trait 是外部 App 的语义端口，不绑定 stdio 或 WebSocket 传输。

## 实例与状态

- 全局目录是 `AppRegistry`；
- 每个 Session 有一个 `AppHost`；
- 内置 App 常驻目录，首次 operation 调用时进入 `Running`；
- App 内部状态和存储由 App 自己决定，宿主不提供 KV、snapshot 或恢复协议；
- 卸载时有运行中调用则拒绝，旧 Step 快照继续执行完。

`app_list` / `app_get` 显示当前角色和工具白名单可发现的 App 与 operation；被角色或白名单隐藏的名称不下发。核心 App 直接进入 `AgentToolSet`；Web 和 MCP 这类可选 App 默认只出现在目录中，调用 `app_set_enabled` 后在下一个 Step 展开 schema。工具 schema 预算不足时，已启用但未展开的 App 标记为 deferred。

## Shell App

`builtin:shell` 是第一个完整 App，保留唯一 operation：`shell_exec`。

它支持三种使用方式：

```text
前台命令      等待一段时间，超时自动转后台
后台命令      立即返回任务句柄，完成时通知 Agent
持久进程      返回 process_id，可续写 stdin 与增量读取输出
```

Shell backend 由 daemon 配置解析：Windows 默认 PowerShell，可配置 PowerShell、pwsh 或 cmd；Unix 默认 `sh`，可配置 bash 等 POSIX 解释器。`app_list / app_get` 会显示当前 backend 和应使用的语法，`shell_exec` 的工具说明使用同一来源。前台和持久进程按资源串行，后台任务独立运行；输出、状态和停止入口由 `TaskRegistry` 统一暴露。

## MCP

MCP 工具按 `mcp:<server>` 成为 App。连接失败不影响其他 App；调用失败会清理连接并重连一次。当前并发修复为：连接状态锁只用于取句柄，网络调用期间不持锁，多个只读 MCP operation 可以并发。

运行期 `tools/list_changed` 会重新发现工具并按 server 原子替换；AppRegistry 递增 generation，Session 元数据收到新的 apps_generation。当前 Step 继续使用旧快照，下一 Step 使用新集合。

## 外部 App 后续

第三方 App 需要补：

```text
manifest 文件与签名
安装授权与版本升级
stdio / WS transport adapter
文件、网络、secret 的能力代理
卸载时的资源收降策略
```

这些属于外部 App 阶段；内核先保持语义协议稳定，不把传输细节混进 App 生命周期。
