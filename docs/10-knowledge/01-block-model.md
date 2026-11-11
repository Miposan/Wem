# 块模型

编辑器里每一个能单独操作的东西——一个段落、一个标题、一张图、被警示框包住的一组内容——就是一个块。打字改的是块的内容，回车拆出新的块，拖拽挪的是块，AI 改文档、块与块互相引用，也以块为单位。

## 为什么需要块：从笔记软件的行为倒推

你在思源（或任何块编辑笔记软件）里做的每一件事，都对底层数据提出了要求。把它们列出来，块模型就是这些要求的答案：

| 你做的事 | 对数据的要求 |
|---|---|
| 改一段话、回车拆段 | 内容要按段落位，更新不牵连别人 |
| 提示块套列表、列表项里再放列表 | 结构要能表达任意深度的嵌套 |
| 拖一块到任意位置、上下移 | 改顺序要便宜，不能一次连累一串 |
| 折叠标题、看大纲 | 标题的「管辖范围」要能算出来 |
| 一块引用另一块、反链面板 | 块要有稳定身份——被指着的那块不管怎么改，身份不变 |
| Ctrl+Z 撤销 | 每次改动可逆 |
| 贴图、传附件 | 二进制内容能挂进文本结构 |
| AI 帮你改文档 | AI 能精确指定改哪块、改完你能看见 |
| 导出给别的工具、从 Obsidian 迁入 | 内容能和 markdown 双向转换 |

全部要求合起来，就是块模型的三句话：**内容按块切分（定位、更新、撤销的单位），每块有稳定身份（ID），结构真实存在（嵌套和顺序是数据，不是推导）**。这篇讲这三句话在数据上怎么落，以及每个设计点上「你第一直觉会想到的方案」为什么不行。

## 块是什么

一块包含四组东西：

- **身份**：block_id（UUID），创建后永不改变——引用、撤销、AI 锚点全押在它的稳定上；
- **位置三件套**：doc_id（哪篇文档）、parent_block_id（挂在哪个块下，NULL 是文档根的直接子块）、position（兄弟里的排序键），合起来回答「这块在哪」；
- **内容**：block_type（哪种块）+ content（源码文本）+ properties（类型参数与用户属性）；
- **元数据**：created / modified（epoch 毫秒）、author（user:xxx / agent:xxx，协同里区分改动来源的唯一依据）。

**不在块里的：**

- **文档本身**。文档有自己的表和字段（标题、图标、标签、权限），块是挂在文档下面的内容；「文档」不是一个更大的块。思源把文档做成「根块」，标题进根块属性——那就要维护「文档行的标题」和「根块的标题」两份同步，不做。
- **行内格式**。粗体、链接、行内引用是 content 字符串里的 markdown 语法，没有自己的身份——改一个粗体是改块的 content（一次 Update），不存在「行内元素块」。AI 改一段文字因此是纯文本操作。
- **表格的行和单元格**。table 块的 content 直接存 markdown 表格源码，单元格没有块身份、不能被引用。

## 先看一篇文档的数据

例子用知识库自己的设计笔记《块树重构》：两个标题、一个段落、一个警示框（框里一段话加一段代码）、一个两项的列表（第一项带子列表）。这些内容在数据库里是 knowledge_blocks 的十一行（省略部分列）：

```
block_id  parent   block_type  content                   position  properties
h1        NULL     heading     "为什么重构"               a0        {"level":2}
p2        NULL     paragraph   "平铺模型装不下嵌套结构。"  a2        {}
c3        NULL     callout     NULL                      a4        {"kind":"warning"}
p4        c3       paragraph   "迁移只有测试保护…"        a4n       {}
k5        c3       code_block  "fn migrate() { … }"      a4t       {"language":"rust"}
h6        NULL     heading     "方案"                    b0        {"level":2}
l7        NULL     list        NULL                      b2        {"ordered":true}
li8       l7       list_item   NULL                      b2n       {}
l9        li8      list        NULL                      b2n       {"ordered":true}
li10      l9       list_item   NULL                      b2n       {}
li11      l7       list_item   NULL                      b4        {}
```

从这十一行能读出全部结构：**顺着 parent 列走**——p4、k5 的 parent 是 c3，它们是警示框里的内容；li8 的 parent 是 l7，l9 的 parent 又是 li8，列表的嵌套一层层连出来。**顺着 position 列排**——同一父下的行按 key 排先后，文档根下的顺序是 h1、p2、c3、h6、l7。每块记一个父块 ID 和一个兄弟键，树靠这两列连起来，这叫邻接树（图论里用邻接表存树的老办法，没有更多含义）。

一个容易看错的地方：标题 h1 看起来「包着」p2 和 c3——那是渲染出来的样子；数据上它们仨都是文档根下的兄弟，谁也不包谁。标题为什么不做成容器，后面「三个设计点」有一节专门拆。

## 三个设计点：直觉方案为什么不行

数据模型定下来了（parent + position 两列），但每个设计点都有一个人人第一反应会想到的方案。把它们摆出来、弄坏掉，正确方案为什么长这样就说清楚了。

### 嵌套：直觉是「加一个缩进列」

看到「提示块套列表」，最自然的想法：给每行加个 indent 列，嵌套靠缩进表达——markdown 源码就是这么干的。上一版存储用的就是它。拿提示块试一下就坏：

```
block_type  indent  content
paragraph   4       "迁移只有测试保护…"     ← 缩进 4，表示「在提示块里」
code_block  4       "fn migrate()…"
```

坏在两处。其一，「提示块」本身没有行——它是个什么东西、什么颜色、什么图标，没有地方放；其二，缩进只能表达「层级深」，表达不了「谁包谁」：缩进 4 的两行，是被同一个提示块包住，还是各被一层引用块包住？区分不了。提示块套列表、列表项里再放引用块，三层一混，缩进制就彻底读不出来了。

正解是每行加 parent_block_id，直接记「挂在谁下面」：

```
UPDATE knowledge_blocks SET parent_block_id = 'c3' WHERE block_id = 'p2'
```

把段落拖进提示块，就是这一行 UPDATE。任意深度、任意组合的嵌套，都是同一句话：改一个 parent。嵌套是一等数据，不是从缩进推导出来的幻觉。

### 顺序：直觉是「整数序号」

排序的第一直觉：每行给个序号（sort = 1、2、3…），排中间就把后面的全部加一。看起来简单，坏处在写入上：在第 2 块和第 3 块之间插一块，3 到 11 全部要改。文档越长、插得越靠前，一次编辑牵连的行越多——撤销记录、发给其他窗口的广播跟着放大，全是无谓的写。

正解是 position：字符串键，字典序即先后，往中间插取两边 key 的中点，别的行一个不动：

```
h1 的 key  = a0
p2 的 key  = a0n       （h1 之后追加的）
新块的 key = a0h       ← a0 与 a0n 的「中间」
```

追加到末尾就是在最大 key 上加一节（a0 → a0n → a0nn）。代价是 key 随插入慢慢变长（往同一缝隙连续插，每次长一两个字符），中点法扛得住几十次连续同位插入，日常编辑绰绰有余；真到极端，维护命令对该父下的 key 重新生成 a0/a1/a2，一次收敛。

思源没有排序字段——顺序就是 .sy 文件里数组的下标。它一篇文档存一个文件，数组怎么排都是重写那一个文件；Wem 一块一行，下标模型的写放大就是实打实的几十行 UPDATE。position 让「改顺序」和「插一块」一样只动一行。

一个要写死的坑：**position 只在同一父之内可比**。l9 和 li8 的 key 都是 b2n——同 key 不同父，互不冲突也互不可比。「整篇文档的线性序」（导出、AI 投影用）必须先按树深度优先展开：同父下按 position 排，再先序遍历。

### 标题：直觉是「标题是容器」

看大纲（「方案」底下缩进着列表），直觉说标题应该是个容器，内容是它的子块。试着用一下：

把「方案」下的一段挪到「为什么重构」下面——容器模型要把这段的 parent 从 h6 改成 h1，看着没问题是吧？再看折叠：折叠「为什么重构」，容器模型去查 h1 的子块——但用户心里「这节的内容」是到下一个二级标题为止的，两种理解（物理子块 vs 到下个标题）开始打架。思源就是这么做的，代价是存两套父级：物理父级（容器）一套、标题语义父级一套，移动和折叠时两套换算。

正解是标题为叶子，它的「子内容」就是后续兄弟，「管辖范围」按级别现算：

**折叠「为什么重构」**：算一个区间——从 h1 起、到下一个级别不深于它的标题（h6）之前，这段全部隐藏（c3 连子树一起）。没有「查子块」这个动作，内容挪到哪里都不影响折叠，级别序列是唯一依据。

**AI 重写「方案」一节**：锚点是 h6，替换范围 = h6 + 它到下一个不深于它的标题之前的全部兄弟（h6、l7 整个子树），编译成一个事务里的一删一插。和折叠共用同一个区间算法。

两个场景一个机制：**标题的区间永远派生，永不落库**。

## 块的类型

三族：

- **容器块**（有子块）：list、list_item、blockquote、callout、super_block
- **叶子块**（content 存文本）：paragraph、heading、table、code_block、math_block、thematic_break、diagram
- **资源引用块**（ref_id 指向外部）：image、audio、video、file、iframe、query_embed、document_ref、database_ref

块类型对齐 markdown：容器和叶子就是它的原生块，再加三条**生态约定**扩展——callout（`> [!X]` 标记行）、diagram（` ```mermaid ` 围栏，fenced code + info string 装新内容）、super_block（`::: row` 围栏，Pandoc fenced divs）。三条都走「markdown 生态已有的扩展语法」通道，不发明私有语法；没有 markdown 对应物的（页签、脑图、HTML 块）不引入。

四个类型要单独说：

- **diagram** 是「源码 + 渲染器」：content 存图示源码，engine 定渲染方式。engine 是开放字符串——将来「演示动图」是一个新引擎，块模型零改动；前端认不出的引擎显示源码原文，块永远可读。AI 画图 = 写一个 diagram 块，改图 = 改它的 content，和改文字是同一种操作。
- **query_embed** 是「活块」：content 存查询语句，渲染时执行、动态出结果（后期）。它和 iframe（静态嵌网页）是两种东西，块型分开。
- **table** 不拆行成块：拆行让一个表格变成几十行数据，而单元格级引用的需求不存在。
- **任务列表项不是类型**：list_item 的 checked 是参数，任务项和普通项互转不换块 ID——换 ID 引用就断。

哪种容器装什么，四条规则，内核在 insert / move 时校验：

- list 只装 list_item（markdown 列表语义：容器装项、项装内容，三层各司其职）；
- list_item、blockquote、callout、super_block 装任意块；
- 叶子不装任何块；
- 文档根装任意块。

非法组合整个事务拒绝——不做「悄悄包一层修好它」的自动修复，改写用户数据的事要明说。

## 字段逐列

拿 c3（提示块）这行走一遍：

```
block_id        "c3…"              UUID，永不改变；数据库层概念，永不写进 markdown 文本。
doc_id          "d_blocktree…"     属于哪篇文档。
parent_block_id NULL               父块；NULL = 挂文档根。
block_type      "callout"          类型（snake_case 字符串）。
content         NULL               容器块恒 NULL；叶子和表格存源码。
properties      {"kind":"warning"} 类型参数 + custom-* 用户属性；heading 的 level、
                                   code_block 的 language、diagram 的 engine 都住这里。
ref_id          NULL               资源块专用：资产哈希 / URL / 目标 doc_id。
position        "a4"               兄弟顺序键，只在同一父下可比。
created/modified "1762…"           epoch 毫秒。modified 只在本块被改时更新，不向父级
                                   传播——传播等于一次叶子编辑重写整条祖先链，「容器
                                   最新时间」用子树最大 modified 的查询同样能算。
author          "user:mipo"        或 agent:{session}。
```

类型参数放 properties 而不放独立列，看一次「段落转标题」：Update 改 block_type 为 heading、补 {"level":2}，块还是那个块（ID 没变、引用没断）。参数跟着类型走是数据行的天性；哪天某参数要进索引（按 engine 找全部图示），提升为列或进属性表，路是通的。

块 ID 用 UUID 而不是思源的「时间戳 + 随机」：created 列已经存时间，不需要 ID 兼职；UUID 不依赖时钟，将来多端同步（另案）不背时钟漂移的包袱。

## 类型参数总表（参考）

| 类型 | content | properties 参数 | 默认 |
|---|---|---|---|
| heading | 标题文本 | level（1-6） | 1 |
| paragraph | 正文（markdown 行内语法） | — | — |
| list | — | ordered、tight | false / true |
| list_item | — | checked（None=非任务项） | None |
| blockquote | — | — | — |
| callout | — | emoji、kind | 💡 / note |
| super_block | — | layout（row/col） | row |
| table | 表格源码 | — | — |
| code_block | 代码 | language | plaintext |
| math_block | LaTeX | — | — |
| diagram | 图示源码 | engine | mermaid |
| thematic_break | — | — | — |
| image | — | alt、width、caption；ref_id=资产哈希 | — |
| audio / video | — | 同 image | — |
| file | — | name；ref_id=资产哈希 | — |
| iframe | — | —；ref_id=URL | — |
| query_embed | 查询语句 | — | — |
| document_ref | — | —；ref_id=doc_id | — |
| database_ref | — | —；ref_id=视图 ID（占位） | — |

叶子块之间的类型互转是单块 Update（参数按上表补默认值）；叶子转容器（「转成引用块」）是结构操作——新建容器块 + 把原块 Move 进去，由客户端编排成操作组合。

## 思源块模型对照（参考）

| 思源 | Wem | 差异说明 |
|---|---|---|
| NodeDocument 根块 | 文档行 | 不做根块，标题不存两份 |
| Paragraph / Heading / CodeBlock / MathBlock / Table / ThematicBreak | 同名同义 | heading 同为叶子；思源另存语义父级做换算，我们派生 |
| List / ListItem + 任务属性 | list / list_item + checked | 同构 |
| Blockquote / Callout（参数在 AST 字段） | 同名（参数在 properties） | 同构 |
| SuperBlock | super_block | ::: 围栏（Pandoc fenced divs） |
| NodeBlockQueryEmbed | query_embed | content 存查询，动态渲染 |
| IFrame / Video / Audio | 同名 | 同构 |
| NodeHTMLBlock | — | 暂缓（渲染需 sanitize，iframe 已覆盖嵌入） |
| Tabs / Mindmap / CustomBlock | — | 私有能力，不引入 |
| IAL 属性系统（{: k="v"}） | properties + custom-* | 可查询属性进属性派生表 |
| ID = 时间戳+随机；updated 向父级传播 | UUID；modified 不传播 | created 独立成列，不依赖时钟 |

## 设计精华

模型只立三个事实：父是谁、排第几、内容是什么。折叠区间、AI 的重写范围、导出顺序、大纲，全部都是从这三个事实算出来的派生视图，没有一份落库。给派生物留位置（大纲父级列、全文档排序键），就是在给「两份数据不一致」这种 bug 预留床位。
