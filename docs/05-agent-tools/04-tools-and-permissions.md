# 工具、权限与干预面

> 本篇的参照系聚焦干预：工具执行和模型决策在哪些点上可以被拦截、改写、放行。

## 这一篇要回答的问题

模型干活靠调用工具：读文件、写文件、跑命令、发网络请求。工具一旦多起来，两件事就必须有明确的答案。

第一件是**有哪些工具**。每个工具长什么样、怎么把自己「会什么」告诉模型、怎么把自己「要动什么」告诉权限引擎；哪些工具注册进来，谁来决定某个 agent 能看到其中哪几个。

第二件是**这一次调用允不允许跑**。判定是一条有先后次序的链，跟「信不信任模型」这种态度判断无关：先查什么、后查什么、哪一步只能收紧不能放宽，都要写死。链上还要给用户留一个「以后这类别再问我」的出口，落成一条能查看、能修改的规则。

这两件事定了之后，还剩一层：**人和外部脚本能在哪些点上插手**。比如工具执行的前后挂一个脚本、用户提交消息时做一次审计、模型想停的时候拦一下。这一层叫干预面，本篇最后讲它的现状和计划。

## 参照系：四家的干预面设计

### Codex：审批就是干预面

Codex 的 hook 体系覆盖面不宽（11 个事件），它把干预能力集中在了审批层，而且把审批做成了完整的决策流水线，而不是一个「同意/拒绝」的开关。审批决定是细分枚举 ReviewDecision：本次放行、本会话放行、修改执行策略后放行、拒绝、中止——每个决定都有明确的语义和自己的沉淀路径。

在这个基础上有三层增强：

- Granular 模式允许配置「某类操作不弹窗、自动拒绝」，也就是说自动化不只属于放行，拒绝同样可以自动化。
- Guardian 是独立于主循环的二次复核：自动放行的决定还要过一道独立检查，防止单一决策链路出错。
- AlwaysAllow 则把「这次放行」沉淀为前缀信任——同一命令前缀的后续调用不再弹窗。

在这之下的 execpolicy 是命令级的静态规则层，模型请求执行之前就完成判定，不占用一次交互。

### Claude Code：hook 是一等干预面

Claude Code 把干预做成了独立于审批的第二张网：hook 系统。27 个事件覆盖 agent 生命周期的每个转换点——工具执行的前、后、失败（PreToolUse / PostToolUse / PostToolUseFailure），权限请求与拒绝（PermissionRequest / PermissionDenied），会话的启动与结束（SessionStart / SessionEnd），用户提交消息（UserPromptSubmit），模型想停止（Stop / StopFailure），子 agent 的启动与停止（SubagentStart / SubagentStop），压缩的前后（PreCompact / PostCompact），任务创建与完成（TaskCreated / TaskCompleted）等。

协议是为跨语言脚本设计的。事件触发时 spawn 一个子进程，stdin 喂结构化 JSON（session_id、cwd、tool_name、tool_input 等）。过滤在 spawn 之前完成：matcher 按工具名 glob 匹配，if 按权限规则语法匹配输入参数——不匹配的 hook 根本不启动进程，不浪费开销。退出码是三级协议：0 表示成功，1 表示给用户看的错误，2 表示给模型看的阻塞错误。stdout 以 `{` 开头才尝试解析为 JSON，普通脚本可以只输出文本。

返回能力有三种：

- block 阻止工具执行，甚至阻止模型停止；
- rewrite 通过 updatedInput 改写工具参数；
- inject 通过 additionalContext 往上下文注入内容。

PreToolUse 的输出支持三值 permissionDecision（allow / deny / ask），一个事件同时覆盖放行、拦截、改写、注入四类干预。

其中 Stop hook 是整个自治体系的地基。模型想结束运行时触发，deny（或退出码 2）会注入 blockingError 强制模型继续——「测试不过不许停」就是用它实现的。它的 asyncRewake 模式更进一步：后台跑检查，检查失败才唤醒模型，这是 CI 验证闸门的实现范式。另一个值得记录的设计是 PermissionRequest 事件与 UI 对话框、LLM 分类器三路竞速，谁先出结果用谁的——审批本身也只是众多可挂 hook 的干预点之一。

### dsh：干预点长在瀑布边界上

dsh 的干预不独立成系统，而是长在循环边界的瀑布上。对工具和权限来说，相关的是三处：

- step 开始前的 pre-step 瀑布可以否决整个 step，被否决的 step 不消耗执行额度；
- 每个工具调用的 pre-hook 有序执行、post-hook 有序执行，把工具级别的干预夹在确定的位置上；
- 请求出错时 request-error 瀑布决定重试还是保留错误。

干预点全部是显式的生命周期位置，而不是散落在执行路径里的 if 判断。

### Pi：扩展系统即干预面

Pi 走的是代码级扩展路线：七类注册面（工具、命令、事件、UI 等）加错误隔离——扩展崩溃不影响主循环。与子进程脚本方案相比，它的扩展能力更强（直接拿语言级 API），但绑定宿主语言。对我们的跨进程架构，子进程协议才是对等的形态（Pi 的完整分析见 pi-agent.md）。

### 共识与分歧

共识有三条。第一，干预点长在生命周期边界上：工具执行前、请求发出前、模型想停止时——没有一家在执行路径中间做拦截。第二，跨语言的 hook 用子进程加 stdin/stdout 协议，退出码承担基础语义。第三，审批决定是枚举不是布尔，每种决定有自己的沉淀路径。

分歧在事件集的大小与返回能力：Claude Code 27 个事件、支持改写与注入；Codex 11 个事件、只有审批；我们 2 个事件、payload 只有工具名。差距不是一个数量级，而且我们现有的两个事件连返回语义都不完整。

## 工具系统

### Tool trait：一个工具长什么样

每个工具实现 `tools/interface.rs` 的 `Tool` trait。必须实现的有五个：`name`、`description`（给模型的一句话）、`input_schema`（参数的 JSON Schema，schemars 派生）、`summary`（界面摘要）、`execute`。

**input_schema 用 schemars 从参数 struct 派生**——类型定义是单一来源，加参数不用同步改 schema 文件。这是「schemars 单一来源」拍板的结果（tools_system_design 记录）；手写 JSON Schema 会漂移。

一批可选覆写（有默认值），各自解决一类问题：

- **`prompt`**：给模型的详细用法说明，进 system prompt 的工具指南段。
- **`is_concurrency_safe`**：该调用能否与同批其他调用并发（只读可并发，写 / shell 串行）。
- **`max_result_chars`**（结果截断上限）、**`validate_input`**（执行前校验）。

其中「交出要碰的路径」与「交出命令」两样做成了两个能力面子 trait（`FsTool::path_targets` / `ShellTool::command_target`），注册入口按它们收窄（`register_fs` / `register_shell`，忘了实现编译不过）——权限引擎拿它们做路径规则匹配、危险路径检查与危险命令识别；引擎不知道工具内部结构，工具自己声明「我要动哪个路径 / 跑什么命令」。

**注册表**（registry.rs）：名字到实例的一张表，附带 tool_defs（发模型的 schema 列表，按白名单过滤）和 tool_prompts（system prompt 的工具指南段）。每个会话的 AgentConfig.allowed_tools 白名单决定模型可见的工具集（空 = 全部——默认给全量，白名单是子 agent 精简策略的预留）。

### 工具清单与选型

内置工具在 `ToolRegistry::new()` 一次注册，完整清单以代码为准（`registry.rs` 的 `register_*` 段）：

| 工具 | 分组 | 说明 |
|---|---|---|
| file_read | 文件 | 输出带行号（模型可引用「第 N 行」） |
| file_write | 文件 | 整文件覆盖（与 apply_patch 同守卫：先读校验 + 落盘回 diff） |
| apply_patch | 文件 | 编辑类：多编辑数组（edits[].oldText/newText），输出 unified diff |
| glob / grep | 检索 | 对标 Claude Code 同名工具——比 shell 转发 rg 可靠（引号解析、退出码跨平台漂） |
| shell_exec | 命令 | 唯一命令工具：前台跑 / 后台起 / 带 `process_id`、`stdin` 续读写（见「命令工具合成一条」） |
| web_fetch | 网络 | 见下 SSRF 防线 |
| web_search | 网络 | 按配置注册：配了 `[agent].web_search` 且 key 非空才注册（Tavily） |
| document_list / document_read / document_append_block / document_update_block / document_delete_block | 知识库 | 文档与块的读写（knowledge 域的消费者） |
| current_time | 自省 | 当前时间（时间戳已移出 system，需要时调它） |
| ask_user | 交互 | 结构化提问（浮层选项 + 自由文本；见架构 README 的 ask_user） |
| task_list / task_output / task_terminate | 任务 | 长任务控制面（后台命令 / 持久进程 / 子 agent 共用一张表） |
| MCP 工具 | 外部 | wem.json 的 mcp_servers 连接，经统一注册表进同一白名单体系 |

（**会话域的 agent 工具** `spawn_agent` / `fork_current` / `release_agent` / `send_to_agent` 在装配期由 `SessionManager` 单独注册，见 [04-agent-runtime/04-background-execution.md](../04-agent-runtime/04-background-execution.md)。）

### shell_exec 的防挂死

场景：模型跑 cargo test，预计 10 分钟。或者跑了一个等 stdin 的命令，永远不会结束。

前台执行是三路 select：命令完成、用户取消（cancel 令牌，Ctrl+C 传导到这里）、超时（默认 30s，模型可用 timeout_secs 调，上限 300s）。任何一路触发都按 pid 杀进程树（Windows 的 taskkill /T /F）。

两个教训（都是实测踩的）：

- 只有超时一路的话，用户 Ctrl+C 后 loop 退了但 shell 还在傻等到超时，一个 19 分钟的命令锁死整个对话，后续每条消息都排队被取消——所以要认取消信号。
- `timeout_secs` 不设上限的话，模型可以设超长超时绕过保护——所以有上限。

长任务的正道是 run_in_background：立即返回任务 id，完成后 SystemNotice 通知进待投递队列、由它续起新 loop（见 [04-agent-runtime/01-architecture.md](../04-agent-runtime/01-architecture.md) 的「后台任务」与「消息入口与排队」两节）。

### web_fetch 的 SSRF 防线

web_fetch 按只读工具放行（无逐次审批），代价是必须防模型被网页内容诱导攻击内网。防线在 discovery 同级的 web_ops.rs：

- 只放行 http/https。
- 目标主机是私网、环回、链路本地地址直接拒绝——覆盖 localhost、127/8、10/8、172.16/12、192.168/16、169.254/16（云元数据 169.254.169.254 在这段里）、IPv6 环回和 unique local。
- **重定向目标同样过检查**：公网 URL 302 跳内网是绕过首查的常规路径。
- 限流读取 1MB 封顶（不信任 Content-Length），输出截断 40k 字符。
- HTML 转 markdown（htmd，保留结构省 token），非 HTML 原样返回。

已知边界：域名解析到私网（DNS rebinding）不防——那是解析层的事，字面地址层面全覆盖。诚实记录而不是装作防住了。

web_search（Tavily）按配置注册：wem.json 配了 [agent].web_search.env_key 且环境变量非空才注册——没配 key 模型看不到这个工具，避免无效调用（模型调了必失败的工具是浪费一轮）。

## 权限引擎

### bypass 模型：全自动不等于无条件放行

Wem 只有 bypass 模式（对标 Claude Code 的权限系统，permission_architecture 记录）。全自动的代价由 bypass-immune 三道防线兜住——即使 bypass，这些检查穿透。

### 一次工具调用，权限是怎么一步步被放行或拦截的

先看整条链的样子。检查顺序写在 `engine.rs` 的 `check` 里，**这个顺序是不变量**：每一步只能把结论收紧成询问或拒绝，没有哪一步能做到「放行并跳过后面的规则」。

1. **工具 Forbid（工具自检）→ 拒绝。** 硬阻断，任何规则豁免不了。
2. **deny 规则命中 → 拒绝。** 用户配的或 DenyAlways 落的规则（红线）。
3. **session allow 豁免。** allow 压在 ask 与危险路径之前——用户「以后都允许」一次，本会话同类调用不再打扰（只认 Session 层；Global/Project 的 allow 在 bypass 下无意义，加载时即丢弃）。
4. **ask 规则命中 → 弹审批。**
5. **危险路径检查 → 弹审批**（见下）。
6. **否则**：工具自检的 Confirm 档也弹审批，`allow` 规则命中则豁免该档。
7. **都没命中 → 放行**（bypass 全自动）。

把这条链当成一次真实的调用来看，它是一路筛下来的：模型要跑一条命令，先问工具自己有没有话要说（第 1 步，工具说「绝对不行」就到此为止）；再看用户的红线规则（第 2 步）；如果这个会话里你之前已经对本类调用点过「以后都允许」，那一步豁免就在这里生效（第 3 步，它跳过的是后面那几档弹窗）；继续往下，ask 规则和危险路径是两道会弹审批的闸（第 4、5 步）；就算都没命中，工具自检里标了需要确认的档位还会再弹一次（第 6 步，除非有 allow 规则命中把这一档豁免掉）；全部落空才是放行（第 7 步）。

这个模型的意思：默认信任模型干活（编码 agent 一轮下来十几个只读调用，逐次审批没法用），但用户明确说不行的（deny 规则）和碰了敏感位置的（危险路径），任何模式下都拦。

### 危险路径规则（safety.rs）

三类拦截，都是「改了它等于改 Wem 自己的安全边界」的位置：

- **可疑路径模式**：UNC 路径（`\\?\`、`\\.\`）、Windows 8.3 短名（PROGRA~1）、NTFS 交替数据流（file.txt:stream）、尾点——Windows 上的路径混淆手法，绕过基于字符串匹配的规则。
- **敏感目录**：.git、.vscode、.idea、.wem 内部——改这些不是干活，是改环境。
- **敏感文件**：wem.json（改权限配置）、shell 配置（~/.bashrc 等）、.mcp.json（加外部工具入口）。

拦下是 Ask 不是 Deny：用户确认了可以改（有时确实要改 .gitignore），但必须过人。

### 危险命令识别（danger.rs）

识别是判定阶段的一步：执行链从 `command_target` 拿到命令后，拿命令查一张形态表。verdict 是命令的函数，不是工具的属性，所以它不需要是工具的方法。

先凭直觉列要拦的形态，每条带两类例子（该命中的、不该命中的）：

| 形态               | 该命中的例子                                                 | 不该命中的例子                      |
| ------------------ | ------------------------------------------------------------ | ----------------------------------- |
| 删目录、删库       | `rm -rf build`、`Remove-Item -Recurse -Force`            | `rm file.txt`                     |
| 改写远端历史       | `git push --force`、`git push -f`                        | `git push origin main`            |
| 丢弃本地改动       | `git reset --hard`、`git clean -fd`                      | `git reset HEAD~1`（改动留着）    |
| 下载即执行         | 把`curl`、`iwr` 的输出直接交给 `sh`、`bash`、`iex` | `curl -o file …`（先落盘再决定） |
| 放开权限           | `chmod -R 777 .`、`chown -R`                             | `chmod +x script.sh`              |
| 覆写设备或系统位置 | `dd of=/dev/sda`、重定向到 `/etc` 下                     | 写工作目录里的文件                  |
| 一次性清空进程     | `kill -9 -1`、fork 炸弹                                    | `kill 12345`（指定进程）          |

命中之后只降级成询问，不禁止。之所以不禁止，是因为 `rm -rf build` 和 `rm -rf /` 在识别器眼里是同一条前缀，误报是必然的；误报的代价只能是多问一句，不能是拦死——拦死的代价是用户关闭整个机制，这道防线随之失效（01 阶段三的「太松会出事，太严会被绕过」）。

识别有天花板：不做 shell 解析，命令替换、变量展开、脚本文件里的命令都不参与识别，绕过面是承认的。因此最终拦住的是 deny 规则和危险路径这两道防线，不是识别器。

形态清单落到实现，是这张判定标准表（样例进单元测试）。统一规则：命令小写归一、按空白切 token、只做 token 级精确或前缀比较，不展开变量、不追踪替换。每条形态带一个豁免键，是它专属的「以后都允许」凭据：

| 形态               | 判定标准                                                                                                                                         | 豁免键（allow_key）                     |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------- |
| 删目录、删库       | token 含`rm` 且含 `-rf`/`-fr`；或含 `remove-item` 且含以 `-r` 开头的 token（PowerShell `-Recurse` 及简写）                           | `rm -rf:*`                            |
| 改写远端历史       | 含`git`、含 `push`，且含精确 token `--force` 或 `-f`                                                                                     | `git push --force:*`                  |
| 丢弃本地改动       | 含`git`+`reset`+`--hard`；或含 `git`+`clean`+以 `-f` 开头的 token（覆盖 `-fd`/`-fdx`）                                           | `git reset --hard:*`、`git clean:*` |
| 下载即执行         | 含下载器（`curl`/`wget`/`iwr`/`invoke-webrequest`）、含管道 `\|`、且含执行器独立 token（`sh`/`bash`/`iex`/`invoke-expression`） | `curl \| sh:*`                         |
| 放开权限           | 含`chmod` 且含 `-r` 开头 token 且含 `777`；或含 `chown` 且含 `-r` 开头 token                                                           | `chmod -R:*`、`chown -R:*`          |
| 覆写设备或系统位置 | 命令文本含`/dev/sd`、`/dev/nvme`、`/dev/disk`；或重定向 `>` 后的 token 以 `/etc/` 开头                                                 | `dd:*`                                |
| 一次性清空进程     | 含`kill` 且含精确 token `-1`；或文本含 fork 炸弹特征 `:(){`                                                                                | `kill -1:*`                           |

这张表是识别器的数据，识别器自己读它，天然同源，不存在「表和实现对不上」的问题——要小心的只有表的内容（哪条形态该收），那正是样例测试覆盖的范围。

### 补丁的路径也要进检查

危险路径这道防线对 `apply_patch` 有个天然的绕法：路径藏在补丁正文里，判定拿不到，于是 `.git/config` 用补丁改不拦、用 `file_write` 改就拦。堵它的办法在 `path_targets` 的签名里：它返回的是**一组**路径（一个补丁可以改好几个文件），`apply_patch` 从补丁正文里把 `*** Update File:`、`*** Add File:`、`*** Delete File:` 后面的路径全提取出来，引擎对每个路径过一遍规则和安全检查，任何一个命中就算命中。

### 审批流

Ask 决定的处理链：

PermissionEngine 返回 Ask → loop 广播 PermissionRequired 事件（带规则建议）→ 客户端弹审批浮层 → 用户四选一 → resolve_permission RPC → apply_approval。

四个选择的效果：

- AllowOnce 放行本次；
- **AllowAlways 落一条 session 级 allow 规则**——在 bypass 下是有语义的，它压的是 ask 规则与**危险路径**的弹窗（用户对危险路径确认过一次「.gitignore 确实要改」，同类调用本会话不再打扰）；
- Deny 拒绝本次；
- DenyAlways 落一条 session 级 deny 规则（这个会话内同类调用直接拒，不再弹）。

引擎为所有 Ask（含 ask 规则命中与危险路径两类）生成精确到本次目标的建议规则（命令整条 / 命中路径），审批浮层的 `a` / `d` 由此全程可用。

审批等待中用户 Ctrl+C：等价 Deny 加中止当前回复——不留「审批悬着、回复也停着」的半悬状态（TUI 侧配合处理）。

规则来源两级：session（内存，会话结束消失）和配置（wem.json 持久）。`/permissions` 命令看当前生效快照（deny 组在前）。

### 规则格式（rule.rs）

两类匹配：路径 glob（Bash(*)、Read(./src/**)）和命令前缀（Bash(git commit*)）。path_matches 处理 glob 语义，command_matches 前缀匹配。规则的字符串表示和解析（parse_rule / rule_to_string）在配置和 UI 显示间共享。

## 干预面设计

### 现状：协议与事件集仍缺，回灌已通

hook 执行器是真实实现的（hooks.rs）：daemon 启动时从 wem.json 的 [agent].hooks 建引擎，热重载整体重建；AgentLoop 持有引擎，在工具执行前后各调一次。exit code 2 = Block 的语义已经在跑，payload 带工具名与完整参数（不是只有工具名）。

2026-10-02 起 PostToolUse 的 stdout 不再丢弃：作为附加内容回灌该工具的 result（「改完自动检查」靠的就是这个口子，见 [04-agent-runtime/06-behavior.md](../04-agent-runtime/06-behavior.md) 的验证闭环）。

协议升级与最小事件集也已落地（2026-10-02）：stdout JSON 决策（block/ask/additionalContext）、Stop 与 UserPromptSubmit 事件、单 hook 10s 超时。仍缺：PreCompact / SessionStart 等其余事件（机制已就位，加枚举值即可）。下文的设计一节保留作为当时的设计记录。

### 设计一：hook 协议升级（先立协议，再扩事件）

- **payload 扩全**：stdin 从 `{"tool"}` 扩为 `{"event", "session_id", "cwd", "tool", "tool_input", "tool_result"?}`——tool_input 是完整参数 JSON，tool_result 仅 PostToolUse 带。脚本终于能看到「这个调用要干什么」。
- **退出码三级语义**：0 = 成功放行；1 = 给用户看的错误（显示但不阻断）；2 = 给模型看的阻塞错误（作为错误 tool_result 回灌）。与 Claude Code 协议对齐，脚本作者零学习成本。
- **stdout 返回结构化决策**：以 `{` 开头才尝试解析 JSON：`{"decision": "block" | "approve" | "ask", "reason", "updatedInput"?, "additionalContext"?}`——block / 改写参数 / 注入上下文三种能力在一个事件里齐了。不用 JSON 的脚本维持 exit code 语义，兼容现有配置。
- **超时**：单 hook 默认 10s（可配），超时按 exit 1 处理并记录——脚本挂死不再拖死工具批次。
- **matcher 语义不变**：globset 工具名过滤，spawn 之前完成。

### 设计二：事件集分两批扩展

第一批（依赖现有循环边界，无前置）：

| 事件 | 时机 | 干预能力 | 典型用途 |
|---|---|---|---|
| PreToolUse / PostToolUse | 已有 | 补齐三值 decision + rewrite + inject | 命令审计、参数加固 |
| **Stop** | 模型想结束运行时 | deny 强制继续 | 测试闸门：不过不许停 |
| UserPromptSubmit | 用户消息入队时 | block / inject | 输入审计、自动附加上下文 |
| PreCompact / PostCompact | 压缩前后 | inject（给摘要补充指令） | 压缩质量定制 |
| SessionStart / SessionEnd | 会话恢复/结束 | inject | 环境预载、收尾记录 |

第二批（等子 agent 落地）：SubagentStart / SubagentStop、PostToolUseFailure、PermissionRequest。PermissionRequest 事件化之后，审批从「UI 专属」变成「UI / hook / 未来分类器三路竞速」的格局——本设计只实现 hook 位，竞速后置。

**Stop hook 的防死循环**：deny 会强制模型继续，模型可能再次想停、再次被拒。规则：连续 3 次 Stop 被 deny 后，第 4 次停止请求直接放行并广播 SystemNotice（「Stop hook 连续拒绝 3 次，强制结束」）——闸门要有效，但不能把会话锁死。◆

### 设计三：审批决定补 allow_session（已实施，2026-10-02）

四个选项升为五类，对齐 Codex 的 ReviewDecision 思路：allow_once / **allow_session** / deny_once / deny_always，外加既有语义不变。

**实施落地**：allow 组三组化与 `apply_approval` 落 Session 规则在 2026-09-29 批次完成；判定链定序（session allow 压在 ask 与危险路径之前）与「建议生成补全」在 2026-10-02 完成——引擎为所有 Ask（含 ask 规则命中与危险路径两类）生成精确到本次目标的建议规则（命令整条 / 命中路径），TUI 审批浮层的 `a`（始终允许）与 `d`（始终拒绝）由此全程可用。

allow_session 落一条 session 级 allow 规则。这在 bypass 模式下是有语义的：它压的是 ask 规则与危险路径的弹窗——用户对危险路径确认过一次（「.gitignore 确实要改」），同类调用本会话不再打扰。

判定顺序：Step 0 工具自检 → deny（红线，任何 allow 不覆盖）→ session allow → ask → 危险路径 → 工具 Confirm → 放行。Global/Project 层的 allow 仍然无意义（bypass 默认已放行），继续丢弃。

配套变更：审批浮层的四个动作键（y 允许一次 / a 始终允许 / n 拒绝 / d 始终拒绝）在 TUI 就位；Web / VSCode 端随后续批次跟进。

### 拍板点

1. ◆ Stop hook 连续 deny 上限 3 次是否合适（也可以做成配置）
2. ◆ 事件集第一批五个是否都要（最小集可以只做 Stop + UserPromptSubmit）
3. ◆ hook 超时默认 10s 是否合适

---

**上一篇** [03-code-editing.md](03-code-editing.md)（代码编辑策略）；**下一篇** [02-provider-module/01-provider.md](../02-provider-module/01-provider.md)（模型接入）——工具这一组讲完了，接下来是模型这一层。
