# 工具系统与权限引擎

> 状态：定稿。2026-08-22 首次成文。
> 本文档是工具和权限的实施蓝图；实现与本文冲突时，要么改实现要么改文档并注明原因。

# 工具系统

## Tool trait

每个工具实现 Tool trait（tools/context.rs）：name、description、input_schema（schemars 从参数 struct 生成，单一来源）、prompt（给模型的用法说明）、category，加 execute。两个可选覆盖：

- is_read_only：分类默认值决定（Filesystem 只读、Search 只读、Shell 全按写、Web 只读）
- path_target / command_target：提取工具操作的路径或命令，供权限引擎做规则匹配和危险检查

注册表（registry.rs）是名字到实例的表，附带 tool_defs（发模型的 JSON Schema）和 tool_prompts（system prompt 的工具指南段）。每个房间的 AgentConfig.allowed_tools 白名单决定模型可见的工具集（空 = 全部）。

## 工具清单

- Filesystem：file_read（带行号输出，给模型引用行号）、file_write、apply_patch（编辑类，输出完整 unified diff）
- Search：glob、grep（对标 Claude Code 的 Glob/Grep，比 shell 转发 rg 可靠）
- Shell：shell_exec（默认 30s 超时，上限 300s；run_in_background 转后台任务）、exec_command（交互式会话）
- Web：web_fetch（HTML 转 markdown；SSRF 防线见下）、web_search（Tavily，按配置注册）
- Knowledge：doc_read / doc_search 等（知识库读写）
- 其他：get_context_remaining、current_time、background_task_list

file_edit 已并入 apply_patch（2026-08-20，两者用途重叠，保留通用版）。

## shell_exec 的防挂死

前台执行三路 select：命令完成、用户取消（cancel 令牌）、超时。任何一路都能按 pid 杀进程树。曾经只有超时一路——用户 Ctrl+C 后 shell 继续跑到超时才返回，一个 19 分钟的命令锁死整个对话（2026-08-20 修复）。

## web_fetch 的 SSRF 防线

只放行 http/https；目标主机是私网、环回、链路本地地址（含云元数据 169.254.169.254、localhost、内网段、IPv6 环回）直接拒绝。重定向目标同样过检查（公网 URL 302 跳内网是常规绕过）。限流读取 1MB 封顶，输出截断 40k 字符。已知边界：域名解析到私网（DNS rebinding）不在防护范围——字面地址层面全覆盖。

# 权限引擎

## bypass 模型

Wem 只有 bypass 模式（全自动），但有 bypass-immune 三道防线——即使全自动，这些检查仍然穿透：

1. deny 规则命中 → 拒绝
2. ask 规则命中 → 弹审批
3. 危险路径检查 → 弹审批

防线之上还有 Step 0：工具自身的安全判定（Bash 命令分类等）返回 deny/ask 时直接穿透放行。

1:1 复刻 Claude Code 的模型：全自动不等于无条件放行，deny 规则和危险路径在任何模式下都拦。

## 危险路径规则（safety.rs）

三类拦截：

- 可疑模式：UNC 路径、8.3 短名、NTFS 交替数据流（ADS）、尾点——Windows 上的路径混淆手法
- 敏感目录：.git、.vscode、.idea、.wem 内部
- 敏感文件：wem.json、shell 配置、.mcp.json（改这些等于改 Wem 自己的权限配置）

## 审批流

Ask 决定经 PermissionRequired 事件广播给客户端，用户选 AllowOnce / AllowAlways / Deny / DenyAlways。apply_approval 落规则：AllowAlways 加一条 session 级 allow 规则（bypass 模式下默认已放行，无增量，实际等价 AllowOnce）；DenyAlways 加 deny 规则。审批等待中用户 Ctrl+C = Deny 加中止当前回复，不留半悬状态。

## 规则格式

规则匹配路径 glob 和命令前缀（rule.rs 的 path_matches / command_matches），来源分 session（本次会话）和配置（wem.json 持久）。/permissions 命令看当前生效的规则快照（deny 组在前）。
