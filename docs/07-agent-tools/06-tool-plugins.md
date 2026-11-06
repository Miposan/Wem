# Agent 工具插件化

Wem 的工具扩展要解决一个矛盾：内核必须稳定、可审计、可恢复，而工具能力又要能随项目、来源和用户配置增长。把所有第三方代码直接编进 daemon，会让任何一个插件崩溃变成内核崩溃；把所有能力都暴露给插件，又会绕过权限和审计。

这篇采用分层答案：

> 工具声明统一进 `ToolRegistry`；`ToolProvider` 只负责安装；所有执行仍走统一的工具执行链；外部扩展先走 MCP 进程。

## 一、先分清四种扩展

Agent 工具插件只解决“模型能调用一个新工具”。其它扩展不要混进同一个接口：

| 扩展          | 回答的问题             | 归属           |
| ------------- | ---------------------- | -------------- |
| Tool plugin   | 模型能调用什么新工具   | 工具系统       |
| Skill         | 什么时候按什么流程做事 | 上下文与提示层 |
| Slash command | 用户如何触发一个动作   | 客户端命令层   |
| Hook          | 生命周期事件要不要干预 | Hook 系统      |

同一个包可以同时提供这四类扩展，但 manifest 里必须分开声明，内核也分开通用。

## 二、三类工具来源

```mermaid
flowchart TB
    model["Model Tool Call"] --> executor["Tool Executor"]
    executor --> permission["Permission Engine"]
    permission --> registry["Tool Registry<br/>origin + generation"]
    registry --> builtin["Built-in source<br/>Rust tools"]
    registry --> mcp["MCP Provider<br/>external process"]
    registry --> future["受限来源<br/>WASM / future"]

    builtin --> core["Core capabilities<br/>fs / shell / tasks / ask"]
    mcp --> process["Plugin process"]
    future --> sandbox["Sandbox"]
```

### 内置来源

文件、搜索、补丁、shell、任务、ask_user 等内置工具继续编译进 `wem-core`。它们是可信代码，可以实现 `FsTool`、`ShellTool` 这类能力面，把路径和命令交给权限引擎。

内置工具直接由 `ToolRegistry` 注册，不需要动态加载。

### MCP Provider

外部工具第一版统一走 MCP。MCP server 可以是：

- stdio 子进程；
- Streamable HTTP 服务；
- 项目自带的可执行脚本；
- 团队私有的工具网关。

MCP 是进程边界。插件崩溃、阻塞或失控时，daemon 仍能继续服务。

### 受限来源

未来若需要纯计算、格式转换、小型本地工具，再引入 WASM。它解决沙箱内的 CPU 型扩展，不适合作为第一版通用插件运行时。

## 三、注册表条目

每个工具条目除了执行器，还必须记录来源：

```rust
enum ToolOrigin {
    BuiltIn,
    Mcp { server: String },
    Plugin { id: String },
}
```

来源决定：

1. 工具如何被卸载或重建；
2. 权限提示里显示谁提供该工具；
3. Agent 工具面按来源过滤；
4. 历史审计知道当时调用的是哪个来源。

注册表每次增删工具都会生成新的 `generation`。一个 Step 开始时把注册表和 Agent 筛选策略解析成 `AgentToolSet`；Step 内声明与执行都使用这份快照，下一个 Step 才重新解析。这样模型看到的工具声明和实际执行入口不会在同一步内漂移。

## 四、命名与版本

外部工具名带来源前缀：

```text
mcp__<server>__<tool>
plugin__<package>__<tool>
```

内置工具保持稳定公共名。外部工具名做规范化：非法字符替换、超长截断后追加短哈希，避免不同长名截断后冲突。

工具调用落盘时记录：

```text
tool name
origin id
provider version
tool version
registry generation
```

工具升级后，历史调用仍能解释“当时调用的是哪个版本”。

## 五、权限模型

内置工具能在调用前交出路径或命令：

```text
FsTool::path_targets
ShellTool::command_target
```

外部工具的参数对内核是黑盒，不能只靠 schema 推断权限。权限分两层。

### 安装授权

manifest 声明插件需要的能力：

```json
{
  "permissions": {
    "network": ["https://api.github.com"],
    "fs": {
      "read": ["reports/**"],
      "write": []
    },
    "secrets": ["GITHUB_TOKEN"]
  }
}
```

安装时向用户展示并确认。

### 调用判定

具体调用仍进入 Permission Engine。MCP 的 `destructiveHint` 只能收严，不能放宽；`readOnlyHint` 可以让工具进入并发批次，但不会免审批。外部系统写入、网络变更、敏感路径访问，默认询问。

第三方插件不能直接拿到 `ToolContext`。它获得的是窄上下文和受控能力代理：

```text
session_id / agent_id / call_id
working_dir
deadline
cancel token
granted capabilities
```

文件、网络和 secret 都通过 capability broker 请求，不能自行绕过。

## 六、插件 manifest

项目插件放在：

```text
.wem/plugins/<id>/plugin.json
```

用户插件放在数据目录：

```text
~/.wem/plugins/<id>/plugin.json
```

manifest 示例：

```json
{
  "schema": "wem.plugin/v1",
  "id": "github",
  "name": "GitHub Tools",
  "version": "1.2.0",
  "runtime": {
    "type": "mcp",
    "transport": "stdio",
    "command": "node",
    "args": ["dist/server.js"]
  },
  "permissions": {
    "network": ["https://api.github.com"],
    "secrets": ["GITHUB_TOKEN"]
  },
  "tools": {
    "include": ["create_issue"]
  },
  "roles": ["main", "sub"]
}
```

manifest 只声明能力，不直接获得能力。daemon 校验 manifest、启动 Provider、发现工具、生成新 generation，再进入 Agent 工具面。

## 七、安装与刷新

```mermaid
sequenceDiagram
    participant U as User
    participant D as daemon
    participant P as Plugin process
    participant R as ToolRegistry
    participant A as AgentRuntime

    U->>D: install plugin
    D->>U: show requested capabilities
    U->>D: approve
    D->>P: start MCP server
    P-->>D: tools/list
    D->>R: validate and register
    R->>A: next step uses new generation
```

卸载时：

1. 拒绝新的调用；
2. 取消或等待运行中调用；
3. shutdown Provider；
4. 移除该来源工具；
5. 递增 generation；
6. 保留历史事件。

MCP `tools/list_changed` 后，daemon 重新发现工具。先构建新集合，校验通过后原子替换该 server 的旧集合；校验失败保留旧 generation。

## 八、执行契约

每次插件工具调用都有：

```text
call_id
deadline
cancel token
输入 schema 校验结果
结果大小上限
```

插件运行时和对应 ToolProvider 必须支持：

- 超时；
- 取消；
- 结构化错误；
- 进度事件；
- 结果落盘引用。

大结果不进入会话事件日志，写入会话数据目录；日志保留摘要、路径和审计 metadata。

## 九、实施顺序

### 第一阶段：注册表来源化

已实施：

- `ToolEntry` 记录 `ToolSource`，其中包含来源身份与外部风险提示；
- 注册表维护来源清单与 generation；
- 内置工具标记为 BuiltIn；
- MCP 工具按 server 标记来源；
- `ToolProvider` 提供来源安装面；
- MCP Provider 通过该接口按 server 原子替换工具集；
- `AssembledContext.tool_set` 保存本 Step 的工具集与 generation。

### 第二阶段：MCP 生命周期

- `McpToolProvider` 已提供来源安装面；
- 支持健康检查、重连、重新发现；
- 处理 `tools/list_changed`；
- 工具集变更广播给客户端。

### 第三阶段：manifest 与安装授权

- 解析 `.wem/plugins/*/plugin.json`；
- 展示安装权限；
- 记录安装状态；
- 支持 include / exclude 和角色过滤。

### 第四阶段：能力代理与沙箱

- 网络、文件、secret 经 capability broker；
- 插件进程限资源；
- 敏感操作强制审批；
- 崩溃恢复和黑名单。

## 十、边界

不做这些事：

- 不加载第三方 `.so` / `.dll` 进 daemon；
- 不让插件直接持有 `ToolContext`；
- 不因为插件自声明只读而放宽权限；
- 不在同一个 Step 中原地改动工具集；
- 不把 Skill、Slash command、Hook 硬塞成 Tool。

插件化最终要保住四件事：内核稳定、权限可信、历史可审计、多客户端看到同一个工具面。
