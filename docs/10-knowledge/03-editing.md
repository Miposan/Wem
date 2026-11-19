# 编辑管道

人的一个按键、AI 的一次改写、历史的一次恢复、导入的一篇 markdown，最终都变成同一种东西进管道：一组原子操作。操作进来先校验，再执行，然后记撤销、发广播；任何一步失败，库、撤销栈和各客户端都必须停在同一个一致的状态上。这套流程只有一份，所有写路径都得从它过。

## 一、四个原子操作

```
Insert { block, parent_id, after }        // 定位插入；after=None 即追加到父的末尾
Update { doc_id, block_id, content?, block_type?, properties? }  // 非结构字段整体替换
Move   { doc_id, block_id, to_parent, after }   // 可跨父、跨文档
Delete { doc_id, block_id }               // 删除整棵子树
```

四个就够了，因为它们是「块树能发生什么变化」的完备分解：加节点、改节点、挪节点、删节点。编辑器里的缩进、反缩进、拆分、合并、类型转换，全是这四个的组合。这与思源相同：它的内核同样没有缩进/拆分/合并操作，由前端 wysiwyg 的 enter.ts / remove.ts / keydown.ts 组合出 insert/update/delete/move。

操作在协议里是 JSON（RPC 与广播共用同一形态），一个 Insert 的完整请求示例：

```json
{
  "op": "insert",
  "block": {
    "block_id": "b7c1e2f3-...",
    "block_type": "paragraph",
    "content": "回车之后",
    "properties": {}
  },
  "parent_id": null,
  "after": "b1a0c9d8-..."
}
```

## 二、组合：编辑器的动作怎么编译

管道收组合，不认识「回车」或「Tab」。编辑器把交互动作编译成操作序列，几个高频动作的编译结果（这些组合的正确性由编辑器负责，管道只保证每个事务原子）：

**回车拆分**（光标在段落 b1 的文字中间）：

```
ops: [
  Update { block_id: b1, content: "回车之前" },
  Insert { block: {type: paragraph, content: "回车之后"}, parent: b1的父, after: b1 },
]
```

在列表项末尾回车：新建 list_item（同父同级）而不是段落，编辑器看光标所在容器决定新块的类型。在空列表项上回车：退出列表（删该项 + 插段落），三个操作一个事务。

**退格合并**（光标在段落 b2 开头，把 b2 并入前一块 b1）：

```
ops: [
  Update { block_id: b1, content: b1内容 + b2内容 },
  Delete { block_id: b2 },
]
```

b2 是容器时（引用块开头退格）：取消容器，子块提升为 b2 父下的兄弟（每个子块一个 Move），再 Delete b2。

**Tab 缩进**（段落 b3 成为上一兄弟 li4 的子块）：

```
ops: [ Move { block_id: b3, to_parent: li4, after: li4的最后一个子块 } ]
```

b3 是第一个块或父是文档根时 Tab 无效（没有「上一兄弟」可依附），编辑器直接不编译出操作。

**Shift+Tab 反缩进**（li6 从 li4 下移出到父级）：Move 到 li4 之后。连锁提升（整棵子列表一起出层级）是一个 Move 作用在 list 块上，因为 Move 移的就是整棵子树。

**拖拽移动**：drop 点换算成（to_parent, after）一个 Move。拖进列表项 = to_parent 是那个 list_item；拖到两个块之间 = to_parent 是它们的父、after 是前一块。

**类型转换**（段落转标题）：叶子间直接 Update（block_type + properties 补 level）；叶子转容器是 Insert 容器 + Move 原块进容器；容器转叶子是子块逐个 Move 出来 + Delete 容器 + Insert 新叶子。

## 三、每个操作的执行语义

操作执行器是内核里的一个纯逻辑组件：输入（连接内事务的操作列表），输出（结果 + 逆操作列表 + 广播事件），失败即回滚。它不做 IO 等待、不持跨事务状态，因此撤销重放（把 undo_ops 再喂进来）天然成立。

**Insert**：

1. 校验 parent 存在、容器规则允许（块类型能做 parent 的子块）；
2. 校验 after 锚点存在且是 parent 的子块（after 和 parent 不一致就拒绝，否则定位有歧义）；
3. 算 position：after 给出时取 [after.key, 下一兄弟.key] 的中点；无 after 追加末尾；
4. 补默认值：时间戳（created = modified = now）、author（调用方传入）、缺省参数（heading 无 level 补 1）；
5. 写块行；
6. 维护派生行：文本类型进 FTS；content 里的 [[名字引用]] 解析进 refs；ref_id 进 asset_refs。

**Update**：

1. 读现块（不存在即失败）；
2. 可选字段逐个替换：content / block_type / properties，请求里没出现的字段不动（None = 不动，区别于空值）；
3. 改 block_type 时过容器校验的反向检查：新类型若是容器而原块有子块，允许（子块归它）；新类型若是叶子而原块有子块，拒绝（先挪走子块）；参数按转换矩阵迁移；
4. 写回，modified = now；
5. 派生行重算：FTS 行先删后插（类型或 content 变了）；引用差集；属性差集；ref_id 变了重挂 asset_refs。

**Move**：

1. 校验 to_parent 存在、容器规则允许；
2. 防环校验：to_parent 不在被移块的子树里（含自身），否则树成环，拒绝；
3. 算新 position（同父内移动 = [after, 下一兄弟] 中点；跨父 = 目标父下的定位）；
4. 改 parent_block_id + position；
5. 跨文档时：自己及全部后代的 doc_id 一次子树 UPDATE（递归 CTE 或应用层收集 ID 列表），维护两篇文档的 FTS 行归属（FTS 行带 doc_id 列）；
6. 大纲无感：标题级别没变，派生视图自动正确。

**Delete**：

1. 读子树（撤销逆操作需要快照，见第五节）；
2. 数据库外键级联删行；
3. 对应维护派生行：子树所有块的 FTS、refs、asset_refs、attributes 行删除；
4. 不做引用拦截：被引块删了，引用方显示失效，失效是终态（块 ID 永不复用保证它不会指向别的块）。

每个操作执行完都产出逆操作（Insert→Delete、Update→Update(前值)、Move→Move(原位)、Delete→Insert(快照)），供第五节的撤销栈使用。

## 四、执行：单事务、单写者

事务 = 一组操作，在一个 SQLite 事务里顺序执行。任何一步失败（容器校验不过、锚点不存在、数据库错误），整个事务都回滚，库里的状态和执行前一模一样，错误原样返回调用方（错误信息带失败的 op 序号和原因，前端能指到具体操作）。

执行器是单写者：沿用现有的连接 Mutex 串行化，多个客户端的并发写排成队列，先来先服务。这与 daemon「一台设备一个内核」的进程模型一致；思源用工作空间级文件锁保证同样的单内核语义，进程内再用全局 flush 锁串行事务队列（kernel/model/transaction.go 的 txQueue + flushLock，50ms 批量取队列），殊途同归。Wem 不做 50ms 批量：RPC 到达即执行。批量化省的是锁开销，而 SQLite 事务本身已经是批处理单位，编辑场景的事务量（每秒个位数）用不着再攒。

**事务的粒度由调用方定**：编辑器一次按键一个事务（一到三个操作），AI 一个工具调用一个事务，历史恢复「删全部 + 插全部」一个事务，导入一篇文档一个事务。管道不合并、不拆分调用方提交的事务：粒度是语义（撤销的步长、广播的原子性），不是优化项。

思源为同样的原子性搭了「源文件字节日志 + 回滚时恢复文件 + 重建索引」整套机器（kernel/model/transaction_source.go 的 document source journal：改文档前把原始字节抄进 journal，commit 成功删日志，失败把字节写回 .sy、清缓存、重排索引；rollbackDocumentSources 带四层错误处理）。Wem 的权威数据就在 SQLite 里，这台机器不必存在：数据库事务本身就是它。这不是省事没做，是结构上不需要。

失败路径的各方状态，逐一枚举（管道的核心保证）：

| 失败点 | 库 | 撤销栈 | 广播 | 发起方收到 |
|---|---|---|---|---|
| 校验失败（执行前） | 未动 | 未动 | 无 | 错误（op 序号 + 原因） |
| 执行中数据库错误 | 已回滚 | 未记 | 无 | 错误 |
| 提交成功后广播失败（连接断） | 已提交 | 已记 | 该连接丢失（重连 refetch 兜底，见第六节） | 正常响应 |

不存在「库改了但撤销没记」或「库改了但广播漏了别人」的路径：撤销记录和广播事件都在提交成功后、同一个执行器临界区内产出。

## 五、撤销：逆操作由内核生成

撤销栈放内核，按文档分栈，每栈 64 条，内存态、重启清空。参数和语义对齐思源的 GlobalUndoLog（kernel/model/undolog.go：按 rootID 分栈、max=64、跨文档条目联动；把撤销从前端下沉到内核，是思源定制版相对原版的改动之一，这条路在思源已经验证过）。

与思源的关键分歧：**逆操作由内核生成，不信任客户端**。思源的事务协议里 undoOperations 由前端计算后随请求提交（app/src/protyle/wysiwyg/transaction.ts 的 updateTransaction 同时构造 do 和 undo），内核只做少量修补；撤销的正确性押在每个客户端的实现上。Wem 的客户端有多种（网页、agent），不能共享这份正确性，逆操作在内核执行事务时同步生成，规则四条：

- Insert 的逆是 Delete（新块 ID 记下来）；
- Update 的逆是 Update（改前字段快照存下来）；
- Move 的逆是 Move（原父、原位置锚点存下来）；
- Delete 的逆是 Insert 整棵子树的快照：删除前把子树读出来存进条目。这是唯一存数据的逆，也是撤销栈要限条数的主要原因（64 条 × 子树快照，内存上界可控）。

撤销条目的结构：

```
UndoEntry {
  undo_ops: Vec<Op>,      // 回滚用
  redo_ops: Vec<Op>,      // 撤销成功后生成（原事务的 do_ops，ID 处理见下）
  doc_ids: Vec<String>,   // 涉及的文档（栈挂载键；跨文档事务挂多栈）
  timestamp,
}
```

**undo 的执行**：把 undo_ops 作为一个新事务走同一条管道：过容器校验、原子提交、生成逆（即 redo_ops 的来源）、广播。所以撤销也广播、也可撤销（撤销的逆压栈成为重做）。一个完整的状态机：

```
新编辑 T 落库 ──► undo 栈 push(T)，redo 栈清空
用户 undo    ──► pop undo 条目 E，执行 E.undo_ops
                 成功 ──► redo 栈 push(E')   （E' 的 undo_ops = 原 do_ops 重放用）
                 失败 ──► 条目留在栈顶，报错（校验环境变了，见下）
用户 redo    ──► pop redo 条目，执行其 redo_ops，成功则回 undo 栈
```

**ID 复用规则**：撤销 Delete 再重做，重新 Insert 的子树沿用快照里的原块 ID（不是新 UUID）。块 ID 的消费者（别处的引用、AI 正在用的锚点、前端的光标贴靠）期望它稳定，「删掉又恢复」在它们眼里应该等于没发生。思源处理过同一个问题的反面：剪切粘贴撤销时新旧位置 ID 冲突（ResolveReplayDuplicateIds 给冲突块换新 ID，还要正则替换 DOM 里的 data-node-id）；Wem 的撤销永远用原 ID，冲突只在外部导入同 ID 时出现，那是错误输入，直接拒绝整个事务。

**undo 失败**：撤销执行的是普通事务，同样可能校验失败（比如撤销一个 Delete，但那篇文档此后又被整篇删除，Insert 的 parent 已不存在）。处理：条目留在栈顶、返回明确错误，用户先处理挡路的事（比如再撤销一层文档删除）。思源的选择是回滚栈并广播让 UI 重载（UndoRollback），语义相同：栈和库永远一致，不允许「栈说撤了、库里没撤」。

**跨文档联动**：跨文档的 Move，条目同时挂在两个文档的栈上（同一份条目对象，两个键引用），任一端撤销，另一端立即一致，不存在「这篇撤回去了、那篇还留着移动过来的块」。思源同款（跨文档条目以指针挂多栈，UndoCommit 联动移除）。

**失效规则**：非编辑器写盘（历史恢复、导入、格式化）之后清掉对应文档的撤销栈。这类操作改写的块太多，逆操作序列虽然存在，重放的意义已经没了；思源同样（invalidateDocumentHistory，调用点散在 format / history / repository 各处）。清栈时广播 undo_state 变化，前端的撤销按钮立即置灰。

**重启清空**：撤销栈不落盘。64 条 × 撤销粒度（一次按键）≈ 最近几分钟的操作，跨进程找不回这层「微后悔」是接受的（跨进程的后悔由历史快照兜底）。

## 六、广播：事务级事件

事务提交后，把执行成功的操作序列广播出去。事件形态：

```
knowledge.transaction {
  doc_ids: ["d1"],
  ops: [ ...执行后形态的操作（Insert 带最终 position、完整块） ],
  author: "agent:sess-42"
}
```

前端收到后按 ops 增量更新本地树。这取代现状的六个 `StoreEvent` 变体（`BlockCreated` / `BlockUpdated` / `BlockDeleted` 与三个文档事件，经 `wem-daemon/src/ws/broadcaster.rs` 的 `store_event_to_notification` 转成 notification），也取代「整文档替换发一条空 block_id 事件、前端 refetch 全文」的旧路径。

三个设计点：

**排除发起连接**。广播发给所有订阅这篇文档的连接，唯独不发回给发起方：它从 RPC 响应里已经拿到了完整结果（含新生成的块 ID、最终 position），再收一遍广播只会和乐观更新打架。思源同样按会话排除（ws 广播带发起 session，前端 processMessage 跳过自己）。

**顺序保证**。单写者执行保证事务串行，广播在事务提交点同步发出，连接层保序：前端应用操作的顺序严格等于提交顺序，不需要版本号或向量时钟。思源的 transactions 广播同样依赖其单写者顺序。

**断线兜底**。重连后前端 refetch 整篇（blocks.list 一次）对齐状态，然后继续收增量。不做「补发错过的操作」：错过的窗口可能任意长，refetch 比追溯补发简单且总是正确。思源走 reloadDoc 全量重载，同一思路。

广播的内容就是 ops（带足量数据：Insert 带完整块含最终 position、Update 带改后字段、Move 带新父新位、Delete 带被删子树的 ID 列表，前端要从本地树摘掉整棵），前端应用一个操作不需要回头查库。

前端应用算法（增量更新本地树的规则）：

```
对 ops 顺序应用:
  insert → 本地树挂块（若父不在本地树，跳过——折叠区外的子树，展开时 refetch）
  update → 改本地块字段；光标若在该块，按 content 变化重定位（见 AI 通道）
  move   → 摘下子树挂到新位置；doc_id 变了且本地没开那篇，忽略
  delete → 摘掉本地子树；光标在里面则移到前一块
```

## 七、RPC 形态

知识库写路径的 RPC 全集（daemon 的 ws 层，方法名进 wem-protocol 的 methods 常量表）：

| 方法 | 请求 | 响应 |
|---|---|---|
| blocks.transaction | { ops: [Op] } | { ops: [执行后形态], applied: n } |
| blocks.create | { block, after?, before? } | { block }（最终形态） |
| blocks.update | { doc_id, block_id, content?, block_type?, properties? } | { ok } |
| blocks.move | { doc_id, block_id, to_parent, after? } | { ok } |
| blocks.delete | { doc_id, block_id } | { ok } |
| blocks.undo | { doc_id } | { ops: [回放的操作] } 或 { empty } |
| blocks.redo | { doc_id } | { ops } 或 { empty } |
| blocks.undo_state | { doc_id } | { can_undo, can_redo } |

blocks.create / update / move / delete 是「单操作事务」的薄包装：简单调用方（agent 工具、脚本）不必拼事务数组，也不该知道事务的内部格式。现状的 `blocks.update_content`（只改正文）能力已含在 `blocks.update` 的 content 字段里，一并下线。包装层在 daemon，不在 store：store 的对外面就是事务执行器，没有第二套 CRUD。

blocks.replace_all 和 store 的 replace_doc_blocks 已删除：整篇替换是块级并发的漏洞（一端整篇保存会覆盖另一端的逐块修改），调用方（TUI 文档视图）下线后整条路径连根拔掉。

## 八、与现状 StoreEvent 的交接

现状的 StoreEvent 六个变体（DocumentCreated、BlockUpdated 等）由 SqliteStore 发、daemon 的 broadcaster 转发给前端。改造后收敛为一个变体：

```
StoreEvent::Transaction { ops, doc_ids, author }
```

发的事件就是广播的事件：store 层不再理解「单块创建/更新」的粒度，它只知道事务。前端订阅的 notification method 从 block.created / block.updated / … 收敛为 knowledge.transaction。这是一次协议破坏性变更，前后端同一批提交，不留过渡期（没有兼容层，「半平铺半事务」的双态比切换更贵）。

## 九、思源事务机制对照表

调研确认的思源行为，逐点对照（它怎么做 / Wem 怎么做 / 为什么）：

| 维度 | 思源 | Wem |
|---|---|---|
| 事务定义 | doOperations + undoOperations（前端算好逆操作） | ops（内核生成逆操作） |
| 串行化 | 全局 flush 锁 + 50ms 批量队列 | 连接 Mutex，RPC 即执行 |
| 原子性 | 文件字节日志 + 恢复文件 | SQLite 事务 |
| 撤销栈 | GlobalUndoLog，按 rootID 分栈，64 条，内核（fork 特性） | 同参数，同放内核 |
| 跨文档条目 | 指针挂多栈，UndoCommit 联动 | 同 |
| 重做清空 | 新编辑清 redoStack | 同 |
| 撤销 ID 冲突 | ResolveReplayDuplicateIds 换新 ID + 正则改 DOM | 沿用原 ID，冲突仅拒绝外部导入 |
| 索引落库 | 异步队列，3s 批量（sql.FlushQueue） | 同事务同步（SQLite 直写，无批量必要） |
| 广播 | ws transactions 事件，排除发起 session | 同 |
| 断线对齐 | reloadDoc 全量 | 重连 refetch 全篇 |

## 设计精华

一条管道吃下所有写路径，是撤销、广播、校验三个机制免费共用的前提。管道之外的任何直写（哪怕「只是改一个字段」）都会让撤销少一条记录、让别的客户端看不到这次改动。没有例外；「只是一个小口子」正是思源 API 层那些不可撤销的 block/* 直调端点的由来（PerformBlockOperation 不生成逆操作，走它的编辑不可撤销，思源文档里明说）。
