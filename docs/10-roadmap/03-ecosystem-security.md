# 第三批「生态与安全」

> 状态：大部分已实施（2026-10-02 当日续作）；扩展面的三件（skills / 自定义 agent / 项目级 hooks）与沙箱实装留后续——理由见下。
> 读完这篇你能回答：**第三批都在补哪些空位？每一项原来缺什么、怎么补、落在哪里、怎么验收？哪些只做了设计、为什么先不做？**
> 这一批没有内部依赖，每一项都独立可做，按兴趣顺序取用就行。下面每一项，有定稿设计的引用设计文档，其余给的是方案方向（部分项还等着独立立项做细设计）。

## 这一批要解决什么

前两批解决的是「自己用着顺」：别掉链子、多端能一起干活。这一批面对的是另外一类问题——**当它要离开你一个人的桌面，去接触真实环境和别人的工作流时，还缺什么。** 缺的东西不是一个功能，而是几个空位：

- **连接的边界**：daemon 只靠「只监听本机」当唯一防线，本机上的任意进程（包括浏览器里的网页）都能连上它发指令。
- **隐私的边界**：`.env`、`.ssh/id_rsa` 这类凭据文件既不在敏感清单里，shell 命令还能绕开路径检查直接把内容读进上下文。
- **扩展面**：项目里再成熟的工作流（发布前的检查、生成用的模板、某个角色的专业 agent）都没法沉淀成一句可复用的调用；命令表还是 TUI 和 Web 各维护一份。
- **成本与容灾**：主模型挂了整轮就死，没有备选；跑长任务也没法设「最多花多少就停」；公司代理环境下出不去。
- **可扩展的钩子、能查的历史、能进脚本的入口、能自动跑的测试、能复盘日志**：这些支撑长期维护的东西当时都还空着。
- **最后是沙箱**：agent 和它跑的任何脚本，都是以你的完整用户权限在运行。

下面 3.1–3.12 逐项写。每一项同样按**现状 / 动作 / 落点 / 验收**四件事来；已经做完的，先看开头的「实施注记」。

## 实施注记（2026-10-02）

这一节是实施完成之后补的记录，写清每一项最终落地成什么样。

- **3.1 鉴权**：已实施——`/ws` 握手校验 Origin（无 Origin 的非浏览器客户端放行；浏览器来源限本机与 vscode-webview 前缀），三类来源单测覆盖。
- **3.2 敏感文件**：已实施——名单扩至凭据族（.env*/id_rsa* 前缀、*.pem/*.key/*.p12/*.pfx 后缀、.netrc/.npmrc/.pypirc/.envrc）+ 凭据目录（.ssh/.aws/.gnupg）；danger.rs 新增「读取敏感文件」形态（cat/head/Get-Content 等读命令触及敏感路径 → 询问，带命中/不该命中样例）。
- **3.3 扩展面**：**部分实施**——命令表下沉 wem-protocol（单一来源）+ `agent.commands` RPC 已做；skills / 自定义子 agent / 项目级 hooks / 自定义命令上收**留后续独立立项**（它们是产品级功能：涉及 prompt 组装层、工具面、加载器与配套文档，塞进本批会掉质量；命令表与 daemon 加载器是它们的共同地基，已先行）。
- **3.4 容灾与成本**：已实施——fallback 链（主模型失败切备一次，配置 `[agent].fallback_model`，会话级可覆盖）、会话 token 预算（超限暂停 + 可操作提示，`[agent].budget_tokens`）；代理经标准环境变量（HTTP_PROXY/HTTPS_PROXY/ALL_PROXY）由 reqwest 自动生效，不再加显式配置项。e2e 场景覆盖预算熔断。
- **3.5 hook 事件集**：已实施（协议升级 + 最小事件集）——payload 扩全（event/session_id/cwd/tool/tool_input/tool_result）、退出码三级（0/1/2）、stdout JSON 决策（block/ask/additionalContext；approve 记录但忽略——自检只能收紧）、单 hook 10s 超时（kill_on_drop 防孤儿）、**Stop**（连续 3 次拒绝后强制放行防锁死）与 **UserPromptSubmit**（block 拒收 / additionalContext 附加）。PreCompact/SessionStart 等事件随 hook 需求再扩（机制已就位，加枚举值即可）。
- **3.6 检索**：已实施——`sessions.search` RPC + TUI `/search <词>`（命中消息文本进聊天区；跨会话 FTS 留后续）。
- **3.7 headless**：已实施——`wem run -p "<prompt>"`（stdout 流式、stderr 会话 id/状态、退出码反映成败；审批自动拒绝并置失败位）+ `wem --version`。
- **3.8 e2e**：已实施（首批四场景）——mock provider + 完整装配（内存 DB + mock 路由 + 真实工具集），覆盖：工具调用全链路、超窗压缩重发、断流保全、预算熔断。取消配对/子 agent 派发等场景随稳定性需求再扩（设施已就位）。
- **3.9 可观测**：已实施（关键节点）——loop 起止（耗时/成败）、每次工具（名称/耗时/成败/字节）、权限判定（deny/ask 走 info）、压缩触发（前后用量）。
- **3.10 MCP**：部分实施——readOnlyHint 进并发分类（只读工具可并发）、HTTP 形态（Streamable HTTP 端点，配置 `url` 字段）；运行期工具表刷新（list_changed）未做——重连只恢复可用性、列表变更需重启（与既有文档口径一致）。
- **3.11 工具长尾**：已实施——grep 增强（output_mode/head_limit/case_insensitive、点目录跳过（.git 不再进搜索面）、spawn_blocking + 取消检查、单文件 5MB 上限、截断给总数）、file_read 分页提示（默认 2000 行、超长行截断、续读指引）、apply_patch（Add File 剥前导 +、纯插入 hunk 明确报错、失败信息带 hunk 首行）、知识库工具模型面文案统一英文、shell 可配置（`[agent].shell`）、单条截断落盘挪进会话数据目录。
- **3.12 沙箱**：设计稿已立（[05-agent-tools/03-sandbox.md](../05-agent-tools/03-sandbox.md)），实装独立立项。

## 3.1 daemon 鉴权

- **现状**：`/ws` 握手不校验身份，回环绑定是唯一边界；本机任意进程（包括浏览器网页，WebSocket 不受同源限制）可连 6809 调 `session.send` 让 agent 跑命令，而默认还是 bypass 模式。`--host` 一旦改成 0.0.0.0 则完全裸奔。
- **动作**：按 [01-daemon.md](../08-daemon/01-daemon.md) 已给的最小方案做——握手校验 Origin 头：无 Origin 的请求放行（TUI / Electron 宿主 / VSCode 宿主等非浏览器客户端），有 Origin 的只允许本机来源（localhost / 127.0.0.1 端口、vscode-webview 前缀），其余拒绝。不做 token 文件（历史包袱已移除，不必恢复）。
- **落点**：ws/handler.rs 握手路径。
- **验收**：浏览器页面里连 6809 被拒；TUI / Electron / VSCode 正常；单测覆盖三种 Origin 形态。

## 3.2 敏感文件名单与凭据读保护

- **现状**：危险文件清单只有 wem.json / shell rc / 若干配置文件（safety.rs:22-33），.env、.ssh/、.aws/、.npmrc、.netrc、*.pem 都不在；且 shell 系工具没有路径能力面——`cat wem.json`、`cat .env` 在 bypass 下全部放行，密钥进上下文再落盘。
- **动作**：补全敏感文件名与目录清单（.env*、.ssh/**、.aws/**、.npmrc、.netrc、*.pem、*.key）；shell 命令做读取侧识别（cat/type/Get-Content 命中敏感路径 → Confirm）。
- **落点**：permission/safety.rs、tools/danger.rs。
- **验收**：`shell_exec "cat .env"` 触发询问；file_read 读 .ssh/id_rsa 触发询问（即使 bypass）。

## 3.3 声明式扩展面

- **现状**：没有 skills（全库零命中）；没有自定义子 agent 定义（spawn_agent 只接自由文本）；hooks 只从全局 wem.json 加载（无项目级 .wem/hooks）；`.wem/commands/*.md` 只在 TUI 本地展开（daemon 看不到，Web / VSCode / 模型都够不到）；命令表 TUI 与 Web 两份维护。
- **动作**：分四件（可分别立项）——
  1. **命令表协议下发**：daemon 提供命令清单 RPC，三端渲染统一（[02-web.md](../09-clients/02-web.md) 待办之一）。
  2. **自定义命令上收**：`.wem/commands/*.md` 由 daemon 加载并对所有客户端可见；模型可通过一个轻量工具列出/展开（等价 Claude Code 的 slash command 面）。
  3. **skills**：`.wem/skills/*/SKILL.md`（兼容 `.claude/skills`），按需检索注入上下文 + 模型可主动调用。
  4. **自定义子 agent**：`.wem/agents/*.md`（角色提示 + 工具集 + 可选模型），spawn_agent 支持按名派发。
- **落点**：protocol（新 RPC）、daemon（加载器）、core（注入与工具）、三端。
- **验收**：各一件端到端——命令表三端一致；自定义命令在 Web 可用；一个 skill 被模型按需调用；一个自定义 agent 被 spawn_agent 按名派出。

## 3.4 模型容灾、成本与网络

- **现状**：无 fallback（主模型挂掉整轮死）；无预算/计价（/cost 只有 token）；无代理配置。
- **动作**：provider 层加 fallback 链（主/备模型配置，可重试错误耗尽后切备）；会话级预算上限（超限暂停并提示，配置项）；HTTP 客户端支持代理环境变量与配置项。
- **落点**：provider/registry.rs、config、loop_runner（预算检查点）。
- **验收**：主模型配置成不可达 → 自动切备模型完成本轮；预算到顶 → 轮次在步边界暂停且 UI 有提示。

## 3.5 hook 事件集扩展

- **现状**：hook 引擎真实在跑（PreToolUse / PostToolUse + exit code 2 语义），但 payload 只有工具名、PostToolUse 返回值被丢弃、事件集缺 Stop / UserPromptSubmit / PreCompact / SessionStart 等。
- **动作**：按 [05-tools-and-permissions.md](../05-agent-tools/05-tools-and-permissions.md) 设计一、二实施（协议升级 + 两批事件集 + Stop hook 防死循环）；PostToolUse 回灌已在 1.8 先落半截。
- **落点**：agent/hooks.rs、tool_executor.rs、loop_runner（Stop 判定点）。
- **验收**：按设计文档的拍板点定稿后实施，配一个「测试不过不许停」的 Stop hook 验收。

## 3.6 历史检索接线

- **现状**：`History::search`（sessions/history.rs:76-80）与 `search_messages`（session_repo.rs:202）有实现、零调用方；无 RPC、无 UI 入口；跨会话检索未做（注释留着 FTS 的位置）。
- **动作**：加 `sessions.search` RPC（单会话 + 跨会话两档，后者用 FTS5）；TUI 加 `/search` 浮层；VSCode 面板加搜索入口。
- **落点**：repo（FTS 表）、ws、两端 UI。
- **验收**：搜一个上周用过的词，命中消息可跳回所在会话。

## 3.7 headless 模式

- **现状**：只有交互式客户端；`wem -p "…"` 不存在，进不了脚本与 CI；`wem --version` 也报错。
- **动作**：加 `wem run -p "<prompt>"`（复用 daemon RPC，流式输出 stdout，退出码反映成败）；clap 补 version（用既有 GIT_VERSION）。
- **落点**：wem-cli/main.rs。
- **验收**：`wem run -p "列一下这个目录"` 在管道里输出结果、退出码 0；出错场景退出码非零。

## 3.8 端到端测试

- **现状**：没有一条测试跑过完整 AgentLoop（无 tests/ 目录；单测全在纯函数上）——改中断、压缩、子 agent 池、唤醒全靠手测。
- **动作**：mock provider（按脚本吐 tool_call 与文本）＋场景测试：派发→落定→通知回流、取消→配对补齐→恢复会话、压缩应用、休眠→派活唤醒、超窗重发（呼应 1.1）、断流恢复（呼应 1.2）。放本域独立测试文件（规范第 27 条）。
- **落点**：wem-core 各域 `*_tests.rs` 或 `tests/`。
- **验收**：上述场景各一条绿；CI（或本地脚本）一键跑。

## 3.9 可观测

- **现状**：agent 域 tracing 稀薄（runtime 1 处、permission 0 处），无请求关联 id——用户报「卡住了」时日志复不了盘。
- **动作**：loop 起止、每步（步号/模型/耗时/token 进出）、每次工具（名称/耗时/成败/字节数）、权限判定（命中规则与结论）、压缩（触发原因/前后用量）补结构化日志，贯穿一个轮次关联 id（复用 request_id）。
- **落点**：loop_runner.rs、tool_executor.rs、engine.rs、context。
- **验收**：跑一轮后，日志里能按关联 id 还原该轮完整时间线。

## 3.10 MCP 动态化

- **现状**：工具集启动时抓一次固定（mcp.rs:246 注释自认）；运行期断线只重连不重新发现；无 HTTP/SSE transport；readOnlyHint 被丢（MCP 工具一律按写分类，并发度为 1）。
- **动作**：工具表变更的通知处理（tools/list_changed）→ 会话工具面刷新；transport 加 HTTP/SSE；readOnlyHint 进分类（is_concurrency_safe）。
- **落点**：tools/mcp.rs、初始化装配。
- **验收**：MCP server 运行期加工具 → 会话内新工具可用；只读 MCP 工具并发执行。

## 3.11 工具面长尾

- **grep 增强**：加 output_mode（content/files_with_matches/count）、head_limit、大小写开关；遍历搬 `spawn_blocking`、循环内查 cancel、排除 .git 点目录、单文件大小上限；截断时给出总命中数。
- **file_read 分页提示**：输出总行数，「lines 1-100 of 900；用 offset=101 继续」；默认行数上限与单行截断（对齐 Claude Code 的 2000 行 / 2000 字符）。
- **apply_patch 位置语义**：纯插入 hunk 不再必然失败（空 old_text 的边界处理）；`@@ 锚点` 与 `*** End of File` 语义；Add File 剥前导 `+`；失败信息带 hunk 首行与候选行号。
- **工具文案语言统一**：知识库 5 个工具的中文指南与错误串改英文（模型面统一英文）。
- **shell 可配置**：AgentSettings 加 shell 项（默认现状；Unix 取 $SHELL，Windows 可指 pwsh）。
- **单条截断落盘位置**：从系统临时目录挪进会话数据目录（现在是 `temp_dir()/wem-tools/`，无清理逻辑），随会话销毁清理。

**验收**：逐项单测 + 一个 monorepo 里的大范围 grep 手感验证。

## 3.12 沙箱（长期项，独立立项）

- **现状**：无进程隔离、无文件系统围栏、无网络限制；agent 与它跑的任何脚本以完整用户权限运行。
- **动作**：先立设计——三档模型（read-only / workspace-write / danger-full-access，对齐 codex）与各平台实现路径（Windows 受限令牌/ACL、Linux landlock、macOS seatbelt）；先落 workspace-write 的最小可用。
- **落点**：独立设计文档 + exec 域。
- **验收**：立项设计稿通过评审后再谈实施验收。

---

**上一篇** [02-usable.md](02-usable.md)（第二批「好用」）。这是路线图三批的最后一篇；三批怎么划分、从哪读起，见 [README.md](README.md)。想接着看设计背后的调研与权衡，见 [docs/README.md](../README.md) 里「10 路线图 / 11 笔记」列出的那几篇笔记。
