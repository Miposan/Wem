# 行为框架：准则、提问与项目上下文

> 状态：定稿（2026-10-02 起草当日实施并验证，与实现一致；同日移除计划工具 update_plan——见文末「明确不做」）。
> 本文管一件事：模型的行为与背景——它被要求什么（准则）、能做什么结构化动作（提问）、知道什么项目事实（说明书）、请求前缀怎么稳定（成本）。
> 对应路线图第一批 1.5–1.10（已完成）。断流与超窗等失败路径在 [06-resilience.md](06-resilience.md)。

## 现状

三块拼图各自缺角，合起来是「不像一个靠谱同事」的观感：

1. **行为准则太薄**：system 里的规则条数很少，其中一条写着「be brief and direct. Do not explain what you did unless asked」——与长任务需要报进度直接冲突；没有验证、歧义处理、答复格式这些跨任务指导。对照 codex 的默认提示词（Validating your work、Sharing progress updates、Final answer 结构，275 行 21KB），我们的约 35 行 1.2KB。
2. **没有结构化动作**：需求有歧义时只有两条路——按猜的做、或把问题写进最终回复结束本轮（设计四补提问工具 ask_user）。长任务的计划不额外造工具：模型直接在回复里讲（见文末「明确不做」）。
3. **不读项目说明书**：AGENTS.md / CLAUDE.md 从来不进上下文（core / daemon / protocol 无读取点，全部命中只有 TUI 的 `/init` 提示词）——用户写下的「用 pnpm 不用 npm」「测试跑 cargo test --all」「不要动 generated/」一条也看不到。
4. **请求前缀每步都变**：system 每次组装都重建，身份段含秒级时间戳且在 system 最前（prompt.rs；pipeline.rs 每步调 assemble）——前缀从第一个块就断，DeepSeek/OpenAI 的自动前缀缓存与 Anthropic 的显式缓存一次都命中不了，长会话每步全价重算；客户端也不发任何缓存标记。

## 设计一：行为准则重写

把原有 7 条扩写为分节结构，参照 codex 的骨架按我们的场景裁剪（英文书写，模型面语言统一）：

| 节 | 内容 | 关键点 |
|---|---|---|
| Progress | 多步任务在步与步之间用一句话报进展 | 与旧的「不要解释」条对调：过程可见是默认，不是例外 |
| Ambiguity | 需求有歧义且猜测代价高时用 ask_user 问清 | 给判据：改错方向要重来的、破坏性的、找不到目标的——问；能自行查证的——不问 |
| Verification | 改完核对结果：跑项目约定的检查命令（AGENTS.md 说怎么跑就怎么跑，没说就跑最常规的），报告结果而非「已完成」 | 失败要如实说，不许静默 |
| Final answer | 收尾三段：改了什么（file:line 引用）、验证结果、未决事项 | file:line 用可点击格式，客户端渲染为跳转 |
| 保留条款 | 读前先写、最小改动、错误恢复、危险操作先向用户说明 | 从旧 7 条重排归并，不丢内容 |

子 agent 拿精简版：读前先写、最小改动、破坏性操作先说明、产出直给不客套（后两条已在 sub_agent_identity_section 里）。修一处现存的缺口：override 分支（子 agent 与自定义 system prompt）现在不追加准则段（system.rs），改为追加精简版。

## 设计二：验证闭环

三件配合，让「改完自检」从呼吁变成可执行的路径：

1. **准则层**：设计一的 Verification 节——要求做，且要求报告。
2. **回灌层**：PostToolUse hook 的输出（hooks 协议升级后：exit 2 阻断 / stdout JSON 的 additionalContext）作为附加内容回灌模型——「每次 apply_patch 后跑 cargo check，有错就告诉模型」这类配置由此可落地。本批先落「回灌」半截：PostToolUse 的 stdout 若非空，作为补充 ToolResult 追加到该工具的 result 之后（标注来源 hook）；协议升级的完整形态随路线图 3.5。
3. **命令来源**：不新增 run_checks 工具——检查命令来自项目说明书（设计三）与模型常识（cargo test、npm test），用既有 shell_exec 跑。避免为「知道跑什么」造工具，那是文档的职责。

不做强制自动验证（每次编辑后自动跑检查）：daemon 侧强制跑会拖慢节奏；VSCode 端由语言服务实时呈现诊断（[../vscode/03-编辑器集成.md](../vscode/03-编辑器集成.md)），两条路互补。

## 设计三：项目说明书加载

**收集**：从工作目录向上逐级到项目根（以 `.git` 为标记），每级找 `AGENTS.md`（兼容名：`CLAUDE.md`——用户可能已有 Claude Code 生态的文件；`.wem/AGENTS.md` 为项目内专属位置，同名时 `.wem/` 下优先）；加用户级 `~/.wem/AGENTS.md`（跨项目偏好：「回答用中文」这类）。

**合并与上限**：按「用户级 → 项目根 → … → 工作目录」排序拼接（越深越后，深者靠后自然形成覆盖语义），每段标注来源路径；总量设上限（默认 32KB，超出截断并注明），防止超大文件挤占预算。

**注入位置**：system 静态段尾部（identity → tools → rules → safety → **project_doc** → 动态环境段最后）。选静态段尾部的理由：项目文档在一次会话里稳定不变，放静态区不破坏前缀缓存；环境段（git/dirty/上下文）是动态的，永远排在最后。

**明确不做**：不加 `agent.instructions` 配置字段（审计建议过）——指令文件与配置文件两套载体只会打架，文件是唯一载体。

## 设计四：结构化提问工具 ask_user

**形状**：`ask_user(questions: [{id, header, question, detail?, options: [{label, description}], multi_select?}], autoResolutionMs?)`，1–3 个问题、每个 2–4 个选项。对齐成熟 agent（Claude Code / Codex / DeepSeek harness）的四件事：

- **稳定 id**：答案按 id 映射回问题（不是按问序）——跳题 / 部分回答不错位。
- **「其它」自由文本**：选项之外客户端自动追加一项，用户可自己输入；模型不必写（写了算重复）。
- **多选**：逐题 `multi_select`（缺省单选）。
- **非阻塞自动解决**：`autoResolutionMs`（60000–240000，越界钳位）——有用但不必卡住的问题，到点若用户未答，客户端按下标 0（推荐项）自动提交让模型继续；用户任何输入即暂停。`detail` 为辅助文本，随问题渲染但不进选项标签。

**机制**：复用审批的等待通道——新事件 `UserQuestionRequired { questions, auto_resolution_ms }` → 客户端浮层（TUI 底部面板逐题、Web / VSCode 按钮）→ oneshot 回执（每问 `QuestionAnswer { id, selected, custom }`：选中索引可多个 + 「其它」文本）→ 作为工具结果回给模型。超时/取消语义与审批的 fail-safe 不同：审批超时按 Deny（安全方向），提问超时按「用户未回答」返回——模型据此自己决定（保守收尾或继续猜），没有安全含义。取消（用户 Ctrl+C）同样返回「未回答」。

**工具面**：只给主 agent。子 agent 卡住时的既有通道是 `send_to_agent(target_id="main")` 问主 agent——保持这个分工，不开第二个口。

## 设计五：请求前缀修复（缓存与成本）

- **时间戳移出 system**：身份段去掉 Current time 行；时间由 `current_time` 工具承担（已存在）。准则里不承诺「你知道现在几点」，需要时间就调工具——模型对时间的真实需求是低频的。
- **Anthropic 显式缓存**：请求体打 cache_control 断点——system 末尾、tools 末尾、最后一条 user 消息（3 个断点，上限 4 留余量）；前缀稳定后命中率自然上来。
- **Chat / Responses**：前缀字节稳定（时间戳移出后自然成立）即可吃服务端自动前缀缓存——DeepSeek 上下文缓存与 OpenAI 自动缓存都是服务端自动生效、无需客户端配置。`prompt_cache_key`（OpenAI 系列的显式缓存路由键）暂不做：它需要在 Provider 接口上加一条会话标识的传递链，收益限于缓存路由优化，等有真实命中率问题再补。
- **验收**：单测断言「连续两次 assemble 的 system 字符串逐字节相等」；Anthropic 请求体含断点字段。

## 落点与测试

| 设计 | 落点 |
|---|---|
| 一、准则 | context/prompt.rs、context/system.rs |
| 二、验证回灌 | runtime/tool_executor.rs（PostToolUse 回灌） |
| 三、说明书 | context 域新增装载器 + system.rs 接线 |
| 四、提问工具 | tools/（新工具）、tool_executor（等待通道）、protocol/event.rs、三端 UI |
| 五、前缀 | context/prompt.rs、context/system.rs、provider 三家客户端 |

测试：

1. 说明书：目录层级合并顺序单测；超限截断单测；一份真实 AGENTS.md 端到端（新会话 system 含其内容）。
2. 提问：mock 会话里模型调 ask_user——事件送达、回执注入、模型继续。
3. 前缀：system 逐字节相等断言；缓存断点字段断言。
4. 准则与工具说明的语言统一（配合 3.11）。

## 明确不做

- **计划工具（update_plan）**：早期版本有过——模型全量提交 `[{step, status}]`，界面渲染输入框上方一行「计划 2/5」。移除的理由：① 界面只给计数、看不到计划本身，「给用户看进度」这个卖点没兑现（真正该看到的是那几步内容，那是 Claude Code 的 TodoWrite 会铺出来、还能交互的东西）；② 计划只活在某次 tool call 的对话历史里、不重新注入，「给模型压住目标漂移」（Anthropic 对 TodoWrite 的原始定位）也被削弱；③ 与工具卡流（`Read a.rs`、`⠋ Running cargo test`——正在干嘛的真信号）信息高度重叠。多步任务直接在回复里讲计划。
- **记忆自动附着**（03-context-manager 预留的记忆层）：与项目说明书不同——它要的是跨会话的事实沉淀，值得独立设计，不搭车。
- **按模型分流提示词**（不同模型不同准则）：当前一个组装点加参数即可支持，但没有真实需求前不分支。
