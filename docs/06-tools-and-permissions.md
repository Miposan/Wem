# 工具系统与权限引擎

> 状态：定稿。2026-08-22 首次成文，同日重写为完整版。
> 本文档是工具和权限的实施蓝图；实现与文档冲突时，要么改实现要么改文档并注明原因。

## 工具系统

### Tool trait：一个工具长什么样

每个工具实现 tools/context.rs 的 Tool trait。必须实现的：name、description（给模型的一句话）、input_schema（参数的 JSON Schema）、prompt（给模型的用法说明，进 system prompt 的工具指南段）、category、execute。

**input_schema 用 schemars 从参数 struct 派生**——类型定义是单一来源，加参数不用同步改 schema 文件。这是「schemars 单一来源」拍板的结果（tools_system_design 记录），曾经手写 JSON Schema 漂移过。

三个可选覆盖，各自解决一类问题：

- **is_read_only**：决定并发行为（同批次只读工具并行、写工具串行）和权限分类的默认值。分类默认：Filesystem 的读和 Search 只读，Shell 全按写（shell 命令无法静态判断有没有副作用，宁严勿松），Web 只读
- **path_target**：提取工具操作的文件路径（file_read 的 path 参数）。权限引擎拿它做路径规则匹配和危险路径检查——引擎不知道工具内部结构，工具自己声明「我要动哪个路径」
- **command_target**：提取 shell 命令文本。权限引擎按命令前缀匹配规则

**注册表**（registry.rs）：名字 → 实例的表，附带 tool_defs（发模型的 schema 列表，按白名单过滤）和 tool_prompts（system prompt 的工具指南段）。每个房间的 AgentConfig.allowed_tools 白名单决定模型可见的工具集（空 = 全部——默认给全量，白名单是子 agent 精简策略的预留）。

### 工具清单与选型

| 工具 | 来源 | 说明 |
|---|---|---|
| file_read | 内置 | 输出带行号（模型引用「第 N 行」给 file_edit 类工具用） |
| file_write | 内置 | 整文件覆盖 |
| apply_patch | 内置 | 编辑类：多编辑数组（edits[].oldText/newText），输出完整 unified diff。file_edit 已并入它（2026-08-20，用途重叠留通用版） |
| glob / grep | 内置 | 对标 Claude Code 的同名工具——比 shell 转发 rg 可靠（shell 的引号解析和退出码在各平台漂） |
| shell_exec | 内置 | 前台命令，见防挂死 |
| exec_command | 内置 | 交互式会话（yield_time_ms 等输出） |
| web_fetch / web_search | 内置 | 见 SSRF 防线和搜索注册 |
| doc_read / doc_search 等 | 内置 | 知识库读写（knowledge 域的消费者） |
| get_context_remaining / current_time / background_task_list | 内置 | 模型自省用 |
| MCP 工具 | 配置 | wem.json 的 mcp_servers 连接的外部工具，经统一注册表进同一白名单体系 |

### shell_exec 的防挂死

场景：模型跑 cargo test，预计 10 分钟。或者跑了一个等 stdin 的命令，永远不会结束。

前台执行是三路 select：命令完成、用户取消（cancel 令牌，Ctrl+C 传导到这里）、超时（默认 30s，模型可用 timeout_secs 调，上限 300s）。任何一路触发都按 pid 杀进程树（Windows 的 taskkill /T /F）。

两个教训（都是实测踩的）：曾经只有超时一路——用户 Ctrl+C 后 loop 退了但 shell 还在傻等到超时，一个 19 分钟的命令锁死整个对话，后续每条消息都排队被取消。曾经不限 timeout_secs——模型可以设超长超时绕过保护（2026-08-20 补上限）。

长任务的正道是 run_in_background：立即返回任务 id，完成后 SystemNotice 通知加新 turn（见 agent-loop.md 的后台任务节）。

### web_fetch 的 SSRF 防线

web_fetch 按只读工具放行（无逐次审批），代价是必须防模型被网页内容诱导攻击内网。防线在 discovery 同级的 web_ops.rs：

- 只放行 http/https
- 目标主机是私网、环回、链路本地地址直接拒绝——覆盖 localhost、127/8、10/8、172.16/12、192.168/16、169.254/16（云元数据 169.254.169.254 在这段里）、IPv6 环回和 unique local
- **重定向目标同样过检查**：公网 URL 302 跳内网是绕过首查的常规路径
- 限流读取 1MB 封顶（不信任 Content-Length），输出截断 40k 字符
- HTML 转 markdown（htmd，保留结构省 token），非 HTML 原样返回

已知边界：域名解析到私网（DNS rebinding）不防——那是解析层的事，字面地址层面全覆盖。诚实记录而不是装作防住了。

web_search（Tavily）按配置注册：wem.json 配了 [agent].web_search.env_key 且环境变量非空才注册——没配 key 模型看不到这个工具，避免无效调用（模型调了必失败的工具是浪费一轮）。

## 权限引擎

## bypass 模型：全自动不等于无条件放行

Wem 只有 bypass 模式（对标 Claude Code 的权限系统，permission_architecture 记录）。全自动的代价由 bypass-immune 三道防线兜住——即使 bypass，这些检查穿透：

检查顺序（engine.rs 的 check）：

1. **Step 0：工具自身判定。** 工具的 command_target 携带的命令分类（Bash 命令注入检测、命令分类）返回 deny/ask 时直接穿透
2. **deny 规则命中 → 拒绝。** 用户配的或 DenyAlways 落的规则
3. **ask 规则命中 → 弹审批**
4. **危险路径检查 → 弹审批**（见下）
5. 都没命中 → 放行（bypass 全自动）

这个模型的意思：默认信任模型干活（编码 agent 每轮十几个只读调用，逐次审批没法用），但用户明确说不行的（deny 规则）和碰了敏感位置的（危险路径），任何模式下都拦。

## 危险路径规则（safety.rs）

三类拦截，都是「改了它等于改 Wem 自己的安全边界」的位置：

- **可疑路径模式**：UNC 路径（\\?\、\\.\）、Windows 8.3 短名（PROGRA~1）、NTFS 交替数据流（file.txt:stream）、尾点——Windows 上的路径混淆手法，绕过基于字符串匹配的规则
- **敏感目录**：.git、.vscode、.idea、.wem 内部——改这些不是干活，是改环境
- **敏感文件**：wem.json（改权限配置）、shell 配置（~/.bashrc 等）、.mcp.json（加外部工具入口）

拦下是 Ask 不是 Deny：用户确认了可以改（有时确实要改 .gitignore），但必须过人。

## 审批流

Ask 决定的处理链：PermissionEngine 返回 Ask → loop 广播 PermissionRequired 事件（带规则建议）→ 客户端弹审批浮层 → 用户四选一 → resolve_permission RPC → apply_approval。

四个选择的效果：AllowOnce 放行本次；AllowAlways 在 bypass 模式下无增量（默认已放行，加 allow 规则没有意义），等价 AllowOnce——不落规则；Deny 拒绝本次；DenyAlways 落一条 session 级 deny 规则（这个会话内同类调用直接拒，不再弹）。

审批等待中用户 Ctrl+C：等价 Deny 加中止当前回复——不留「审批悬着、回复也停着」的半悬状态（TUI 侧配合处理）。

规则来源两级：session（内存，会话结束消失）和配置（wem.json 持久）。/permissions 命令看当前生效快照（deny 组在前）。

## 规则格式（rule.rs）

两类匹配：路径 glob（Bash(*)、Read(./src/**)）和命令前缀（Bash(git commit*)）。path_matches 处理 glob 语义，command_matches 前缀匹配。规则的字符串表示和解析（parse_rule / rule_to_string）在配置和 UI 显示间共享。
