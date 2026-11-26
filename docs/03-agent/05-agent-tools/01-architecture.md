# Agent 工具系统

用户说「修掉这个编译错误，确认测试能过」。模型接着读源码、改文件、跑测试；测试跑得久就转后台；需要查外部 issue 时用 MCP 工具；旧对话里的约束离开上下文之后靠检索找回。这些动作最后都变成模型发出的工具调用：名称加参数，仅此而已。

工具系统负责：

1. 负责工具的注册与归组。工具来自内置和 MCP server 两处，它们进同一个工具池，按来源标明归属，可选能力单独标出来。
2. 负责记录工具状态，并据此给出当前这一步的可用工具面。
3. 负责向模型提供能力查询。模型没有界面，只能靠 `source_list` 与 `source_get` 看清有哪些工具、哪些当前不可用、缺什么配置。
4. 负责解析参数并校验。不合规的当场纠正，纠正不了就退回模型，不让坏参数进执行链。
5. 负责判定这次调用是否安全。从调用里取出路径、命令这些事实，交给权限引擎判放行、询问还是拒绝；执行之后复查输出。
6. 负责执行工具，并把结果交回模型。结果超限就截断，完整正文落盘，留一个引用给模型按需读取。
7. 负责管理调用结束后还在运行的东西。命令转后台后登记进任务表，提供查询、输出与停止三个入口。

```mermaid
flowchart TB
    model["模型"] -->|"operation"| toolset["AgentToolSet<br/>当前 Step 的工具面"]
    registry["ToolRegistry<br/>工具池，按来源归组"] --> toolset
    toolset --> executor["tool_executor<br/>校验、权限、调度、执行"]
    executor --> result["ToolResult"]
    executor --> tasks["TaskRegistry"]
    registry --> catalog["source_list / source_get"]
    catalog --> model
```

## 一、场景与应答

系统要应付的事分六组。每条先写具体场景，再写系统怎么应答。

### 调用

- 工具名写错。模型凭记忆写了 `file_read`，规范名是 `read_file`；或者把参数写进了名字，写成 `read_file path=a.txt`
  - 应答：先查别名表，把旧名和别家写法归一成规范名，能归一的就照常执行。归一后仍不在当前工具集里，就不执行，结果列出当前可用的工具；名字与某个可用工具用词相同，或编辑距离不超过 3，再补一句改用建议。
- 参数不合规。模型把超长输出截断成半个 JSON，或者写了单数的 `path`
  - 应答：参数串先做容错解析，双编码、尾部脏数据、空参都能修，修过会在结果末尾留一句说明。解析不了就退回模型，提示参数无效、疑似输出被截断，并附这个工具的用法。解析成功后归一参数形状，单数 `path` 并进 `files`，再跑工具自己的参数校验，不过同样退回并附用法。
- 一批调用里有的能并发、有的不能。一次发五个调用，三个读文件、两个跑命令
  - 应答：按模型给出的顺序推进。连续几个都声明可并发的并成一批同时执行，一批最多 8 个；其余的单独按序执行。结果按模型给出的原始顺序回。
- 工具连续失败。编译不过，模型每一步发的工具调用都失败
  - 应答：失败不自动重试，结果原样回给模型，命令类带退出码和 stderr 尾部。整批全部失败的步骤连续到 4 步，这一轮停下：失败结果先落库，再告知模型「已停止：连续 4 步工具调用全部失败」。
- 调了不在当前工具集里的工具。子 agent 调 `spawn_agent`，或者调一个没启用的来源下的工具
  - 应答：调用不执行，结果说明这个工具对当前 agent 不可用，并列出当前可用的工具。

### 来源

- 连接断了之后调用。MCP server 在运行期断了线
  - 应答：调用时发现没连接就重连。重连期间持锁，同时到达的调用排队等同一个结果，不会各建一条连接。传输层失败先重连一次再试；工具自己返回的执行错误不算连接问题，不重连。
- server 的工具清单变了。server 上线了一个新工具
  - 应答：server 推来 `tools/list_changed`，注册表把这个 server 的整组工具原子替换，`generation` 加一。正在执行的 Step 继续用它开工时的工具集，下一个 Step 才看到新清单。
- 两个来源有同名工具。两个 MCP server 都提供 `search`
  - 应答：安装被拒，错误指名 server、工具名和冲突的另一个来源。先装的保留。
- 配置里增删了 server，或改了某个 server 的配置
  - 应答：配置落盘后 daemon 重新对齐连接。新加的 server 连上并装进工具池，删掉的断开、整组工具移出，配置变了的按新配置重连，没变的连接不动。单个连不上只跳过它自己，记一条警告。
- 模型给子 agent 的白名单里写了旧名。`spawn_agent` 的 `tools` 参数里写的是 `file_read`，而规范名是 `read_file`
  - 应答：白名单与工具集求交之前先过别名表，`file_read` 落回 `read_file`。归一后仍不认识的名字被剔除，不报错。

### 任务

- 命令在前台等待期内结束。`cargo check` 跑了四秒，等待期五秒
  - 应答：前台拿到完整结果，任务登记行撤掉，不留任务。
- 等待期结束命令还没完。`cargo build` 跑了五秒还没结束
  - 应答：同一个任务转成后台，前台收到下面这段，其中的任务 id 是示意：

    ```text
    Still running after 5s; moved to background task bg-a1b2. You can end your turn (the completion notice will wake you) or continue other work in parallel. (task_terminate can stop it if needed.)
    ```

- 模型一开始就知道要跑很久。要起一个开发服务器
  - 应答：调用时带 `run_in_background: true`，不等前台等待期，直接返回带任务 id 的结果。`report_every_secs` 设了就按这个间隔推进度并唤醒模型，不设就不推。
- 想知道任务跑到哪了
  - 应答：`task_output` 先回一段状态头，写明任务 id、状态、已运行多久、最后输出在多久之前，再回输出尾部。运行中的任务十秒内重复查看会被拒绝，并告诉模型还要等几秒；已结束的任务随时可读。
- 任务结束了
  - 应答：完成和失败各发一条通知，通知会唤醒模型。被停止的任务不发通知。通知文本：

    ```text
    Background task completed (exit 0): cargo test

    Output tail:
    …
    ```

    ```text
    Background task failed: cargo build

    Reason:
    …
    ```

- 长时间没有新输出
  - 应答：满 30 分钟没有任何通知送达，提醒模型一次，附已运行时长和最后几行输出。提醒不终止任务，停不停由模型决定；继续静默，下一个 30 分钟再提醒。
- 任务卡住，或者不需要了
  - 应答：`task_terminate` 请求停止，回「任务 bg-a1b2 已请求停止。」；任务已经结束则回「任务 bg-a1b2 已结束。」。停止后任务落成 `Cancelled`。
- daemon 崩溃后重启
  - 应答：持久登记里还在运行的任务恢复成失败，原因标明 daemon 中断。输出文件原样保留，可以读。不自动续跑。

### 权限

- 危险命令。`rm -rf`、`git push --force`
  - 应答：执行前从调用里取出路径和命令，连同外部来源给的风险提示一起交给权限引擎。命中危险模式就拒绝或转成一次审批，拒绝的结果写明是哪个工具被拒。
- hook 要拦，或者要问用户
  - 应答：PreToolUse hook 说阻止，这次调用不执行，结果写明被 hook 阻止和原因。hook 说要问用户，转成一次真实审批，与权限引擎的询问走同一条通道；引擎已经在问时保留引擎那份理由，不叠第二问。
- hook 挂了或者超时
  - 应答：PreToolUse 是把关点，hook 执行失败或超时都按拒绝处理。其他事件的 hook 失败只记日志。
- 没人审批
  - 应答：审批等待有超时。超时、取消或通道关闭都按拒绝。
- 用户选了「始终允许」
  - 应答：规则写进权限引擎，下一步生效。

### 结果

- 单条结果太大。一条 60KB 的输出
  - 应答：完整正文写进会话数据目录，生成 `ToolArtifactRef`。正文缩成最多 8,000 字符的预览，在窗口后半段的最后一个换行处收尾。
- 一批结果总量超预算
  - 应答：超出当前剩余额度的结果，完整正文落盘或缩短已有预览，artifact 引用不变。
- 模型窗口很小
  - 应答：Composer 按模型窗口再收紧一次工具结果，只改模型可见的副本，artifact 路径保留。
- 落盘失败。磁盘满了，或者没有写权限
  - 应答：保留完整正文、放弃 artifact，这次调用仍算成功。
- 读落盘文件又产生落盘文件
  - 应答：`read_file` 不落盘，读到的内容按预算截断或直接进上下文。

### 演进

- 新增一类来源。接一个新的外部工具协议
  - 应答：像 MCP 这样写一个管连接的管理器，把工具整组装进 `ToolRegistry`，执行链不动。
- 新增一个工具
  - 应答：注册一个条目。声明、目录、权限、执行链自动接上。

## 二、分类与生命周期归属

判据一条：一样东西的状态活多久。活多久决定谁持有它，谁持有决定重启后怎么办。

| 种类 | 例子 | 状态活多久 | 谁持有 | 重启后 |
| --- | --- | --- | --- | --- |
| 无状态工具 | `read_file`、`grep`、前台 `shell_exec` | 一次调用 | 执行链 | 不用处理 |
| 依赖配置或连接的工具 | `web_search`（key）、MCP 工具（连接） | 跨调用 | key 在配置里，连接在 `McpManager` | 配置还在就可用；连接按需重连 |
| 任务 | 转后台的 `shell_exec` | 跨调用，可跨重启 | `TaskRegistry` | 运行中的标成被中断 |
| 外部来源 | MCP server | 随安装 | `McpManager`（配置加连接） | 按配置重装 |
| 协议操作 | `spawn_agent`、`send_to_main` | 运行时 | 各自的域 | 注入即有 |

三条分界线。

无状态工具与任务的界线在调用结束后还有没有东西活着。同一个 `shell_exec`，前台跑完是无状态，转后台就是任务。

依赖配置或连接的工具不另立实体。`web_search` 的 key 是配置，没配就不注册这个工具，配上就注册。MCP 的连接是真资源，归管连接的 `McpManager`，注册表只记有哪些工具。

任务与外部来源的界线在活的东西是一次调用的产物，还是一组工具的出身。后台命令是产物，进任务表；server 是出身，进来源管理。

协议操作不是能力，是控制面。它由域注入，由域决定给谁，工具系统只让它以工具调用的形式出现。

## 三、持久化与装卸

### 什么会留下来

| 层 | 内容 | 存在哪 | 重启后 |
| --- | --- | --- | --- |
| 声明 | 有哪些工具、什么规格 | 不存 | 按来源和配置重装 |
| 配置 | key、启用项 | `wem.json`、`agents.config` | 原样 |
| 运行态 | MCP 连接、任务进程与输出缓冲 | 不存 | 连接按需重连；进程随 daemon 结束 |
| 任务登记 | 后台任务的状态与输出文件 | `background_tasks` | 运行中的标成被中断 |

声明和配置是事实，其余都能重建。工具白名单只存在于运行时，不落盘。它曾经被存进会话配置，工具改名之后，老会话派出的子 agent 因为名单里是旧名而拿不到读文件工具。

### 外部来源的安装

外部工具来源只有 MCP 一种：stdio 子进程，或者 Streamable HTTP 加 `tools/list`。工具不靠进程内插件加载——Rust 没有稳定 ABI，另立一套插件协议只会把同一件事说两遍。

外部来源由管理器安装。MCP 的管理器是 `McpManager`，它让已连接的 server 集合与配置对齐，daemon 启动和配置热重载调的是同一个入口：

```rust
pub async fn sync(
    &self,
    desired: &[McpServerConfig],
    registry: &ToolRegistry,
) -> Vec<(String, String)>;
```

对齐按配置逐项决定。配置里删掉的 server 断开，整组工具移出注册表；配置变了的先断开，再按新配置重连；新加的连上后装进注册表；没变的连接不动。方案由「现在连着哪些」和「配置要哪些」两个事实算出来。单个 server 连不上只跳过它自己，原因返回给调用方。

对齐结果同时交进注册表的来源级失败清单（每个来源一条最近原因）：连上的清掉原因，连不上的记下原因，配置里删掉的从清单里去掉。连不上的 server 没进已连接清单，所以每次对齐都会重试一次，原因随最新一次结果刷新。清单不参与工具面计算——不改来源归组、不递增 generation——只让目录说得出「这个源为什么不可用」：模型没有界面，看不到 daemon 日志。

配置改动引起的对齐在后台跑：保存配置与配置文件热重载只把最新的期望配置投给 daemon 的对齐循环（`mcp_align` 的 `McpAligner`）就返回，不等连接握手和工具发现。同一时刻至多一路对齐在跑，跑的过程中又有新配置，就等这一轮结束后用最新那份再对齐一次，中间的版本丢弃。连不上的原因过后照样从上面那份来源级失败清单读出（`source_get` 与 `agent.mcp.status`）。

装之前校验三件事：每个工具的规格完整，同一个 server 内不重名，不与别的来源重名。任何一件不过，整组拒装。同名 server 的旧集合先移除再写入，一次替换完成。

`McpManager` 只管连接和安装。校验、权限、执行、hook、结果处理和任务登记都走统一执行链；它靠 `ToolRegistry` 内部的锁换掉一个 server 的整组条目，不重建整张表。

装什么由 server 在握手结果里声明的能力面决定。`tools` 一直都在；`resources` 与 `prompts` 声明了才装对应的工具——列资源、读资源、列提示、取提示各一个，命名与远端工具同一套（`mcp__{server}__list_resources` 等）。没声明的面不装空工具：模型手里的每个工具都得是能用的。

四种清单方法（`tools/list`、`resources/list`、`resources/templates/list`、`prompts/list`）自己跟着 `nextCursor` 翻页，页数有上界（100 页）。上界防的是对端一直回 cursor：cursor 是它给的，它不给「到头」的信号时，客户端逐个跟下去就没有尽头，而对齐正被 daemon 启动与设置页保存等着。

每个 server 一份连接状态。运行期三个面的清单变化（`tools`、`resources`、`prompts` 的 `list_changed`）走同一条路：按 server 整组重发现、整组替换——重发现一次就把三面都读全，分不出谁变的不影响结果。卸掉一个 server 时它的句柄会被标记退役，旧工具快照里的迟到调用不会再把它重连起来。

## 四、前台转后台与多任务管理

### 两个入口

同一个任务表，两个入口，区别只在模型怎么表达「我要它跑很久」。

模型一开始就知道要跑很久，调用时带上 `run_in_background`：

```json
{
  "name": "shell_exec",
  "arguments": {
    "command": "cargo build --release",
    "run_in_background": true,
    "report_every_secs": 60
  }
}
```

调用立即返回带任务 id 的结果，不等命令结束。`report_every_secs` 不设就完全不推，只在终态和静默提醒时联系模型。

模型没预料到会久，按普通调用发，最多等 `timeout_secs`（默认 5 秒）。等待期内跑完，前台拿完整结果。等待期到了还没完，系统自动把同一个任务转成后台，前台收到「Still running after 5s; moved to background task …」，之后由任务发完成通知。

### 交接只有一方拿到结果

前台等待和转后台互斥。等待期内进程退出，前台完成优先，直接返回完整结果，任务登记行撤掉。等待期到了进程还在，转后台优先，前台拿到带任务 id 的结果，之后由任务发完成通知。

两边都拿到或两边都拿不到都是 bug。这条规则来自一次实拍的事故：转后台的命令跑完了，模型却一直没收到通知。

### 转后台之后

模型拿到任务 id 后有三个动作。

`task_list` 每个任务回一行，写明类型、id、状态、开始时间和命令摘要。状态是 `running`、`done (exit 0)`、失败原因或 `cancelled`。没有任务时回「No long-running tasks.」。

`task_output` 回一段状态头和输出尾部，一次可以读 1 到 5 个任务，单个任务的失败只影响自己那段。

`task_terminate` 回「任务 bg-a1b2 已请求停止。」或「任务 bg-a1b2 已结束。」。

### 规则

任务互相独立。它们并发跑，互不阻塞。agent 不调度任务，只看状态、读输出、按需停止。

不阻塞等待。`sleep` 一类纯等待命令直接拒绝，理由写在结果里：后台任务完成会自己通知，要等就结束本轮。

参数不可改。任务登记后参数不变，要改就停掉重建。

不自动接续。任务结束只发通知，下一步做什么由模型决定，任务之间不链式触发。

### 归属

任务行记创建它的 agent。子 agent 只看得到自己的任务，主 agent 看得到全会话的。完成通知回到发起任务的那个 agent。

### 状态机

```mermaid
stateDiagram-v2
    [*] --> Running: 创建或转后台
    Running --> Done: 进程退出，带退出码
    Running --> Failed: 启动或等待失败、输出落盘失败、daemon 中断
    Running --> Cancelled: task_terminate 或会话销毁
```

退出码不是 0 也是 `Done`，退出码记在状态里。`Failed` 只表示命令没跑成，或者结果没保住。终态落定后，迟到的回调不改写。

### 实现要点

任务带归属域，今天是 Shell 一种；`Source` 留给将来由某个来源托管的长任务，目前没有生产者。形态名是单独的字符串，加一种对象不用改枚举。

后台命令的完整输出持续写 `bg-<id>.txt`，stdout 与 stderr 由任务自己的异步输出状态串行追加。等待写盘时通过异步锁对管道施加背压，不占 tokio worker。内存侧每个流只保留最后 2 MiB 和丢弃字节数。写文件失败会把任务落成失败，原因标输出落盘失败，不会一边丢结果一边报完成。

登记行不带进度，需要进度的对象经各自的输出源表达：

```rust
pub trait TaskOutputSource: Send + Sync {
    async fn read(&self, offset: Option<usize>) -> Option<String>;

    /// 最后一次产出时刻：区分「刚启动还没输出」与「已经静默十分钟」
    async fn last_output_at(&self) -> Option<std::time::SystemTime> { None }
}

pub trait TaskStop: Send + Sync {
    async fn stop(&self) -> bool;
}
```

`task_list` 只列仍在运行的任务。终态行留在表里，`task_output` 用完成通知里的 id 继续读，超过 20 条时淘汰最旧的。

子 agent 不在这个域里。`task_list`、`task_output`、`task_terminate` 只服务后台命令。子 agent 的发现、续聊、释放分别走 `agent_list`、`send_to_sub_agent`、`release_agent`，结果由 `send_to_main` 交回。界面上的执行单元条把两类对象显示在一起，那是呈现层，不是控制面。

## 五、契约与规则

系统里有四个对象。来源拥有一组条目，一次调用选中一个条目，可能留下一个任务。

三个契约管住扩展方式。

`ToolEntry` 管登记，一个条目说明这个动作是什么、归谁、怎么执行：

```rust
pub struct ToolEntry {
    pub source: Option<SourceId>, // 归属来源；运行时注入的协议操作为 None
    pub handler: ToolHandler,      // Plain / Fs / Shell
    pub origin: ToolOrigin,
    pub provider_verdict: Option<ToolVerdict>, // 外部来源给的静态风险提示
    pub spec: ToolSpec,
}
```

`TaskOutputSource` 与 `TaskStop` 管任务，见上一节。`AgentToolSet::resolve` 管可见性，见下文。

### 规格

每个 operation 注册时生成一份 `ToolSpec`：

```rust
pub struct ToolSpec {
    pub name: String,
    pub overview: String,
    pub description: String,
    pub input_schema: serde_json::Value,
    pub usage: String,
}
```

`name` 是调用键和权限匹配键。`overview` 是目录里的一句话说明。`description` 给模型请求。`input_schema` 是参数结构。`usage` 进系统提示的使用指南。发给模型的声明只取名称、描述、参数结构三样。`overview` 取 `description` 的第一句，目录里的一句话与模型看到的描述不会各写一份。

工具实现 `Tool` trait：

```rust
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn input_schema(&self) -> serde_json::Value;
    fn prompt(&self) -> &str { "" }
    fn spec(&self) -> ToolSpec { … } // 默认由 name、description、input_schema、prompt 拼出
    fn summary(&self, args: &serde_json::Value, result: &ToolResult) -> String;
    fn is_concurrency_safe(&self, args: &serde_json::Value) -> bool { false }
    fn result_spillable(&self) -> bool { true }
    fn validate_input(&self, args: &serde_json::Value) -> Result<(), String> { Ok(()) }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult;
}
```

默认策略保守：默认不并发，文字结果超过窗口的 5%（下限 2 万字符）就落盘，参数没有额外语义校验。阈值随窗口推导而不写死——同一个固定值在小窗口上一条结果就吃掉半壁，在大窗口上又太松。`read_file` 关掉落盘，避免读一个落盘文件又生成新的落盘文件。

### 一次调用

```mermaid
sequenceDiagram
    participant M as 模型
    participant L as AgentLoop
    participant P as PermissionEngine
    participant H as PreToolUse hook
    participant T as Tool
    participant R as TaskRegistry

    M->>L: tool_call
    L->>L: 解析参数、归一形状、参数校验
    L->>P: 路径与命令事实
    P-->>L: Allow / Ask / Deny
    L->>H: 工具与参数
    H-->>L: Pass / Ask / Block
    L->>T: 按能否并发调度后执行
    T-->>L: ToolResult
    T->>R: 长任务登记
    L-->>M: tool_result
```

能不能跑只有一个判定点，在调度阶段。权限引擎先判，hook 的结论与它合成一条。直接放行和审批后放行两条执行路径都经过这一点。引擎已经拒绝的调用不再跑 hook：hook 只能收紧，收不动一个拒绝。权限判定留痕，放行记 debug，拒绝和询问记 info。

Shell 的模型面只解析一种形态：跑一条新命令。解释器启动、权限事实、前台与后台的编排都在 `agent::shell` 域内完成。待执行的命令作为命令事实交给权限引擎，危险命令在启动前就判掉。

### 可见性

`AgentToolSet::resolve`（`layer/tool_surface.rs`）在 Step 组装开始时解析一次，之后模型声明和工具执行都用这份快照。解析顺序：

1. 白名单先过别名表归一。
2. 协议工具保留，白名单裁不掉。
3. 主 agent 跟着工具池走，只去掉该角色排除的项。子 agent 只留白名单里的工具，再去掉该角色排除的项。
4. 有来源的条目里，核心来源直接入选。可选来源要被点名：启用项里有它，或者白名单点了它的某个 operation。
5. 可选来源按整组算 schema 开销。装得下就整组入选，装不下整组推迟，目录里仍然看得到。

`allowed_tools` 只对子 agent 起裁剪作用：父级给它哪几样，它就只该有哪几样。主 agent 一律跟着注册表走，内核新增、改名或删除工具，下一步自动生效。回传通道是例外：子 agent 拿不到 `send_to_main` 就交不回结果，所以协议工具不进白名单裁剪，由角色排除表单独管。

来源分核心与可选两层。文件、搜索、Shell、历史检索、任务、目录查询、用户交互和系统时间是核心来源，直接进声明面。Web、MCP 和其他非核心来源是可选来源：目录里始终可见，没被点名就不展开 schema。模型调用 `source_set_enabled` 之后，启用项写进 `agents.config`，下一个 Step 才进声明面。启用一个会超预算的来源会失败，要先禁用别的。


### 目录

目录回答「声明面之外还有什么」，单位是来源。两个只读动作都只列当前可发现的来源。

`source_list` 每个来源回一行：`id [状态; 披露] — 标题`，下面接说明行。状态是 `Ready` 或 `NeedsConfig`，披露是 `direct`、`enabled`、`deferred`、`opt-in` 之一。

`source_get` 回一个来源的状态行、说明和它的 operation 清单。查到不等于能执行：operation 仍要进入当前声明面，通过参数校验和权限引擎之后才能跑。

`web_search` 没有配置时不注册。目录给它所在的来源补一行占位 operation，状态算成待配置，提示只有一处。摘要里的条数与下面列出的 operation 同源。

连不上的外部来源（今天只有 MCP）也会出现在目录里：没有工具条目，所以 operation 清单为空，状态是 `NeedsConfig`，说明行就是最近一次的失败原因（如「缺环境变量 GITHUB_TOKEN」）。这类来源没有条目可依据，可见性上多认一条：安装方交代过没装成的来源也算「可发现」，否则目录查询会先把它滤掉。

### 结果成形

```mermaid
flowchart TB
    output["工具原始输出"] --> exempt{"工具允许落盘？"}
    exempt -- "否" --> batch
    exempt -- "是" --> single{"超过窗口的 5%（下限 2 万字符）？"}
    single -- "是" --> artifact["完整正文落盘<br/>生成 ToolArtifactRef"]
    artifact --> preview["正文缩为最多 8,000 字符预览"]
    preview --> batch{"同批可落盘结果总量<br/>超过预算？"}
    single -- "否" --> batch
    batch -- "超出当前剩余额度" --> spill["完整正文落盘<br/>或缩短已有预览"]
    batch -- "未超出 / 工具豁免" --> context
    spill --> context["Composer 按模型窗口<br/>再收紧一次"]
    context --> request["模型请求<br/>正文预览 + artifact 路径"]
```

落盘发生在 `PostToolUse` 之后，hook 追加的检查输出也属于完整结果。同一条结果可能先过单工具上限，再过整批预算。第二次收缩只缩短预览，不会覆盖 `ToolArtifactRef`。没有 artifact 的完整结果仍在 `AgentMessageLog` 里，可以用 `history_search` 找回。

artifact 保留到 Session 销毁，不在热路径上按数量淘汰，否则旧历史还引用路径时文件已经被删。

### 阈值

| 名称 | 取值 | 防什么 |
| --- | --- | --- |
| 工具名建议距离 | 3 | 建议离题。用词相同或距离不超过 3 才给 |
| 前台等待 | 默认 5 秒 | 每条命令都占住一步。`timeout_secs` 可改 |
| 工具并发 | 一批 8 个 | 一批打满机器 |
| 连续全失败 | 4 步 | 模型在同一个错误上打转。整批全失败才计数 |
| schema 预算 | 16,384 token | 可选来源的声明挤占窗口。0 表示不限 |
| 单结果落盘 | 窗口的 5%，下限 20,000 字符 | 一条结果吞掉窗口。工具可关闭落盘 |
| 预览长度 | 8,000 字符 | 预览本身变成大输出，或短到看不清要不要读全文 |
| 批结果预算 | 200,000 字符 | 一批结果超窗口。固定值，见差距 |
| 通知尾部 | 完成 2,000 字符，进度 1,200 字符 | 通知撑大上下文 |
| 静默提醒 | 30 分钟 | 任务挂住没人知道。只提醒，不终止 |
| 重复查看间隔 | 10 秒 | 模型对着运行中的任务刷屏。已结束的任务不限 |
| 终态保留 | 20 条 | 登记表无限增长。超出淘汰最旧的 |
| 输出内存 | 每个流 2 MiB | 长构建撑大内存。全文写文件 |

## 六、差距

前五节描述的是现在代码里的设计。下面几处是已知该改还没改的。

1. 调不在工具集里的工具，只回可用清单，不说明是被角色排除、来源没启用、超预算还是不在白名单里。协议工具、角色排除、核心来源三份名单都写死在 `layer/tool_surface.rs`，各域没法自己登记。
2. 目录能看到来源被推迟，但看不到单个 operation 为什么不可用，也没有「启用后可用」的标记。
3. 批结果预算是固定的 200,000 字符，不随模型窗口的剩余工作空间变化。
4. 执行链集中在一个文件里，参数校验、权限、hook、调度、落盘、登记挨着写，没有贯穿一次调用的上下文。
5. PreToolUse hook 想补充给模型的上下文没有回灌通道，目前只记日志。

## 附录：内置来源

| 来源 | operation |
| --- | --- |
| builtin:filesystem | `read_file`、`write_file`、`apply_patch` |
| builtin:search | `glob`、`grep` |
| builtin:shell | `shell_exec` |
| builtin:history | `history_search` |
| builtin:system | `current_time`、`timer` |
| builtin:interaction | `ask_user` |
| builtin:source-control | `source_list`、`source_get` |
| builtin:tasks | `task_list`、`task_output`、`task_terminate` |
| builtin:web | `web_fetch`；`web_search` 要有 Tavily 配置才注册（可选来源） |
| `mcp:<server>` | 该 server 安装的 MCP 工具（可选来源） |

`builtin:shell` 始终是一个来源。PowerShell、pwsh、cmd、sh、bash 是它内部可替换的 backend，不拆成多个来源；`shell_exec` 通过它执行。

知识库不注册 agent 工具。文档编辑由前端编辑器经 ws knowledge RPC 直连 daemon 存储完成，不经模型。

`history_search` 只查当前执行 Agent 的追加历史。模型给查询词、结果数和邻域条数；工具从 `ToolContext` 取当前 `session_id` 与 `agent_id`，经 `HistoryQuerySource` 拿到对应 `AgentMessageLog` 的检索结果。主 Agent 的运行身份是 `main`，查询源把它映射成存储键 `main-{session_id}`；子 Agent 直接用自己的 `agent_id`。主 Agent 与子 Agent 因此不会互相读到历史。
