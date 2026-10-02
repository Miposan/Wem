# TUI 终端客户端（wem-tui）

> 状态：定稿。
> 实现与文档冲突时，要么改实现要么改文档并注明原因。

## 定位

wem-tui：终端界面的一切——事件循环、状态机、渲染管线、交互约定。它是个纯客户端：不初始化任何服务端组件（provider、工具、MCP），启动时确保 daemon 在跑然后 WS 连上去。

## 架构：三层分离

代码按「谁管什么」分三层，依赖单向（ui 读 app，app 不知道 ui）。TUI 不读 wem.json——连接端口用协议常量 DEFAULT_PORT（WEM_PORT 环境变量可覆盖），主题在自己的状态文件里：

- **app/**：状态机。App struct 按职责拆子 struct（input 输入框、chat 对话条目、scroll 滚动与选区、agent 通信、picker 浮层、config_form 配置表单、env 环境信息），行为按操作类型拆 impl 文件（key_handling 键盘、mouse_ops 鼠标、agent_events 服务端事件、session_ops 会话操作）。纯逻辑，不画图
- **ui/**：渲染。每个区块一个文件（header / chat / input / footer / picker / config_form / docs），全部函数式（render_footer(f, area, app)），读状态画帧，无副作用。共享的展示工具在 text.rs（截断、耗时格式化、spinner、token 格式化）、布局工具在 layout.rs（wrap、居中矩形）
- **run.rs**：事件循环。三个事件源汇进主循环（键盘鼠标线程、WS 推送、tick），按键喂给状态机，按需调渲染

这个分离的实际收益：改交互只动 app/，渲染不重编；布局缓存那次性能重构动了渲染层的数据结构，app/ 一行没改。

## 事件循环（run.rs）

**三个事件源。** crossterm 事件在一个独立线程 poll（50ms 窗口），经 channel 转发进主循环——线程只做 IO，不碰状态。服务端事件（agent.event 通知）转成 broadcast。tick 是定时器。

**双速 tick。** 活跃（回复进行中）80ms——spinner 动画和流式渲染需要帧率；空闲 500ms——只轮询事件和 git 状态，不重绘。曾经恒定 80ms：空闲时每秒 12.5 次全量渲染，长对话的渲染管线是 O(n)，纯浪费。切换靠 select 分支条件（idle 标志），MissedTickBehavior::Delay 保证切换回来不补发积压 tick。

**绘制条件。** 不是每个 tick 都画：有输入、有人标记了 needs_redraw（服务端事件到达自动置位——空闲时 SystemNotice 推送也显示）、或活跃中。空闲 tick 到了但什么都不变就不画。

**粘贴兜底。** bracketed paste 是终端的可选特性，mintty（Git Bash）支持不完整。失效时粘贴多行文本的换行符变成一个个 Enter 键——每个触发一次提交，三条消息排队、内容碎裂。检测事件源头：30ms 内连续到达的 Enter 判定为粘贴特征，降级成换行（Shift+Enter 语义）。人工按 Enter 距上一键远超 30ms，不受影响。

## 渲染管线与布局缓存

聊天区一次渲染分三步：

1. **build_entries_lines**：entries 列表 → 带样式的逻辑行。每种条目类型（用户消息、助手正文、thinking 折叠、工具卡、系统提示、错误）的样式逻辑在这。markdown 用 pulldown-cmark 解析、syntect 高亮，结果缓存在条目的 OnceCell 里（同一条目只解析一次）
2. **wrap_lines_with_offsets**：逻辑行 → 视觉行（layout.rs）。字符级显示宽度测量（中文宽 2、emoji 宽 2），超宽断行保留 span 样式。为什么自建不用 ratatui 的 Paragraph::wrap——后者内部折叠超长行但调用方拿不到真实行数，auto_scroll 贴底和滚动指示就没法算
3. **虚拟窗口渲染**：按 scroll 取 [scroll, scroll+visible) 画。几千行的对话只画可见的几十行

**布局缓存解决什么。** 曾经每次按键、每个 tick 都全量跑这三步——几千行历史每次几十毫秒，长对话下打字有延迟感（后重构）。现在 entries 部分（历史）的结果缓存在 ChatState.layout：缓存键 = 内容版本号 + 终端宽度 + 主题名。版本号由 ChatState 的统一写入入口维护（push_entry、工具结果回填、折叠切换都 bump），漏 bump 的后果是显示 stale——所以写入路径全部收进了方法，没有裸的 entries.push。

**缓存键里的 tick 例外。** 有工具卡在执行中（spinner 动画）时键包含 tick 帧号——等于放弃缓存（spinner 每帧在变）。执行结束自动恢复缓存。这个例外诚实记录：后台任务执行中用户滚动历史仍会卡，已知未解。

**streaming 部分不缓存但增量。** 流式输出每帧都在变，缓存无意义——但它只有一小块（当前回复），每帧重建它加历史缓存命中，成本可控。

**选区复制走现场重建。** 缓存里存完整视觉行（不可见的也在），因为鼠标选区跨窗口时（选中后滚动了）复制要能拿到全部内容。复制是低频操作，但重建路径（full_visual）还是按需执行而不占渲染热路径。

## 会话与本地状态

**接续逻辑（App::new）。** 启动时三步：上次房间 id 和 workspace 匹配（tui-state.json）→ 接续该房间；不匹配 → 该项目最近的房间；都没有 → 新建（绑定工作目录）。换目录启动不会串到别的项目的会话。恢复的房间从事件流重建 UI 条目（rebuild_entries）——历史里没有 tool_result 回填的卡标「未完成，进程中断」，不再显示假 spinner（曾经显示永不结束的 spinner 加计时，误导）。

**tui-state.json**（数据目录）记四样（主题也是其中之一——TUI 自己的偏好不进 wem.json）：房间 id 加 workspace（接续）、命令使用计数（/ 命令补全按频率排序——常用的排前面）、输入历史（Ctrl+R 搜索跨启动可用）。保存统一走 App::save_state，参数组装只写一处。

## 交互约定

对标 Claude Code 的终端习惯（拍板记录在 cli-ux-claude-code-parity）：

- j/k 导航（浮层和配置表单里 vim 键只在没输入过滤时生效——过滤中它们是普通字符，否则含 j/k 的标题永远输不进去）
- 行编辑键（readline 习惯）：Ctrl+A/E 行首尾（Ctrl+Home/End 整框首尾）、Ctrl+U/K 删至行首/尾、Ctrl+W/Alt+Backspace 删前词、Alt+B/F 词移动；↑↓ 在多行输入内先跨行移动光标，首末行才翻输入历史或命令菜单
- ? 帮助、/ 命令补全（Tab 补全、回车执行选中项而不是提交输入框内容）、Ctrl+R 历史搜索浮层
- Esc 三层语义：编辑态取消编辑 / 编辑页回列表 / 列表退出浮层。配置表单有未保存改动时 Esc 退出要按两次（防手滑丢整张表单）
- 回复进行中发消息：交给服务端排队（忙时投递，缺省 followUp；本地补偿单槽已退役）。「已排队：第 N 位」以系统提示条回来
- 计划进度行：模型用 update_plan 提交计划时，输入框上方显示一行「⊞ 计划 2/5 — 当前步」（PlanUpdated 事件的投影，不进消息流）
- 提问浮层：ask_user 触发居中卡片逐题选择（↑↓ 移动、Enter 确认/下一问、Esc 跳过）；答案经 session.resolve_question 回执
- 工具卡点击展开结果；连续同名调用折叠成组（file_read ×3，长任务不刷屏）
- /config 四层表单：provider 列表 → 字段编辑 / 模型拉取 / 默认模型选择

一个全局约定：所有消息类型的内容从同一列开始（第 3 列），工具结果统一缩进二级——对齐修过一轮，此前 thinking、错误、系统提示各起一列，视觉跳。

## 已知边界（诚实记录）

- 粘贴检测是速率启发式，人为 30ms 内连按 Enter 会误判成换行。概率极低，且换行可删、误提交难收，取舍明确
- 输入框内部操作是 O(n)（byte_pos 每次全扫描）——粘贴几千行后每次按键才可感，未优化
- spinner 动画期间缓存失效（见上），后台长任务加滚动历史的组合仍卡
