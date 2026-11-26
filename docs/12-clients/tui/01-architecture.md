# 架构：一次按键的旅程

## 先看一个最小的终端程序

先把所有细节放到一边。任何一个终端界面程序，都在反复做三件事：

```
读事件  →  改状态  →  画屏幕  →  （回到开头）
```

- **读事件**：用户按了键、窗口大小变了、后台送来了一条消息，等等。
- **改状态**：根据这个事件，更新「现在屏幕上应该显示什么」。
- **画屏幕**：把当前的状态画成一屏字符。

wem-tui 就是把这三件事各分成一层，再加一个把三层串起来的循环：

```mermaid
flowchart TB
    run["run.rs —— 事件循环<br/>读事件 → 交给 App → 需要时才画"]
    app["app/ 状态<br/>「现在是什么样」"]
    bus["CommandBus<br/>后台 RPC · lane 保序 · 结果回填"]
    ui["ui/ 画屏幕<br/>「把它画出来」"]
    run -- "handle_key / 处理后台事件" --> app
    run -- "render（画屏幕）" --> ui
    run -- "提交命令 / 收结果" --> bus
    app -- 被读取 --> ui
```

三层之间的依赖是**单方向的**：`ui`（画屏幕那层）会去读 `app`（状态那层），但 `app` 完全不知道 `ui` 的存在。

这条规矩带来的好处很实在。你想改一个交互行为，只需要动 `app/`，画屏幕那层不用跟着改；上次重写画屏幕的性能时，只动了 `ui/` 里的数据结构，`app/` 一行都没动。

## 跟着一次按键走一遍

假设你现在是空闲状态，按下了一个字符 `a`。我们跟着这个 `a` 看它一路怎么走。

**第一步，`run.rs` 里的事件循环在等事件。** 键盘是由一个单独的线程读取的，读到之后通过一条通道送给主循环：

```rust
// run.rs（做了简化）
tokio::select! {
    Some(key) = key_rx.recv() => { app.handle_key(key); had_input = true; }
    Some(mouse) = mouse_rx.recv() => { handle_mouse_event(&mut app, mouse); }
    Some(text) = paste_rx.recv() => { app.handle_paste(&text); }
    _ = fast_tick.tick(), if !idle => {}   // 画面在动时，走快的那档定时器
    _ = idle_tick.tick(), if idle => {}    // 否则走慢的那档
}
```

**第二步，`app/` 里负责状态的代码收到这个按键。** `App::handle_key` 首先判断当前是在启动页、浮层，还是在会话里。会话里没有审批或提问占着输入时，就把 `a` 交给输入框，改动 `App` 里的输入框状态：

```rust
// app/mod.rs
pub fn modal(&self) -> Option<Modal> {
    if self.picker.open { Some(Modal::Picker) }
    else if self.agent.pending_permission_ctx.is_some() { Some(Modal::Approval) }
    else if self.agent.pending_question.is_some() { Some(Modal::Question) }
    else if self.context_view.open { Some(Modal::Context) }
    else { None }          // 没有东西占着输入，输入框拿着键盘
}
```

**第三步，主循环判断这次要不要重画。** 刚才处理了输入，`had_input` 变成了 true，于是调用画屏幕：

```rust
// run.rs
let should_draw = had_input || app.needs_redraw || animating;
if should_draw { terminal.draw(|f| ui::render(f, &mut app))?; }
```

**第四步，`ui/` 读 `App` 的状态，把它画到屏幕上。**

到这里，`a` 的旅程结束了。注意两个关键设计，它们贯穿整套系统：

- **状态只有唯一的一份**。按 `a` 只改了 `App` 里的输入框文字，没有别的地方再记一份。屏幕上显示的东西，都是从 `App` 当前状态现推出来的。
- **画不画是算出来的**：`had_input`、`needs_redraw`、`animating` 几个条件共同决定这一轮要不要画，事件来了不等于要重画。

## `app/` 这层的状态长什么样

`App` **按职责拆成好几个小结构**，每个管一块：

```rust
// app/mod.rs（挑了几个字段）
pub struct App {
    pub input: InputState,        // 输入框：文字、光标、历史、命令补全
    pub main: ChatView,           // 主对话：对话内容 + 它自己的滚动位置
    pub agent: AgentComm,         // 跟 daemon 通信：事件订阅、会话、排队与连接状态
    pub units: UnitsState,        // 执行单元条（谁在跑的那两行）+ 观察视图（点开一个看它）
    pub landing: bool,            // 独立启动页：选择、新建或删除会话
    pub landing_state: LandingState, // 启动页数据：会话列表、过滤、范围与删除确认
    pub picker: OverlayState,     // 浮层：模型 / 历史搜索 / 回退 / 帮助
    pub config_form: ConfigFormState, // /config 那个四层表单
    pub env: EnvInfo,             // 环境信息：模型、上下文、token、工作区状态
    pub phase: AppPhase,          // 当前阶段：空闲 / 思考 / 正在回复 / …
    // …还有光标落在哪、输入框有没有焦点这些「画屏幕时才产生」的东西
}
```

为什么要把状态拆成好几个小结构，而不是堆成一大堆零散字段？因为**每个小结构守住自己那一套规则**。

举一个真实例子。`ChatView`（对话内容加上它自己的滚动位置）是一个有名字的类型。系统里同时存在好几份这样的东西：主对话一份，每个子 agent 的观察视图各一份。它们走的是**同一套画屏幕的流程**。如果当初没把「对话内容 + 滚动」打包成一个类型，而是把主对话和子 agent 各写一遍，那 markdown 渲染、工具卡片折叠、滚动这些逻辑就得写两遍，早晚会写得不一样。

另一个关键点是：**改状态的入口收得很紧**。想往对话里加一条消息，只有 `ChatState::push_entry` 这一条路可走，而且它顺手会把这条消息的「版本号」加一——画屏幕那层就靠这个版本号判断「哪一块变了」：

```rust
// app/chat/state.rs
pub fn push_entry(&mut self, entry: ChatEntry) {
    self.entries.push(entry);
    self.rev_seq += 1;
    let rev = self.rev_seq;
    self.entry_rev.push(rev);   // 记下「这条是新版本了」
    self.touch();               // 打个标记：告诉画屏幕那层「有东西变了」
}
```

代码里**没有一处直接去改 `entries` 这个数组**，全都是走这个方法。这是故意的。随手改状态的代价是「改的人忘了打标记」，屏幕就停在旧画面上不更新。所以入口只留这一个。

改状态的方法按**触发来源**分文件：`key_handling/` 管键盘（目录里再按「一句话管哪一块」拆成 input / esc / observe / question / landing / overlay），`mouse_ops.rs` 管鼠标，`agent_events/` 管 daemon 推过来的事件，`session/ops.rs` 管会话的建立和恢复。你在第一步按的 `a` 走的是 `key_handling/`，而 daemon 推来的一段回复走的是 `agent_events/`。

## `ui/` 这层怎么画

`ui/` 里每个屏幕区块一个文件，它们全都是同一种形状的**纯函数**：

```rust
pub fn render(f: &mut Frame, area: Rect, app: &App)  // 读状态，往 area 这块矩形里画
```

`ui::render`（在 `shell/screen.rs` 里）是唯一的入口。画一屏时的装配顺序是这样的：

```mermaid
flowchart TB
    header["header<br/>你在哪：wem + 模型 + 用了多少上下文"]
    main["主区<br/>对话流 / 观察视图（中间一大块）"]
    queue["队列区<br/>queue：有排队消息时才显示"]
    panel["提问面板<br/>panel：模型提问时才显示"]
    input["输入框<br/>input"]
    units["执行单元条<br/>units：谁在跑"]
    header --> main --> queue --> panel --> input --> units
```

底部这一摞区块，每一块**自己报出自己的高度**（报 0 就是不显示），交给 `bands::stack` 从底边往上摆。想加一块或去掉一块，只需要改 `shell/screen.rs` 里那份清单，不用手算每一块的位置。

画屏幕这层**只读** `App`，只有一个例外：它会把几样「画这一屏时才产生出来的东西」写回去：光标该落在哪、输入框占了屏幕上哪一块、哪几行是可以点的。这些东西只有在画的当下才知道，所以由画屏幕这层给出来。它们是这一屏的副产品，不是状态。

## 跟 daemon 之间的数据往来

TUI 自己不跟模型对话、也不执行工具。所有真正的工作都通过一条网络连接（WebSocket）跟 daemon 来回：

```mermaid
flowchart LR
    subgraph tuiside["TUI（纯客户端，只管显示和交互）"]
        key["按键 / 鼠标 → 改 App 状态"]
        bus["CommandBus<br/>按 lane 调度 RPC"]
    end
    subgraph dside["daemon（唯一真相，管所有状态）"]
        srv["开始一轮对话 / 批准 / 发送 …<br/>agent 的回复文字 / 思考 / 工具调用 / 要审批<br/>谁在跑（名单）"]
    end
    key -- "BackendCommand" --> bus
    bus -- "请求" --> srv
    srv -- "结果" --> bus
    bus -- "结果通道 → App 回填 + 重绘" --> key
    srv -- "推送事件" --> key
```

连 daemon 的接口被抽象成了一个 trait（`DaemonApi`），实际的网络实现在 `ws_client.rs`。测试的时候用 `memory_daemon.rs`——一个纯内存的假实现，不连网络。事件通过广播通道进入主循环；RPC 由后台 `CommandBus` 执行，结果再通过独立通道回到 UI 线程。这样主循环既不等待 30 秒级的慢 RPC，也不会因为后台结果乱序而覆盖当前会话。

## 一处从头到尾都遵守的约定

所有消息的内容，统一从左边空 2 列开始写，正文从第 3 列起；工具调用的结果再往里缩一级。这一条对所有类型的消息都一样：用户消息、agent 回复、思考、报错、系统提示。流式生成中的内容和生成完之后的内容，用的是同一份缩进；否则一段回复在生成完的那一瞬间会整段往右跳 2 列，你正在读的地方就跑掉了。

## 这一端在整体里的位置

wem-tui 是 Wem 的终端界面，它自己不做真正的工作。跟模型对话、执行工具、保存会话，都是后台的 daemon 进程在做。TUI 只负责两件事：把 daemon 的状态画到屏幕上，以及把你按下的键变成发给 daemon 的请求。启动时它先确认 daemon 已经在运行（没在运行就顺手启动一个），然后连上去。同一个 daemon 可以同时被好几个界面连着，它们看到的是同一份会话。

## 参考了哪些现成的实现

这套设计参考了几个成熟实现：

| 参考对象 | 借鉴了什么 |
|---|---|
| Codex CLI 的终端界面（本仓库 `temp/codex` 里，代码在 `codex-rs/tui`） | 「需要重画时才重画」的帧调度、快慢两档的定时器；流式输出时分「已经稳定的一段」和「还在变的一段」来处理；代码块只在写完整之后才做语法高亮 |
| Claude Code 的 full-screen 模式（本仓库 `temp/claude_code_annotated-main`） | 用备用屏幕加自己管理的滚动；只把屏幕上看得见的那几条消息真正渲染出来；没变过的消息跳过重新解析和高亮 |
| CodeWhale（本仓库 `temp/CodeWhale`） | 整屏布局和居中面板样式 |
| Pi（本仓库 `temp/pi-agent`） | 大段粘贴折成一个占位符、工具卡片用一句话概括结果 |

一句话收尾：一次按键的旅程就是读事件、改状态、算出这一屏、写出去。ratatui 每次画屏幕时只写变化了的那几个格子，所以**慢的地方不在「往终端写字」，而在「把状态算成屏幕」这一步**：应用这边要把整段历史重新渲染一遍。旅程本身很便宜，贵的是这一步计算。
