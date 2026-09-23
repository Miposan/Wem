# Agent 循环的参照设计（三家源码调查）

> 状态：源码级调查稿。2026-09-07 成文。Codex 与 Claude Code 的结论来自 temp/ 下源码的实地阅读（附 file:line）；dsh 基于官方架构文档，未逐行验证，文中标注。二手解析文档（how-codex-works、how-claude-code-works）与源码不一致的地方，以源码为准，文中标明。
> 本篇是 [02-loop.md](02-loop.md) 的参照系：先看别人怎么做，再看我们怎么做。深入讲三家——OpenAI 的 Codex、Anthropic 的 Claude Code、DeepSeek 的 dsh。
> 代码块惯例：「真实」指源码形态（可能省略无关字段）；「重建」指按源码逻辑重写的可读版本（字段名与源码一致）；未标注的是通用伪代码。

> **导读**：§1 先讲清楚「agent 循环」是什么——所有 agent 共享的最小骨架，以及讨论中会用到的六个词（agent、run、loop、step、state、history）；§2 一张表看三家全貌；§3、§4、§5 分别完整走一遍 Codex、Claude Code、dsh，从一条消息进入讲到它结束，顺着代码讲；§6 把三家的差异归纳成四个问题，并给出对我们设计的启示。只想了解全貌的话，读 §1、§2、§6 就够。

## 1 循环是什么

### 最小骨架

先确定讨论的对象。一个「agent 循环」剥到最简，长这样：

```text
loop {
    1. 组装上下文（历史对话 + 系统提示词，如果超限先压缩）
    2. 把上下文发给模型，流式接收响应（文本、思考、工具调用）
    3. 模型没有要工具 → 收尾结束
    4. 模型要了工具 → 执行，把结果放回上下文，回到第 1 步
}
```

三家在这套骨架上是一致的，有三个共同点：

- **不设步数上限**。循环转多少圈，由「模型是否继续要工具」决定，不用 max_steps 硬性截断。防止失控的手段放在别处（预算、连续失败检测、压缩）。
- **工具结果作为普通消息放回上下文**。模型看到的不是"函数返回值"，而是又一条 user 消息，跟历史在同一个上下文里，模型可以对着它继续推理。
- **会话是只追加的记录**。每一步都追加进会话文件或事件流，恢复会话就是重放记录。

所谓「循环设计」，就是在这个骨架上解决四个问题。这四个问题贯穿全篇，§6 会汇总答案：

1. **忙时输入**：agent 正在运行，你又发了一条消息，怎么办？
2. **工具并发**：模型一次请求了三个工具，怎么执行？
3. **错误恢复**：模型服务出错、或者输出超长了，怎么办？
4. **谁能叫停**：谁来决定"这一轮可以结束了"？

### 六个词：agent、run、loop、step、state、history

后文会反复用到这六个词，先在这里把它们讲清楚。前两个是「谁在跑、跑没跑」，中间两个是执行层次，后两个是状态与持久层：

```text
一次会话 = history（只追加的全部记录，贯穿所有 run）
  一个 agent（执行实体：有身份、有上下文、有队列；主 agent 常驻会话，子 agent 任务级）
    一次 run（状态：agent 的一次运转，从用户输入到落定）
      └── 一次 loop（段：一段模型连续决策）
           └── 一次 step（行动：一次模型请求 + 工具批次）
  state（运行时状态：消息历史 + 控制信息，可从 history 重建）
```

**agent** 是执行实体，对应操作系统里的进程：有身份、有上下文、有自己的队列和名下的后台任务，能被派发、转后台、取消、枚举。Wem 的设定：一个 session 有且只有一个主 agent（常驻，唯一接收用户输入），其余都是子 agent（主 agent 派发，任务完成即销毁，权限受限）。

**run** 是状态，不是对象：agent 正处于一次运转中——从用户发出一条消息开始，到系统不再自行继续为止（落定后 agent 回到 idle）。期间可以串联多个 loop——上下文快满时续跑、后台任务完成后被通知唤醒，对用户都是同一次回复。run 落定的判断（输入队列空 + 名下后台任务空）由 agent 自己持有，不靠调用链约定。

**loop** 是 run 里的一段：从把上下文发给模型，到模型这次不再调用工具（一段模型连续决策）。Wem 的实现里，压缩发生在 loop 内部的组装阶段（下一圈的行动前），不会把 loop 分裂成两段。

**step** 是一次行动：模型的一次请求 + 这次请求的工具批次执行。一个 loop 由多个 step 组成——先读文件、再改代码、再确认一遍，每次「请求 → 执行 → 结果放回上下文」是一个 step。

**state** 指循环的运行时状态——循环自己需要记住的一切。主体是消息历史：每一步的对话和工具结果都追加在这里，下次请求时构成上下文的主体。外加一组不进上下文的控制信息：走到哪一步、上一轮为什么继续、重试了几次、有没有被打断。它和「上下文」的关系是源与投影：上下文是每次请求前从 state 组装出来的（消息部分 + 系统提示 + 环境注入），控制信息那部分永远不会发给模型。三家存放 state 的容器不同（Codex 放在任务对象里、Claude Code 放在生成器的 State 对象里、dsh 放在插件服务里），对应的是同一件事。

**history**（历史记录）指一次会话从头到尾的全部事实：每条消息、每次工具调用与结果、每个生命周期事件，只追加、不改写。它和前四个词不在同一维度——run、loop、step 是一次处理的执行层次，history 是贯穿所有执行的持久层。它和 state 的分工是：state 是内存里的当前进度，history 是落盘的全部事实；恢复会话，就是从 history 重建 state。三家持久层的形态不同（Codex 是 rollout 事件文件、Claude Code 是 jsonl 消息流、dsh 是 session/event 双通道），共同点是只追加。

用例子串一遍。假设让 agent「修一下 demo.rs 的 bug，跑通测试」，实际经历是：

```text
你：「修一下 demo.rs 的 bug，跑通测试」
 │
 ▼
run 1 —— 从你这句话开始，到回复完成结束
│
│  loop 1（由你的消息触发）
│    step 1  请求：把上下文发给模型
│           模型：要工具 file_read，读 demo.rs
│           执行：读取，结果放回上下文
│           模型：看到代码，要工具 apply_patch 改一处
│    step 2  执行：修改，diff 放回上下文
│           模型：看到 diff，要工具 shell_exec("cargo test")
│    step 3  执行：测试失败，报错放回上下文
│           模型：看到报错，再要 apply_patch 改一处
│    step 4  执行：改完，再跑测试
│           模型：看到测试通过，不再要工具，输出「已修复，测试通过」
│  loop 1 结束（模型不再要工具）
│
│  （到这里 run 1 可能还没结束：如果上下文快满，会触发自动压缩，
│    压缩本身是一次模型调用，结束后可能再起一个 loop 继续；
│    如果没有触发，run 1 到这里结束）
│
│  你接着输入，或排队的消息被处理 → 开始新的 run
└─
```

对照这个例子看六个词：**agent** 是从头到尾干活的那个主 agent；**run 1** 是它的一次运转——你这条消息引发的整个过程；**loop 1** 是模型连续决策的一段，包含 4 个 step，到"模型不再要工具"结束；**step 1-4** 是每一次"模型看到新东西后再次决策"；**state** 是每一步之间循环记下的信息（上下文里多了哪些结果、进行到哪一步、上一轮为什么继续）；**history** 是上面这些的全部——你的消息、4 个 step 的工具调用与结果、最终的回复，都追加进同一条会话记录，run 结束后它还在，下次打开会话时从它恢复。

后文读到各家代码里的 run_turn、Step 循环、State 对象这些名字，对应到这个例子里的某一段就行——它们描述的是同一个流程。

## 2 三家全貌

|                 | Codex（OpenAI）            | Claude Code（Anthropic）               | dsh（DeepSeek）                |
| --------------- | -------------------------- | -------------------------------------- | ------------------------------ |
| 语言 / 循环结构 | Rust / 任务框架 + 两层循环 | TypeScript / 双层生成器                | TypeScript / 插件 + 分阶段事件 |
| 循环核心文件    | session/loop.rs（2737 行） | query.ts（1729 行）                    | 分散在插件（文档级）           |
| 循环状态放哪    | 任务对象 SessionTask       | 生成器内的 State 对象                  | 插件持有的服务                 |
| 忙时输入的方案  | 统一队列，下一轮开始时注入 | 本轮不打断，排到结束再处理 + interrupt | 双队列，到边界领取（持久化）   |
| 错误的方案      | 错误作为事件，本轮正常收尾 | 可恢复的错误先内部处理，用户无感       | 错误交给分阶段事件处理         |
| 调查方式        | 源码                       | 源码                                   | 官方文档                       |

三家最大的不同可以概括成一句：**Codex 追求循环本身简单**，把复杂判断都放到循环外面，出错就当事件记录、本轮正常结束；**Claude Code 追求体验连续**，把重试、续写、压缩都收进循环内部处理，让用户几乎感觉不到中间出错；**dsh 追求可回放、可扩展**，所有状态都是持久事件，任何干预都挂在循环的阶段之间。

## 3 Codex：任务框架 + 极简循环

### 消息进来之后，Codex 先做什么

设想一个场景：你对着 Codex 的终端输入「帮我看看这个报错」。Codex 内部先做判断：现在能不能开始处理这条消息。

能不能开始，取决于会话当前在做什么。Codex 把会话里发生的每种活动叫一个"任务"，任务有三种类型：

```rust
// 真实（state/loop.rs:67）
enum TaskKind { Regular, Review, Compact }
```

Regular 是正常的对话任务；Review 是审查任务；Compact 是压缩任务。如果你发消息时正在跑一个 Regular 任务（模型正在回复），Codex 不会让正在进行的回复停下来，而是把你的新消息放进一个队列（下一节细讲）；如果正在跑的是 Review 或 Compact 任务，它直接拒绝这条新消息——因为审查和压缩都在修改上下文，这时候插入新输入会破坏状态。

判断完"能不能开始"，接下来才是真正的循环。这两部分分别放在两个文件：判断"能不能开始"的任务框架（tasks/mod.rs，987 行），和"开始之后怎么运行"的循环（session/loop.rs，2737 行，入口函数叫 run_turn）。两者的关系是：任务框架调用 run_turn；run_turn 运行完返回后，任务框架再检查一次队列，如果还有输入，就再调用一次 run_turn（tasks/regular.rs:77-92）。**任务框架决定要不要再运行一轮，run_turn 决定这一轮内部怎么转。**

### run_loop 的主循环

run_turn 内部是一个普通的无限循环。先看简化版骨架，完整逻辑在后几节展开：

```rust
// 重建（loop.rs 主循环）
fn run_turn(...) {
    auto_compact_if_over_budget();          // 第 0 步：上下文快超限就先压缩
    loop {
        drain(pending_input);               // ① 把排队的消息并入上下文（下节讲）
        resp = sampling(messages);          // ② 把上下文发给模型，流式接收响应
        if resp.tool_calls.is_empty() {     // ③ 模型这次没有要工具？
            if !has_pending_input { break } //    并且队列也空了 → 结束
        }                                   //    否则继续（还有输入要处理）
        for call in resp.tool_calls {       // ④ 执行模型要的工具
            spawn(run_tool(call));          //    怎么并发，见「工具并发」节
        }
        messages.push(tool_results);        // ⑤ 工具结果放回上下文
    }                                       //    回到 ②，模型看到结果继续决策
    run_stop_hooks();                       // ⑥ 要结束了，先跑一遍收尾钩子
}
```

读这个骨架，注意三件事。第一，循环靠"模型还要不要工具"推进——要就继续，不要才可能结束。第二，**模型没要工具不等于一定结束**，如果队列里还有新消息，循环会继续处理（这就是上一节说的忙时输入）。第三，工具结果不是单独存放，而是作为上下文的一部分交回给模型，让模型看到结果后再决定下一步。

### 忙时输入：消息进了哪个队列

上一节留了个问题：模型正在回复时，你的新消息进的那个队列，具体是什么样？

Codex 的队列叫 InputQueue（input_queue.rs，482 行）。它有两个特点。第一，它不只服务用户——你在终端输入的消息，和 agent 之间互相发送的消息，都进这同一条队列。第二，队列里的消息分两类：一类需要优先处理、打断当前输出（叫 Steer），一类是普通排队（叫 Mailbox）：

```rust
// 重建（input_queue.rs:35）
struct InputQueue {
    mailbox: VecDeque<Input>,    // 消息本体，按顺序排队
    watcher: WatchSender,        // 队列里有新消息时，用来唤醒循环
}
```

这些消息进入上下文的时机是**下一轮循环的开头**，也就是主循环骨架里 ① 的那一步。Codex 不会在工具执行到一半时插入消息（那会干扰正在执行的工具），而是等这一轮结束、下一轮把上下文发给模型之前，一次性把排队的消息合并进去。

这里有两个细节值得注意，我们自己的队列方案里没有：

- **第一轮采样前不合并**（loop.rs:234）——第一条消息要完整进入上下文，不能混入其他内容。
- **自动压缩之后不立即合并**（loop.rs:458）——压缩刚改写过上下文，马上插入新输入容易出错。

### 小结

Codex 处理一条消息的完整过程：任务框架判断能否开始 → 可以则进入 run_loop 的循环 → 忙时的消息进 InputQueue、下一轮开头合并 → 模型不再要工具且队列为空才结束。接下来两节讲主循环里 ④⑤ 两步的细节。

### 工具并发：每个调用一个任务，用锁控制读写

Codex 执行一批工具的方式：每个工具调用单独建一个异步任务，用一个读写锁控制并发——**只读的工具调用共享读锁（可以并行），写操作独占写锁**：

```rust
// 真实（tools/parallel.rs:94、:168-172）
for call in calls {
    tokio::spawn(async {
        let _guard = if tool_supports_parallel(call) {
            rwlock.read().await    // 可以并行
        } else {
            rwlock.write().await   // 独占
        };
        run_tool(call).await
    });
}
```

这里有一处和二手文档不一致，需要说明：how-codex-works 说 Codex「把调用按并发安全分批，只读一批并行、写一批串行」。源码里并没有切批的动作，就是每个调用单独起任务、用锁来保证读写互斥。分批和锁这两种方式效果相同，但锁的实现更简单。

### 错误处理：错误作为事件，本轮正常收尾

Codex 对错误的处理方式贯穿始终：**出错时不打断本轮的正常收尾**。模型服务出错时：

```rust
// 重建（loop.rs:536-546）
match err {
    Retryable => retry_with_backoff(),        // 网络类错误，退避重试
    _ => { emit(EventMsg::Error { msg }); /* 本轮正常收尾 */ }
}
```

网络断线有专门的重试机制（responses_retry.rs:22，带退避，期间向界面发 "Reconnecting" 事件）。整个循环里只有 TurnAborted 会真正向上抛出，抛出之后还有任务框架的 on_task_finished（tasks/mod.rs:593）负责收尾。被中断的原因是一个枚举：

```rust
// 真实（protocol.rs:4220）
enum TurnAbortReason { Interrupted, Replaced, ReviewEnded, BudgetLimited }
```

### 什么时候结束：一个「或」的判断

Codex 判断"要不要继续"，不是简单地看"模型还调不调工具"，而是一个或运算：

```rust
// 真实（loop.rs:385）
needs_follow_up = model_needs_follow_up || has_pending_input;
// 模型没要工具，但还有排队的消息 → 继续
```

### 小结

Codex 的整体做法是让循环本身保持简单：复杂的判断（什么时候注入消息、什么时候算结束、出错怎么办）都放在循环外，或简化成单条逻辑。这样做的好处是每一行都可预测、容易读懂；代价是没有自我修复能力——遇到 max_output_tokens 这类可以恢复的错误，它也会当成错误结束本轮，需要用户再发一次。

## 4 Claude Code：生成器循环与错误恢复

### 双层结构

Claude Code（TypeScript）的循环结构和 Codex 相反，代码更复杂。外层是 QueryEngine（QueryEngine.ts，1295 行），负责会话的整个生命周期；内层是 query()（query.ts，1729 行），一个 async generator——不是普通的循环，而是可以暂停、可以恢复、每执行一段就向外层交出一个事件的生成器：

```typescript
// 真实（query.ts，签名节选）
export async function* query(params: QueryParams): AsyncGenerator<StreamEvent | Message | ..., Terminal>
```

生成器带来的好处是：调用方（QueryEngine）用 `for await` 逐条读取事件，一边读一边渲染，不需要等整个循环结束。循环自身的进度集中放在一个可变的 State 对象里，每到一个"继续点"就整份更新 State：

```typescript
// 真实（query.ts:204-217）
type State = {
  messages: Message[]                      // 完整上下文
  turnCount: number
  maxOutputTokensRecoveryCount: number     // 输出超长时的恢复次数
  hasAttemptedReactiveCompact: boolean     // 是否尝试过响应式压缩
  stopHookActive: boolean | undefined
  transition: Continue | undefined         // 上一次循环是因为什么继续的
}
```

`transition` 字段是理解 Claude Code 循环的关键——**每次继续都带着原因**：工具结果就绪、压缩完成、恢复成功……循环一共有几种行为，数一下 transition 的取值就知道（源码里是 7 个）。

### 忙时输入：本轮不打断

Claude Code 处理忙时输入的方式和 Codex 不同：**query 循环内部没有任何输入入口**。loop 运行期间你发来的消息，由 QueryEngine 层存下来（queued_command），等这一轮结束再处理；真正的中断走独立的 interrupt()（QueryEngine.ts:1158）。

这处和二手文档不一致：how-claude-code-works 把「steer 注入」列进了循环的继续站点之一，源码不支持这个说法。Claude Code 的实际做法是，正在运行的任务不打断，需要打断时用专门的 interrupt 机制。

### 错误恢复：先内部处理，用户无感

这是 query.ts 里最复杂的部分，也是 Claude Code 和 Codex 差异最大的一处。Codex 遇到可恢复的错误直接当错误结束本轮；Claude Code 会**先把错误按住，在循环内部尝试恢复，恢复不了才暴露给用户**。

以输出超长（max_output_tokens）为例。模型的响应写到一半被截断时：

```typescript
// 真实（query.ts:799-823、:1188-1245、:164）
const MAX_OUTPUT_TOKENS_RECOVERY_LIMIT = 3;

async function recoverMaxOutputTokens() {
  await escalate(8_000, 64_000);            // ① 把输出上限从 8k 提到 64k
  await injectMetaResumeMessage();          // ② 注入一条续写提示，让模型接着写
  // "Resume directly. No apology, no re-reading..."
}
```

最多重试 3 次，都失败才把错误交给上层。用户实际看到的效果是：模型话说到一半停了一下，然后接着说完——**而不是**收到"出错了，请重试"。

另一种需要恢复的情况是上下文超长（prompt too long，HTTP 413）：先尝试丢弃历史里旧的工具结果（query.ts:1088），再做响应式压缩（:1130），都不行才返回错误。源码里有一段注释说明了一个原则：这种失败情况下**不运行 stop hooks**——因为模型还没有产出有效响应，不能逼它继续，否则会陷入反复尝试又反复失败的循环。

### 工具并发：按连续安全段分批

Claude Code 执行一批工具的方式和 Codex 不同：把调用列表里**连续且并发安全**的调用并成一批，读批并发执行（上限 10 个），写批串行：

```typescript
// 真实（toolOrchestration.ts:91 语义）
// 把相邻且都标记为并发安全的调用并成同一批
const batches = partitionConsecutiveSafe(calls);
for (const batch of batches) {
  batch.safe ? await concurrent(batch, 10) : await serial(batch);
}
```

和 Codex 的锁方案相比，两者效果接近，但 Claude Code 保住了同一批内调用的执行顺序，代价是需要维护切批的逻辑。

### 结束方式：十种原因，而且不一定由模型决定

Claude Code 的循环结束时返回一个 reason，共有十个值：

```typescript
// 真实（query() 返回 reason 的全部取值）
type StopReason =
  | 'blocking_limit'      // 预算或额度达到上限
  | 'image_error'         // 图片处理出错
  | 'model_error'         // 模型出错
  | 'aborted_streaming'   // 响应流被中断
  | 'prompt_too_long'     // 上下文超长且恢复失败
  | 'completed'           // 正常完成
  | 'stop_hook_prevented' // 模型想停止，但被 hook 拦下
  | 'aborted_tools'       // 工具执行被中止
  | 'hook_stopped'        // hook 主动停止了循环
  | 'max_turns'           // 达到最大轮数
;
```

注意其中 `stop_hook_prevented`：模型想停止时，hook 系统可以拦下停止请求，让它继续——「测试还没通过，不能停」就是这样实现的。也就是说，**结束不完全是模型说了算**，外层系统和 hook 都有决定权。

### 小结

Claude Code 把 Codex 放到循环外的那些复杂处理（错误重试、续写、响应式压缩）全部收进了循环内部，换来的是更连续的体验：一次较长的对话里，中间出错几乎都被内部消化。代价是 query.ts 有 1729 行，对单人维护的项目来说，这是实际存在的复杂度。

## 5 dsh：持久事件 + 分阶段干预

dsh（DeepSeek Harness）与前两家不同。它的循环不集中在一个大文件里，而是建立在两条原则上：**状态都用持久事件记录，干预都挂在循环的阶段之间**。本节内容基于官方架构文档（docs/architecture.md、docs/agent-lifecycle.md），没有逐行核对源码。

### 双轨事件：哪些信息需要保存

dsh 把循环产生的信息分成两类。需要重放的——消息、工具调用、生命周期事件——写入只追加的 session/event 通道；不需要重放的实时信息——运行状态、进度、指示器——走 agent/* 通知通道，不落盘。归类判据只有一条：**断线重连后还需要的信息才保存**。

这一点对我们有直接启发：我们的 SessionEvent（持久保存）和 AgentEvent（实时广播）正是同样的分工——只差 AgentEvent 没有序号，断线重连后不知道丢了哪些事件。

### 一个 step 的过程：每个阶段之间都可以干预

在 dsh 里，一个 step（一次模型请求加它的工具执行）不是简单地循环，而是分成明确的阶段，**每个阶段之间都留了可以插入干预的位置**：

```text
loop 开始
  → 领取 inbox（见下节）：全部 next-step 消息 + 一条 next-loop 消息
  → pre-step 阶段（hook 可以否决整个 step，被否决不消耗次数）
  → 组装系统提示词
  → 发出请求
  → 流式接收响应
  → 执行工具（pre-hook 按顺序 → 并发执行 → post-hook 按顺序）
  → step 结束
  → 如果 inbox 已空且模型想停止：loop-stopping 检查点（最后一个决定"是否真的停止"的位置）
```

和 Codex、Claude Code 在循环代码里用 if 判断不同，dsh 把这些判断点全部明确成阶段之间的位置——想干预的人把 hook 挂在某个阶段上，循环本身的代码不会因为这些判断而膨胀。

### inbox：带持久化的双队列

支撑上面这个流程的是一套叫 inbox 的机制：两条有序队列，加一个发送方法：

```text
send(message, target, wakeup)
  target ∈ { next-step, next-loop }     // 发给下一轮，或发给下一步
  wakeup ∈ { true, false }              // false 表示只入队、不唤醒循环
```

队列内容每次变化都会记录为持久事件——**重放会话时，队列的状态可以一并恢复**，中途崩溃不会丢消息。取消操作也区分两种情况：cancel(cause, { keepInbox }) 里 keepInbox 为 true 表示只取消当前执行、保留队列，为 false 表示连队列一起清掉。

## 6 总结：四个问题，三家各自怎么答

回到 §1 提出的四个问题，把三家的答案放在一起看：

**忙时输入**。Codex：统一队列，下一轮开头合并，并且前两轮不合并、压缩后不立即合并。Claude Code：本轮不打断，消息排到本轮结束再处理，需要打断时用独立的 interrupt。dsh：两条队列，在 loop 或 step 的边界领取，且队列变化持久保存。

→ **对我们的设计**（见 02-loop 的排队节）：我们采用 dsh 的双队列结构（steer / followUp）。可以吸收的两个细节：Codex 的两处延迟合并（第一轮前、压缩后），以及 dsh 的持久化（入队也记成事件，重放不丢）。

**工具并发**。Codex：每个调用单独起任务，用读写锁控制。Claude Code：把连续且安全的调用并成批，读批并行、写批串行。我们现在的做法（只读工具并行、写工具串行，上限 8）更接近 Claude Code。Codex 的锁方案提示我们：调用数量很大时，用锁会更简单。

**错误恢复**。Codex：错误作为事件记录，本轮正常结束。Claude Code：可恢复的错误先按住，内部尝试恢复（提高输出上限、注入续写提示），用户无感。我们现在采用 Codex 的做法（错误作为事件 + 网络层重试），对一个单人的项目这是合适的选择；Claude Code 的恢复机制只对输出超长这个高频场景有明显收益，可以列为以后的增强项。

**谁能叫停**。三家表面都是"模型不再要工具就结束"，实际各有调整：Codex 加了"还有排队消息就继续"；Claude Code 允许 hook 拦下模型的停止请求；dsh 在 loop 收尾前设了一个可以决定"是否真的停止"的检查点。→ 我们计划做的 continue-site 枚举，应该给这几种"调整叫停权"的情况留出位置。

两条对我们设计有直接影响的调查结论：Claude Code 没有 mid-loop steer（02 文档里的勘误已改）；Codex 的两处延迟合并是否吸收，待确认。

## 附：本调查未详细展开的参照

除这三家外，调查还看过 badlogic 的 Pi（agent-loop.ts 只有 796 行，循环本身无状态，通过回调接收输入，"循环不拥有队列"这个观点出自它）和 Nous 的 hermes-agent（有预算控制、按错误类型切换服务商，但代码结构是反面教材）。它们的具体设计已经吸收到上面各节相关的讨论里；需要完整了解的话，参考 [../notes-pi-agent.md](../notes-pi-agent.md) 或查看本文历史版本。
