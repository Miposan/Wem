# 块模型

一篇文档在数据上长什么样，才能同时满足三件事：装得下任意结构（提示块里放列表、列表里再放列表）、顺序稳定（插一块不连累邻居）、人和 AI 都能精确定位到任何一块？这一篇回答它。表结构按它落库，编辑操作按它定义，后面所有设计都踩在它上面。

## 一、邻接树：每个块记一个父块 ID

先看一个最小的真实例子。一个提示块（callout）里装两个段落，在数据上是三个块：

```
block_id  parent_block_id  block_type  content
b1        NULL             callout     NULL
b2        b1               paragraph   "第一段"
b3        b1               paragraph   "第二段"
```

parent_block_id 为 NULL 表示挂在文档根上。每个块记一个父块 ID，树靠这条边连起来——这就是「邻接树」，名字来自图论里用邻接表存树的做法，没有更多含义。

这个表达有一处要守住：**文档不是块**。文档是文档树（knowledge_documents 表）的节点，块是文档内容的单元，块树挂在文档下面。文档标题存在文档行上，标题不是一个块。思源把文档做成根块（NodeDocument），文档标题进根块属性；Wem 不跟——文档行已经有自己的表和字段（标题、图标、标签、权限），再做成块就得维护「文档行的标题」和「根块的标题」两份同步。

一棵块树长什么样，给一个完整的例子（一篇周报文档的全部块）：

```
doc "周报 2026-11-11"
├── heading(h1) "本周进展"
├── paragraph "完成了块模型重构。"
├── list(ordered)
│   ├── list_item "存储迁移"
│   │   └── list(ordered)
│   │       └── list_item "schema 版本号"
│   └── list_item "编辑管道"
│       └── list(ordered)
│           ├── list_item "四个原子操作"
│           └── list_item "撤销"
├── heading(h2) "风险"
└── callout(💡 warning)
    ├── paragraph "迁移只有测试数据保护，别在生产库上试。"
    └── code_block(rust) "fn migrate() { /* … */ }"
```

同一篇文档在表里的行（省略非关键列）：

```
block_id  parent  type        position  content
h1        NULL    heading     a0        "本周进展"
p2        NULL    paragraph   a2        "完成了块模型重构。"
l3        NULL    list        a4        NULL
li4       l3      list_item   a4n       NULL
l5        li4     list        a4n       NULL
li6       l5      list_item   a4n       NULL
li7       l3      list_item   a6        NULL
…         …       …           …         …
h8        NULL    heading     b0        "风险"
c9        NULL    callout     b2        NULL
p10       c9      paragraph   b2n       "迁移只有测试数据保护…"
k11       c9      code_block  b4        "fn migrate() …"
```

注意 heading(h1) 和它「下面」的段落是同一个父（文档根）下的兄弟——树形展示里标题看起来「包着」段落，那是大纲视图的渲染；数据上没有这层关系。同理 h8 和 c9 也是兄弟。

## 二、块的类型

类型沿用三族划分：

- **结构块**（容器）：heading、list、list_item、blockquote、callout、table。有子块，靠嵌套表达结构。
- **叶子块**：paragraph、code_block、math_block、thematic_break、diagram。content 存文本。
- **资源引用块**：image、audio、video、iframe、embed、file、document_ref、database_ref。ref_id 指向外部资源。

类型体系的北极星是 markdown：基础块集合就是 markdown 的原生块（段落、标题、列表、列表项、引用块、代码块、数学、表格、分割线），加上两条生态约定的扩展——callout（`> [!X]` 标记行，GitHub alerts / Obsidian 同款）和 diagram（` ```engine ` 围栏，fenced code + info string 的原生机制装新内容）。本次相对现状新增的只有 diagram。刻意不引入的：super_block（横排竖排布局容器，markdown 没有对应物——并排布局属于编辑器的视图层，不入内容模型）；页签、脑图（思源定制版的私有能力）；database_ref 保留占位，数据库视图整个功能不在本次范围。

### 类型参数总表

每个类型的 content 装什么、properties 里有哪些参数，一张表说全（properties 的其余键位留给 custom- 前缀用户属性）：

| 类型 | content | properties 参数 | 默认参数 |
|---|---|---|---|
| heading | 标题文本 | level（1-6） | level=1 |
| paragraph | 正文（markdown 行内语法） | — | — |
| list | — | ordered、tight | ordered=false、tight=true |
| list_item | — | checked（Option：None 非任务项） | checked=None |
| blockquote | — | — | — |
| callout | — | emoji、kind（note/tip/warning/danger） | emoji=💡、kind=note |
| table | markdown 表格源码 | — | — |
| code_block | 代码 | language | language=plaintext |
| math_block | LaTeX 源码 | — | — |
| diagram | 图示源码 | engine（开放字符串） | engine=mermaid |
| thematic_break | — | — | — |
| image | — | alt、width、caption | — |
| audio | video 同款 | 同上 | — |
| video | — | alt、width、caption | — |
| iframe | — | — | — |
| embed | — | — | — |
| file | — | name | — |
| document_ref | — | — | — |
| database_ref | — | — | — |

ref_id 的取值由类型决定：image/audio/video/file → 资产哈希（资源与历史子系统的登记键）；iframe/embed → URL；document_ref → 目标 doc_id；database_ref → 视图 ID（占位）。

### 源码渲染族

叶子块里有一族值得单独看：code_block、math_block、diagram。它们的 content 都是源码，渲染方式由属性里的 engine 决定（rust 语法高亮、LaTeX 排版、mermaid 画图），三者只是默认引擎不同。

engine 是开放字符串而非枚举，理由有三层：

- 新引擎（别的图示语言、动画描述语言）来了只加前端渲染器，不加块类型——「演示动图」不需要动模型，它是一个新 engine。
- 前端认不出的 engine 就显示源码原文，块永远可读；引擎迭代不会让旧文档变砖。
- AI 生成一张图，就是写一个 diagram 块的 content（源码）；改图就是改源码；图和文字一样可 diff、可撤销。渲染产物不落库，块里只有源码。

表格归入同一思路：table 块的 content 直接存 markdown 表格源码，行和单元格不拆成块，单元格级别没有块身份、不能被引用。这是刻意的简化——拆行成块会让一个表格变成几十行数据，而单元格级引用的需求目前不存在。表格编辑（插列、合并单元格）在编辑器里操作源码文本，内核感知的仍是「一块」。

## 三、容器规则

哪种块能装哪种子块，规则四条：

| 容器 | 能装什么 | 不能装什么 |
|---|---|---|
| 文档根 | 任意块 | — |
| list | 只有 list_item | 任何其他类型 |
| list_item | 任意内容块（paragraph、heading、code_block、diagram、资源块、blockquote、callout、table）和嵌套的 list | — |
| blockquote | 任意块 | — |
| callout | 任意块 | — |
| heading 及一切叶子 | 无 | 一切 |

「list 只装 list_item」这条值得解释：markdown 的列表是「列表容器 + 若干项」，项才是内容的载体。如果允许 list 直接装段落，嵌套列表（段落和子列表谁是兄弟）就歧义了。项这一层在 markdown 里由缩进表达、在数据里由 list_item 块表达，一一对应。

insert 和 move 操作在执行前过这道校验，非法组合直接拒绝。规则放在内核而不是客户端，是因为所有客户端（网页、agent）都要遵守同一份规则，放在每个客户端里迟早漂移。思源在 treenode/block_structure.go 的 CanContainBlock / ValidateBlockSubtree 做同样的事，还带自动修复（列表下的非法子块自动包一层列表项，FixInvalidListChildren）；Wem 只拒绝不修复——修复意味着悄悄改写用户数据，拒绝加明确报错更诚实，组合出非法结构的责任在客户端的编排层。

两个边界情况定死：

- **空容器**：list 至少一个 list_item、callout 至少一个子块。编辑器负责在用户删空时不留空壳——删最后一个子块时连容器一起删，或补一个空段落（思源 NormalizeTabs 对空页签补空段落，同款思路）。内核不强制：空容器在校验上是合法的，只是渲染难看，属于编辑器行为。
- **list_item 的任务标记**：checked 属性是参数不是类型——任务项和普通项之间转换（Update properties）不该产生新块 ID，否则引用和锚点全断。思源同样把任务标记做成 ListItem 的属性（TaskListItemChecked）。

### 类型转换矩阵

编辑器的「转成」菜单（段落转标题、段落转引用块）最终落到 Update 操作的 block_type 替换。哪些转换合法、参数怎么迁移，一张矩阵定死（Y = 直接转，参数按规则迁移；N = 需要结构操作，不能单块转换）：

| 从 \ 到 | paragraph | heading | code_block | blockquote | list | callout | diagram |
|---|---|---|---|---|---|---|---|
| paragraph | — | Y（补 level） | Y | N（包一层） | N（建容器） | N（包一层） | Y（正文当源码） |
| heading | Y | —（level 可调） | Y | N | N | N | Y |
| code_block | Y | Y | —（language 可调） | N | N | N | Y（language→engine） |
| diagram | Y | Y | Y（engine→language） | N | N | N | — |

规律：叶子块之间任意互转（Y 区），内容语义由「人怎么解读」决定，内核只按目标类型补默认参数；叶子 → 容器必然是结构操作（新建容器块 + 把原块移进去），编译成 Insert + Move 的组合，由编辑器编排。反方向（容器 → 叶子，比如「取消引用块」）同样是组合：子块提升为兄弟 + 删容器。

## 四、标题与大纲

标题是叶子块，级别放在属性里（level 1-6）。一篇文档的大纲、标题折叠区间，都是从「按顺序遍历块、收集标题的级别序列」派生出来的视图。

派生算法，一遍扫描：

```
栈 stack = []          // (level, heading_id)
对每个顶层序列的块 b（先序遍历，容器展开其子树）:
  若 b 是 heading(l):
    弹出 stack 中所有 level >= l 的项
    b 的大纲父 = stack 顶（无则根）
    b 的大纲路径 = 父路径 / b 的文本
    push (l, b.id)
  否则:
    b 的「大纲归属」 = stack 顶（无则无归属）
```

h2 的大纲子项 = 从它之后到下一个级别不深于它的所有标题。折叠一个标题 = 隐藏这个区间；大纲面板 = 全文档的标题序列加层级缩进。注意遍历要「先序展开容器」——引用块里的标题也进大纲（思源同样如此，块ID 无论深浅都唯一）。

思源在这里用了两套父级：内容索引表存「语义父级」（标题），块定位表存「物理父级」（容器），折叠和移动标题时在两套之间换算（kernel/treenode/heading.go 的 HeadingChildren / HeadingParent 按级别推算区间）。Wem 只保留一份物理父级，大纲永远是派生视图、不落库。理由：两套父级是为了让「标题的子块」能被 SQL 直接查出来，代价是每个读块的地方都要先问「我该用哪套父级」；Wem 的大纲查询走内存遍历（一篇文档的块一次查全，量级在千行内），不值得为此维护第二份真相。

移动标题时思源要专门处理「折叠标题的子块整组随移」（MoveFoldHeading——物理兄弟但语义归它，移动得连带）；Wem 的标题没有物理子块，移动标题就是移动一块，后面的兄弟不动——「标题下的内容」归谁由级别决定，移动标题本身不改变区间归属。这是把复杂度从写入路径（思源每次移动都要算组）换到读取路径（折叠时算区间）：写入次数远多于折叠区间计算，这笔交换划算。

## 五、行内内容

叶子块的 content 里，块级结构不存在，但行内格式有：markdown 行内语法是 content 的子语言。支持清单（渲染层负责，内核只存储和解析引用）：

- 粗体 **x**、斜体 *x*、行内代码 `x`、删除线 ~~x~~
- 链接 [text](url)
- 名字引用 [[文档名]]、[[文档名#标题]]、[[文档名#标题|显示文字]]——唯一被内核关心的行内语法（解析规则在引用与搜索）
- 图片 ![alt](url)（行内图片；块级图片用 image 块，两者并存：行内适合表情包，块级适合带 caption 的截图）
- 行内公式 $x$、脚注 [^1]（渲染层，后期）

行内内容不拆块、不给行内元素发 ID——行内格式是 content 字符串的一部分，修改行内格式就是改 content（一次 Update）。思源把行内标记拍平成 TextMark 节点（带 ID 的 AST 子节点），那是它整棵树渲染的架构需要；Wem 的行内是文本渲染层的事，块 ID 的粒度到块为止。这个决定也守住了「AI 改 content = 改一段文本」的简单性——如果行内元素有身份，AI 改一个粗体就得先理解一套行内 AST。

## 六、块的字段

协议里的 Block 结构（wem-protocol/src/knowledge.rs），在现有字段上做四处增删：

| 字段 | 变化 | 说明 |
|---|---|---|
| parent_block_id | 新增 | 父块 ID，NULL = 文档根的直接子块 |
| position | 由 sort 改名 | 兄弟顺序键，只在同一父节点下可比 |
| indent | 删除 | 嵌套由 parent_block_id 表达 |
| 其余 | 不变 | block_id、block_type、content、properties、ref_id、doc_id、created、modified、author |

逐字段语义：

**block_id** — UUID v4，全局唯一，创建时生成后永不改变，是数据库层的概念，永不写进 markdown 文本。人和 AI 的所有定位（引用解析结果、撤销、锚点操作）在库内都靠它；文本世界里定位靠名字（引用语法、标题路径）。思源的 ID 是「14 位时间戳 + 7 位随机」（ast.NewNodeID），好处是 ID 自带创建时间、字典序即时间序；Wem 已有独立的 created 列，不需要 ID 兼职时间，用 UUID 避免时钟依赖（多端时钟漂移是思源 ID 的一个已知脆弱点，它靠「同毫秒随机位」缓解）。

**block_type** — 类型枚举，snake_case 字符串序列化，上表三族之一。枚举加变体是协议变更（前端要认新类型），但 properties.engine 开放字符串不是——这是源码渲染族设计的另一个好处。

**content** — 叶子块的源码或文本；结构块为 NULL。行内语法见上节。多行内容（代码、图示源码）原样存换行。

**properties** — JSON 对象，装类型参数（总表）和 custom- 前缀的用户属性（进属性派生表可查询）。改类型时参数按转换矩阵迁移，目标类型不需要的参数丢弃（diagram 的 engine 转 paragraph 时丢弃，code_block 的 language 同理）。

**ref_id** — 资源引用块指向外部资源的 ID，取值由类型决定（上表）。非资源块恒为 NULL。

**doc_id、parent_block_id、position** — 位置三件套，回答「这块在哪篇文档、哪个容器里、排第几」。三件套合起来是块的完整地址；只给 block_id 也能定位（全局唯一），三件套是冗余的快速路径（不用递归查父链就知道归属）。

**created / modified** — epoch 毫秒字符串，可比排序。modified 只在「这块自己被改」时更新，不向父级传播（思源 RefreshUpdated 会把编辑向上传播到所有祖先的 updated 属性；不学——一次叶子编辑重写整条祖先链是写放大，「容器最新时间」用「子树最大 modified」的查询同样能算）。

**author** — user:xxx / agent:xxx / system，协同写作里区分改动来源的唯一依据，广播事件携带它。思源没有这个字段（它的编辑者只有人）。

字段级的合法性约束（内核写入前校验，违反即拒绝）：

- block_id 非空、全局唯一（主键保证）；
- block_type ∈ 枚举；容器类型校验见第三节；
- 叶子块 content 可为 NULL 仅当类型允许（thematic_break、资源块）；结构块 content 恒 NULL；
- 资源块 ref_id 必填；非资源块必须 NULL；
- heading 的 level ∈ 1-6（缺失按 1，越界拒绝）；
- parent_block_id 若非 NULL，必须指向同 doc_id 的现存块（外键保证）；
- created/modified 是纯数字字符串。

## 七、顺序：位置键

兄弟的先后由 position 决定，算法用 fractional index 中点法（实现沿用 storage/sqlite/position.rs）。key 是字符串、按字节序比较；字符集刻意用可打印中段（'0'-'z'），保证任意两 key 之间总能生成字典序严格居中的第三者。

三条生成规则（lo、hi 是已有 key，lo < hi）：

```
append（追加到末尾）:  key = 最大key + 'n'
between(lo, hi):     共享前缀后第一个不同字节 d1 < d2:
                     d2 - d1 >= 2  → 前缀 + 中间字节
                     d2 - d1 == 1  → 前缀 + d1 + lo的余段 + 'n'（向 lo 一侧生长）
lo 是 hi 的前缀:       前缀 + (严格小于 hi 下一字节的某字节)
```

一串真实的 key（同一父下连续插入五次）：

```
初始:            a0
append:          a0n
a0 与 a0n 之间:   a0h
a0 与 a0h 之间:   a08
a0h 与 a0n 之间:  a0m
```

三个性质：**插入和移动只写一行**（被插兄弟的 key 全不动）；**没有重排写放大**；**字典序即顺序**（取子块 ORDER BY position 直接得到）。代价是 key 随插入深度变长——同一位置连续插入时每代加一两个字符，中点法在 64 bit 范围内能扛几十次连续同位插入，文档编辑足够。真到极端（用户在同一个缝隙里插上百次、key 长到影响观感），维护命令做一次局部重排（该父下所有 key 重新生成 a0、a1、a2…，一条广播事务）即可收敛；这属于运维操作，不在编辑路径上。

比较过的另外两条路，都否了：

- **整数留隙**（1、1001、2001…插中间取 1501）：隙会耗尽，耗尽即整段重排；key 长度固定是它唯一的优点，但「重排必然发生」比「key 慢慢变长」糟——前者是一次大事务，后者是渐进的。
- **链式**（每块记 prev_id）：读时才能算出顺序，「取某父的子块按序」要 O(n) 链表遍历再排序，恰好打在最热的查询上；且链式对「插到头部」这种操作要改两行。

思源没有任何 per-block 排序字段——兄弟顺序就是 .sy 文件里 Children 数组的顺序，改顺序就是改数组、重写整个数组段。它的存储单位是整篇文档一个文件，数组重排无所谓；Wem 的存储单位是行，一次插入重排一串兄弟行，撤销记录和广播都会被放大。位置键让「改顺序」和「插一块」一样只动一行，这是保留它的根本理由。

position 的比较范围：只在同一个父节点下有意义（不变量 3）。取「整篇文档的线性序」（AI 投影、导出 markdown 用）要先按树深度优先展开：同一父下按 position 排，先序遍历整棵树。没有捷径，也不该有——容器嵌套下「全局第 N 块」这个概念本身就依赖遍历方向。

## 八、思源块模型参照

对标时用得上的思源事实集中在这里（出处均为 temp/siyuan 的 kernel 目录），先看它有什么、再看我们怎么取舍：

**节点类型**。全集在 treenode/node.go 的 typeAbbrMap（缩写 d/p/h/l/i/b/s/c/m/t/av…），容器判定 IsContainerBlock 在 model/block.go。与 Wem 的映射：

| 思源类型 | Wem 对应 | 处置 |
|---|---|---|
| NodeDocument | （文档行） | 不做根块 |
| NodeParagraph | paragraph | 同 |
| NodeHeading | heading | 同（级别同为属性） |
| NodeList / NodeListItem | list / list_item | 同构 |
| NodeBlockquote | blockquote | 同 |
| NodeCallout | callout | 同（它有 CalloutType/Title/Icon 字段，我们进 properties） |
| NodeSuperBlock | — | 不引入（markdown 无对应物，布局归编辑器视图层） |
| NodeCodeBlock | code_block | 同（语言在围栏子节点，我们进 properties） |
| NodeMathBlock | math_block | 同 |
| NodeTable | table | 它拆行单元格为 AST 节点，我们存源码 |
| NodeHTMLBlock | — | 不引入（HTML 块是 XSS 面，iframe 块已覆盖嵌入需求） |
| NodeBlockQueryEmbed | embed（占位） | 第四期 |
| NodeAttributeView | database_ref（占位） | 不做 |
| NodeIFrame/Widget/Video/Audio | iframe/embed/video/audio | 同 |
| NodeThematicBreak | thematic_break | 同 |
| NodeCustomBlock | — | 不引入 |
| NodeTabs / NodeMindmap | — | 私有能力，不引入 |

**属性系统**。IAL（inline attribute list）是 kramdown 语法 {: key="value"}，存 .sy 节点 Properties，可查询的拆进 attributes 表（白名单在 sql/database.go 的 isAttr：name、alias、memo、bookmark、custom-*）。内置键几十个：id、updated、title、icon、fold、heading-fold、scroll、style、custom-sy-*、tabs-active-id……Wem 的对应拆分：

| 思源 IAL 键 | Wem 对应 | 说明 |
|---|---|---|
| id / updated | block_id / modified 列 | 结构化列，不做属性 |
| title（文档标题） | documents.title 列 | 文档不是块 |
| name / alias / memo | properties JSON | 面板长出来再提升属性表 |
| bookmark | — | 后期（书签面板） |
| fold | properties.fold | 内容结构的一部分，唯一落块的视图状态 |
| heading-fold（派生标记） | — | 派生可算，不落 |
| scroll（阅读位置） | — | 客户端本地状态，不落库 |
| custom-* | properties + 属性派生表 | 同位 |
| custom-sy-*（系统扩展） | — | 不引入 |

**类型参数放哪**。思源放 AST 编译期字段（HeadingLevel、ListData.Typ、CodeBlockInfo、TableAligns），渲染引擎直接读强类型。Wem 的块是数据行，参数放 properties JSON——改类型时参数跟着走（paragraph 转 heading 只动 type 补 level，不迁移列）、序列化只有一种形态。查询侧真正需要索引的类型参数（目前没有）再提升为列，路径在属性表那边铺好。

## 设计精华

模型只立三个事实：父是谁（parent_block_id）、排第几（position）、内容是什么（type + content + properties）。其余一切——大纲、折叠区间、渲染顺序、AI 读到的结构——都是从这三个事实派生的视图。事实越少，能写错的地方越少；给派生物留位置（大纲父级列、全局 sort），就是在给「两份数据不一致」这种 bug 预留床位。
