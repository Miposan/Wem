# Wem是一个什么样的产品？

Wem是一个注重于与AI一起工作、学习、记录的应用软件。其特性在于：

1. 一个高性能、可配置的Coding Agent，可以随时与你一起解决问题。
2. 吸取富文本、markdown特点的wemd文档，目标是带来轻松、丰富的文档编辑写作体验，并提供深度的人与Agent协作的文档编辑。
3. 一个可供插件扩展的高性能桌面端工作台。
4. 一致的、高性能的体验。

# Wem 的整体架构

## 一、内核与界面分离

最核心的决定是把执行的和呈现的分开。

```mermaid
flowchart TB
    tui["终端界面<br/>wem-tui"]
    web["桌面端<br/>wem-web"]
    vsc["VSCode 插件<br/>wem-vscode"]
    daemon["内核<br/>会话、模型接入、工具、知识库"]
    tui -- WebSocket --> daemon
    web -- WebSocket --> daemon
    vsc -- WebSocket --> daemon
```

内核保管多端共享的事实：会话、知识库、agent 的执行。只有这一份，所以它常驻。

三个界面只管自己这一端：布局、主题、快捷键、选文件、系统通知、读编辑器选区。界面状态自己存。

界面和内核之间是一条 WebSocket，JSON-RPC 一问一答；内核有事主动推通知，比如流式文字、一轮结束、文档被改。

内核由界面拉起：敲 `wem` 时先看它在不在，不在就启动。没有界面连着、也没有在干的活，内核十秒后自己退出。

`wem daemon` 只跑内核。`wem run` 不开界面，跑一条指令，结果打到屏幕上，退出码说明成败。`wem paths` 打印数据放在哪。

## 二、代码分成七块，依赖只朝一个方向

内核、协议和终端界面的代码分成七个 crate。依赖只有一个方向：下层不知道上层。

```mermaid
flowchart TB
    wem["wem<br/>可执行文件"] --> tui["wem-tui<br/>终端界面"]
    wem --> daemon["wem-daemon<br/>内核"]
    daemon --> agent["wem-agent<br/>会话、循环、工具、模型接入"]
    daemon --> knowledge["wem-knowledge<br/>文档包、索引、空间"]
    agent --> db["wem-db<br/>SQLite 连接"]
    knowledge --> db
    agent --> protocol["wem-protocol<br/>共用的类型、方法名、通知名"]
    knowledge --> protocol
    daemon --> protocol
    tui --> protocol
    wem --> protocol
```

| crate | 里面是什么 | 为什么单独成一块 |
|---|---|---|
| `wem-protocol` | 界面和内核共用的类型、方法名、通知名 | 它是两边的契约，在最底下，不能带着任何一边的实现 |
| `wem-db` | SQLite 的连接和公共设置 | 会话库和知识库的索引库都要它，不在两边各写一份 |
| `wem-agent` | 会话、循环、上下文、工具、模型接入、权限、钩子、后台任务，以及会话库的表 | 内核里最大的一块，自成体系 |
| `wem-knowledge` | 文档包的格式、索引、空间、块操作 | 知识库是另一条能力，不依赖 agent |
| `wem-daemon` | 把上面各部分装配起来，对外开 WebSocket 和 HTTP。配置和热重载也在这里 | 它认识所有人，别人不认识它 |
| `wem-tui` | 终端界面 | 界面只依赖契约。测试时借 agent 在内存里起一个内核 |
| `wem` | 可执行文件 | 只做启动、初始化和命令分发 |

在下层的文件里搜上层类型名，搜到就是越界。

`wem-agent` 和 `wem-knowledge` 之间现在没有边，它们在内核里才见面。以后 agent 要读写文档，由知识库来实现 agent 的工具接口。方向是知识库指向 agent，不反过来。

两个前端的类型不是手写的。`wem-rs/scripts` 里的脚本从协议生成 TypeScript，分别放进两个前端的生成目录。另一个脚本检查生成的类型有没有落后于协议。

## 三、一句话从界面到模型再回来

1. 你在终端里输入一句话，按下回车。终端界面通过 WebSocket 发出一个请求。
2. 内核按方法名把请求交给对应的那一组处理。会话类的交给 agent，文档类的交给知识库，配置类的交给配置。
3. agent 的会话管理器找到这个会话。它不在内存里，就从数据库里装配出来。然后把这句话投给主 agent。主 agent 正忙，这句话先排进队列。
4. 主 agent 起一轮。每一步先向上下文管理器要这一步的输入，再通过模型接入发给服务商，结果边到边往回传。
5. 模型要调工具。调用先过权限和钩子，再执行，结果写回这段对话的历史。
6. 这一轮里发生的每件事都是一条事件：多了一段文字，一个工具开始或结束，一轮落定。事件按顺序写进这个 agent 自己的事件流。
7. 内核把事件流转成通知，推给订阅了这个 agent 的每一条连接。三个界面各自把它画出来。
8. 对话的内容落进会话库。消息一条，压缩和回退的边界一条。

第 3 步到第 5 步里面的细节，成员、执行体、循环、上下文怎么压缩，在「agent 的框架」里。

## 四、事实放在哪

每一样事实只有一个家。别处要用就向它要，不另存一份。

| 事实 | 放在哪 | 谁写 |
|---|---|---|
| 会话：消息、压缩和回退的边界、排队的输入、有哪些会话 | 数据目录里一个 SQLite 库 | 只有内核 |
| 知识库的文档 | 你打开的那个文件夹，一篇一个文件 | 内核写。你用别的工具改，它跟着变 |
| 知识库的索引 | 每个空间自己的 `.wem` 目录 | 只有内核。删了能重建 |
| 打开过哪些空间 | 数据目录 | 只有内核 |
| 配置 | 数据目录里的 `wem.json` 和 `settings.json` | 配置界面写，你手改也行，存盘后自动生效 |
| 权限规则 | `permissions.json` | 审批时选了「以后都允许」，写进去 |
| 界面自己的状态 | 各界面自己的一份 | 各界面 |
| 日志、附件、快照、本地模型 | 数据目录里各自的文件夹 | 内核 |

数据目录只有一个。正式安装在用户目录下的 `.wem`，开发构建在项目目录下的 `.wem_develop`，两者互不干扰。`wem paths` 把它打印出来。

## 五、仓库的目录

仓库里进版本库的是四样东西：内核、协议和两个界面，插件的样例，这套文档。

```
Wem/
├── wem-rs/          内核、协议、终端界面，一个 Rust 工作区
│   ├── crates/       七个 crate，见第二节
│   └── scripts/      从协议生成两个前端的类型，并检查有没有过期
├── wem-web/          桌面端
├── wem-vscode/       VSCode 插件
├── plugins/          插件的样例，每个子目录一个插件
├── docs/            这套文档
└── README.md        仓库的入口
```

### 内核的内部

每个 crate 里面再按概念分目录。一个目录回答一个问题。

```
wem-rs/crates/wem-agent/src/
├── agent/            agent 本身
│   ├── sessions/     会话：成员、消息账本、回退、派发子 agent
│   ├── runtime/      执行体和循环，工具在这里执行
│   ├── context/      这一步发给模型什么：组装、压缩、计量
│   ├── tools/        工具：读写文件、执行命令、派子 agent
│   ├── provider/     模型接入：三家协议各一个翻译器
│   ├── permission/   权限引擎
│   ├── tasks/        后台任务和它们的通知
│   └── shell/        起进程、执行命令的那一层
├── repo/             会话库的表和读写
├── audio/            语音输入
├── util/             文本、时间这两样谁都要用的小函数
└── project.rs        当前项目是哪个：项目根、名字、git 状态
```

```
wem-rs/crates/wem-knowledge/src/
├── wemd/             文档包的格式：块树、清单、资源、压缩外壳、读写
├── index/            索引：五张表、按篇替换、查询
├── space.rs          空间：打开一个文件夹、扫描、存盘
├── ops.rs、rules.rs  块的四个操作，和每种类型的规则
├── naming.rs         文件名和文件夹的规则
└── migrate.rs        把旧库里的文档导出成包
```

```
wem-rs/crates/wem-daemon/src/
├── server.rs         对外的地址：WebSocket，取资源的 HTTP
├── ws/               请求的分发，会话、语音、知识库各一组；通知的转发
├── knowledge.rs      打开着的空间，和空间文件夹的监听
├── init.rs、state.rs  启动时把各部分装配起来
├── config_file.rs、config_watcher.rs、settings.rs   配置、热重载、设置
└── process_lifetime.rs   内核退出时，把它拉起的子进程一起收走
```

```
wem-rs/crates/wem-tui/src/
├── run.rs            事件循环：按键、计时、画一帧
├── app/              状态和按键：对话、输入框、各类浮层
├── ui/               画界面：对话区、Markdown、头部、输入框
├── ws_client.rs      连内核
├── daemon_api.rs     内核接口在终端这一侧的形状，测试时换成内存里的内核
├── ide_context.rs    向外面开着的编辑器要当前的文件和选区
├── commands.rs       斜杠命令
└── terminal.rs       进入和退出时，终端模式的启用与恢复
```

### 两个前端

```
wem-web/src/
├── main/             Electron 的主进程：起内核、开窗口、装插件
├── preload/          主进程交给界面用的几个入口
└── renderer/src/     界面
    ├── api/          连内核。generated 里是协议生成的类型
    ├── components/   对话、文档编辑器、文件查看、布局、设置
    ├── stores/       界面自己的状态
    └── plugins/      加载和运行插件
wem-web/e2e/          自测台：起一个隔离的内核，用浏览器驱动界面
```

```
wem-vscode/src/
├── extension.ts      插件入口。daemon.ts 起内核，rpc.ts 连内核
├── editor/           读编辑器里打开的文件和选区
├── host/             面板的壳：哪些话能在面板和内核之间传，设置页
└── webview-ui/       面板里的网页：对话面板、上下文面板、设置页
```

### 插件和文档

```
plugins/
├── hello-world/      最小的样例，只验证加载这一条路
└── meeting-notes/    带页面、自己存数据的样例
```

`docs/` 按专题分了十五个目录，`README.md` 是索引和阅读顺序，`写作原则.md` 是写这些文档要守的规矩。

回到开头的四条。前三条在代码里各有一块：Coding Agent 是 wem-agent，wemd 文档是 wem-knowledge，桌面工作台是三个界面加上插件。第四条是这条路上每一环都要守的。你敲的那一下回车，从终端界面出发，经过协议到内核，由 agent 跑完一轮，事件原路回来，三个界面同时看到，内容落在会话库里。目录是照着这条路摆的：契约在最底下，两块能力并排，内核在上面装配，三个界面各在一处。
