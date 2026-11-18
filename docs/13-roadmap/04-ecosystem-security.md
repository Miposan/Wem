# 第三批「生态与安全」

> 这一批没有内部依赖，每一项都独立可做，按兴趣顺序取用就行。下面每一项，有定稿设计的引用设计文档，其余给的是方案方向（部分项还等着独立立项做细设计）。

## 这一批要解决什么

前两批解决的是「自己用着顺」：别掉链子、多端能一起干活。这一批面对的是另外一类问题——**当它要离开你一个人的桌面，去接触真实环境和别人的工作流时，还缺什么。** 缺的东西是几个空位：

- **连接的边界**：daemon 只靠「只监听本机」当唯一防线，本机上的任意进程（包括浏览器里的网页）都能连上它发指令。
- **隐私的边界**：`.env`、`.ssh/id_rsa` 这类凭据文件既不在敏感清单里，shell 命令还能绕开路径检查直接把内容读进上下文。
- **扩展面**：项目里再成熟的工作流（发布前的检查、生成用的模板、某个角色的专业 agent）都没法沉淀成一句可复用的调用；命令表还是 TUI 和 Web 各维护一份。
- **成本与容灾**：主模型挂了整轮就死，没有备选；跑长任务也没法设「最多花多少就停」；公司代理环境下出不去。
- **可扩展的钩子、能查的历史、能进脚本的入口、能自动跑的测试、能复盘日志**：这些支撑长期维护的东西当时都还空着。
- **最后是沙箱**：agent 和它跑的任何脚本，都是以你的完整用户权限在运行。

下面 3.1–3.12 逐项写。每一项同样按**现状 / 动作 / 落点 / 验收**四件事来；已经做完的，先看开头的「实施注记」。

## 实施注记（2026-10-02）

这一节是实施完成之后补的记录，写清每一项最终落地成什么样。

- **3.1 鉴权**：已实施——`/ws` 握手校验 Origin（无 Origin 的本机 Node 客户端放行；带 Origin 的只允许回环 `http(s)`，`file://` / `vscode-webview://` / `null` 拒绝）。Electron 生产 `loadFile` 由主进程只对固定 daemon `/ws` 规范化 Origin，VSCode webview 始终经扩展宿主转发。
- **3.2 敏感文件**：已实施——名单扩至凭据族（.env*/id_rsa* 前缀、*.pem/*.key/*.p12/*.pfx 后缀、.netrc/.npmrc/.pypirc/.envrc）+ 凭据目录（.ssh/.aws/.gnupg）；danger.rs 新增「读取敏感文件」形态（cat/head/Get-Content 等读命令触及敏感路径 → 询问，带命中/不该命中样例）。
- **3.3 扩展面**：**部分实施**——命令表下沉 `wem-protocol`；Agent 工具注册表已支持来源与 generation，MCP 按来源装配。Skills、项目级 hooks、自定义命令上收、自定义子 agent 和插件 manifest 仍未实施，作为工具插件化后续批次推进。
- **3.4 容灾与成本**：已实施——fallback 链（主模型失败切备一次，配置 `[agent].fallback_model`，会话级可覆盖）、单次 Run token 预算（超限暂停 + 可操作提示，`[agent].budget_tokens`）；主/子 Agent 的上下文窗口额度可分别配置。代理经标准环境变量（HTTP_PROXY/HTTPS_PROXY/ALL_PROXY）由 reqwest 自动生效，不再加显式配置项。e2e 场景覆盖预算熔断。
- **3.5 hook 事件集**：已实施（协议升级 + 最小事件集）——payload 扩全（event/session_id/cwd/tool/tool_input/tool_result）、退出码三级（0/1/2）、stdout JSON 决策（block/ask/additionalContext；approve 记录但忽略——自检只能收紧）、单 hook 10s 超时（kill_on_drop 防孤儿）、**Stop**（连续 3 次拒绝后强制放行防锁死）与 **UserPromptSubmit**（block 拒收 / additionalContext 附加）。PreCompact/SessionStart 等事件随 hook 需求再扩（机制已就位，加枚举值即可）。
- **3.6 检索**：已实施——`sessions.search` RPC + TUI `/search <词>`（命中消息文本进聊天区；跨会话 FTS 留后续）。
- **3.7 headless**：已实施——`wem run -p "<prompt>"`（stdout 流式、stderr 会话 id/状态、退出码反映成败；审批自动拒绝并置失败位）+ `wem --version`。
- **3.8 e2e**：已实施（首批四场景）——mock provider + 完整装配（内存 DB + mock 路由 + 真实工具集），覆盖：工具调用全链路、超窗压缩重发、断流保全、预算熔断。取消配对/子 agent 派发等场景随稳定性需求再扩（设施已就位）。
- **3.9 可观测**：已实施（关键节点）——loop 起止（耗时/成败）、每次工具（名称/耗时/成败/字节）、权限判定（deny/ask 走 info）、压缩触发（前后用量）。
- **3.10 MCP**：部分实施——readOnlyHint 进并发分类（只读工具可并发）、HTTP 形态（Streamable HTTP 端点，配置 `url` 字段）、工具按 server 来源注册；运行期 `tools/list_changed` 会重新发现工具并原子替换注册表集合，当前 Step 继续使用旧快照，下一步使用新 generation。
- **3.11 工具长尾**：已实施——grep 增强（output_mode/head_limit/case_insensitive、点目录跳过（.git 不再进搜索面）、spawn_blocking + 取消检查、单文件 5MB 上限、截断给总数）、read_file 分页提示（默认 2000 行、超长行截断、续读指引）、apply_patch（Add File 剥前导 +、纯插入 hunk 明确报错、失败信息带 hunk 首行）、知识库工具模型面文案统一英文、shell 可配置（`[agent].shell`）、单条截断落盘挪进会话数据目录。
- **3.12 沙箱**：设计稿已立，实装独立立项。

## 3.1 daemon 鉴权

- **现状（立项时）**：`/ws` 握手不校验身份，回环绑定是唯一边界；本机任意进程（包括浏览器网页，WebSocket 不受同源限制）可连 6809 调 `session.send` 让 agent 跑命令，而默认还是 bypass 模式。`--host` 一旦改成 0.0.0.0 则完全裸奔。
- **动作**：保持回环绑定，并在握手校验 Origin：无 Origin 的本机 Node 请求放行（TUI / VSCode 扩展宿主等），有 Origin 的只允许结构化解析后的回环 `http(s)` host。Electron 生产 renderer 的 `file://` Origin 不让 daemon 特判，而由 Electron 主进程只对固定 `/ws` 握手规范化；VSCode webview 不直连 daemon。不做 token 文件、命名管道或其他新凭据机制。
- **落点**：ws/handler.rs 握手路径。
- **验收**：非回环网页、`file://`、`null`、`vscode-webview://` 和前缀伪装域名被拒；回环 `http(s)`、无 Origin 的 Node 客户端通过；Electron 生产 `loadFile` 经主进程规范化后可连接。单测覆盖 IPv4 / IPv6 / localhost / file / vscode-webview / 伪装域名。

## 3.2 敏感文件名单与凭据读保护

- **现状**：危险文件清单只有 wem.json / shell rc / 若干配置文件（`safety.rs`），.env、.ssh/、.aws/、.npmrc、.netrc、*.pem 都不在；且 shell 系工具没有路径能力面——`cat wem.json`、`cat .env` 在 bypass 下全部放行，密钥进上下文再落盘。
- **动作**：补全敏感文件名与目录清单（.env*、.ssh/**、.aws/**、.npmrc、.netrc、*.pem、*.key）；shell 命令做读取侧识别（cat/type/Get-Content 命中敏感路径 → Confirm）。
- **落点**：permission/safety.rs、tools/danger.rs。
- **验收**：`shell_exec "cat .env"` 触发询问；read_file 读 .ssh/id_rsa 触发询问（即使 bypass）。

## 3.3 声明式扩展面

**现状**：命令清单已由 `wem-protocol` 统一；Agent 工具注册表记录来源并在集合变化时递增 generation，MCP 工具按 server 来源装配。Skills、项目级 hooks、自定义命令上收、自定义子 agent 和插件 manifest 仍没有实施。

**动作**：沿工具插件化路线继续推进——下一步做插件 manifest、安装授权与能力代理；Skill、命令和子 agent 分开实现，不混进 Tool Provider。

**落点**：tools/registry、tools/mcp、daemon 装配、protocol 审计字段。

**验收**：MCP server 运行期工具变化后在下一步可见；插件安装前展示能力申请；一个外部工具端到端调用成功并留下来源与版本审计。

## 3.4 模型容灾、成本与网络

- **现状**：无 fallback（主模型挂掉整轮死）；无预算/计价（/cost 只有 token）；无代理配置。
- **动作**：provider 层加 fallback 链（主/备模型配置，可重试错误耗尽后切备）；会话级预算上限（超限暂停并提示，配置项）；HTTP 客户端支持代理环境变量与配置项。
- **落点**：provider/registry.rs、config、loop_runner（预算检查点）。
- **验收**：主模型配置成不可达 → 自动切备模型完成本轮；预算到顶 → 轮次在步边界暂停且 UI 有提示。

## 3.5 hook 事件集扩展

- **现状**：hook 引擎真实在跑（PreToolUse / PostToolUse + exit code 2 语义），但 payload 只有工具名、PostToolUse 返回值被丢弃、事件集缺 Stop / UserPromptSubmit / PreCompact / SessionStart 等。
- **动作**：按干预面设计一、二实施（协议升级 + 两批事件集 + Stop hook 防死循环）；PostToolUse 回灌已在 1.8 先落半截。
- **落点**：agent/hooks.rs、tool_executor.rs、loop_runner（Stop 判定点）。
- **验收**：按设计文档的拍板点定稿后实施，配一个「测试不过不许停」的 Stop hook 验收。

## 3.6 历史检索接线

- **现状**：`AgentMessageLog::search`（sessions/agent_message_log.rs）与 `search_messages`（`session_repo.rs`）有实现、零调用方；无 RPC、无 UI 入口；跨会话检索未做（注释留着 FTS 的位置）。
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

**现状**：工具按 server 来源注册，readOnlyHint 已参与并发分类，HTTP transport 已支持；工具列表仍在启动时发现，重连只恢复既有工具的可用性。

**现状**：`tools/list_changed` 已重新发现工具并按 server 原子替换注册表集合，下一个 Step 消费新 generation，并通知客户端 Session 元数据。

**落点**：tools/mcp.rs、AppRegistry、daemon 装配、客户端事件。

**验收**：MCP server 运行期增加和删除工具，会话下一步的工具声明同步变化；正在执行的旧调用不被中途替换。

## 3.11 工具面长尾

- **grep 增强**：加 output_mode（content/files_with_matches/count）、head_limit、大小写开关；遍历搬 `spawn_blocking`、循环内查 cancel、排除 .git 点目录、单文件大小上限；截断时给出总命中数。
- **read_file 分页提示**：输出总行数，「lines 1-100 of 900；用 offset=101 继续」；默认行数上限与单行截断（对齐 Claude Code 的 2000 行 / 2000 字符）。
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
