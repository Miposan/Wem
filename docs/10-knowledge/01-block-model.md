# 块模型

一篇文档在数据库里到底长什么样？改一个字、拖一个块、AI 重写一节，动的是哪些数据？这一篇拿一篇真实的文档从头走到尾，把这些讲清楚。表结构、编辑操作、AI 通道都踩在这个模型上。

## 一、一篇文档的三种形态

例子就用知识库自己的设计笔记——《块树重构》。它在屏幕上长这样：

```
┌──────────────────────────────────────────────┐
│  块树重构                        （文档标题）  │
│                                              │
│  ## 为什么重构                                │
│  平铺模型装不下嵌套结构。                       │
│  ┌─ 💡!warning 注意 ─────────────┐            │
│  │ 迁移只有测试保护，别拿生产库试。  │            │
│  │ fn migrate() { … }            │            │
│  └───────────────────────────────┘            │
│  ## 方案                                      │
│  1. 邻接树                                    │
│     1. parent 列 + position 列                │
│  2. 事务管道                                  │
└──────────────────────────────────────────────┘
```

去掉排版，它是这样一棵块树：

```
heading(h2) "为什么重构"
paragraph "平铺模型装不下嵌套结构。"
callout(kind=warning)
├── paragraph "迁移只有测试保护，别拿生产库试。"
└── code_block(rust) "fn migrate() { … }"
heading(h2) "方案"
list(ordered)
├── list_item "邻接树"
│   └── list(ordered)
│       └── list_item "parent 列 + position 列"
└── list_item "事务管道"
```

落进数据库，是 knowledge_blocks 表里的十一行（省略了部分列）：

```
block_id  parent   block_type  content                  position  properties
h1        NULL     heading     "为什么重构"              a0        {"level":2}
p2        NULL     paragraph   "平铺模型装不下嵌套结构。" a2        {}
c3        NULL     callout     NULL                     a4        {"kind":"warning"}
p4        c3       paragraph   "迁移只有测试保护…"       a4n       {}
k5        c3       code_block  "fn migrate() { … }"     a4t       {"language":"rust"}
h6        NULL     heading     "方案"                   b0        {"level":2}
l7        NULL     list        NULL                     b2        {"ordered":true}
li8       l7       list_item   NULL                     b2n       {}
l9        li8      list        NULL                     b2n       {"ordered":true}
li10      l9       list_item   NULL                     b2n       {}
li11      l7       list_item   NULL                     b4        {}
```

三种形态说的是同一份东西：**每个块记一个父块 ID（parent_block_id）和一个兄弟顺序键（position），树靠这两列连起来**。这叫邻接树——图论里用邻接表存树的老办法，没有更多含义。

有一条边界要立住：**文档不是块**。文档标题《块树重构》存在 knowledge_documents 表的文档行上（连同图标、标签、权限），块树挂在文档下面。思源把文档做成「根块」（NodeDocument），标题进根块属性——那就要维护「文档行的标题」和「根块的标题」两份同步，不值得。

## 二、callout 为什么必须有真子块

上一版存储是平铺的：所有块排成一条线，靠缩进和标题级别反推结构。拿上面的提示块演示它怎么失败——平铺模型里这两个块长这样：

```
block_type  indent  content
paragraph   4       "迁移只有测试保护…"     ← 靠缩进 4 表达「在提示块里」
code_block  4       "fn migrate()…"
```

提示块本身在平铺模型里甚至不存在行——「这是一段被警示框包住的内容」这个事实没有地方放。而邻接树模型里，把段落拖进提示块，发生的事情是：

```
UPDATE knowledge_blocks SET parent_block_id = 'c3' WHERE block_id = 'p2'
```

一行改动，结构就对了。提示块装列表、列表项里再放引用块、引用块包住代码块——任意嵌套都是同一句话：改一个 parent。这是重构的第一动机：**嵌套是一等结构，不是推导出来的幻觉**。

## 三、标题为什么是叶子

看第一节那棵树：heading「为什么重构」下面「挂」着段落——那是渲染出来的样子，数据上 h1 和 p2 是同一个父（文档根）下的兄弟，中间隔着 callout。

为什么不给标题真实的子块？看两个真实操作。

**折叠「为什么重构」这个 h2**。系统做的事：按顺序扫块，从 h1 起到下一个级别不深于它的标题（h6）之前，这一段全部隐藏——h1、p2、c3（连子树）、都藏起来。没有「查子块」这回事，折叠区间是按级别**算出来**的。如果标题有物理子块，段落挪进挪出标题都要搬子树；现在内容放哪儿不影响折叠，级别序列是唯一依据。

**AI 重写「方案」这一节**。锚点是标题块 h6。标题是叶子，它的子树只有自己——所以「重写一节」的语义定为：**替换标题块 + 它到下一个不深于它的标题之前的全部兄弟**（h6、l7 整个子树），编译成「删这串块 + 插新树」的一个事务。区间同样按级别算。

两个场景、一个机制：**标题的管辖范围永远是派生的**。思源在这里存了两套父级——内容索引表存「语义父级」（标题），块定位表存「物理父级」（容器），移动和折叠时换算。我们只留物理一份，避免每个读块的地方都要先问「我该用哪套父级」。

## 四、顺序：position 是怎么工作的

同一父下的兄弟按 position 排。position 是字符串，字典序就是先后；往中间插块用「中点法」——取两边 key 的中间值，别的块一个都不动。看这篇文档的真实 key（文档根下依次插入）：

```
插 h1（第一个块）:        position = a0
插 p2（追加到末尾）:       position = a0n         ← a0 加一节
插 c3（还是追加）:         position = a0nn
在 h1 和 p2 之间插新块:    position = a0h         ← a0 与 a0n 的中点
```

再看列表里的移动：把 li11（「事务管道」）拖到 li8（「邻接树」）前面——只改 li11 一行，position 取「l7 的上一个子块与 li8 的中点」；li8、l9、li10 全部不动。

两个性质直接从这里来：**插入和移动只写一行**；**取子块不用二次排序**（ORDER BY position 就是顺序）。代价是 key 随插入慢慢变长（往同一缝隙连续插，key 每次长一两个字符），中点法能扛几十次连续同位插入，文档编辑绰绰有余；真到极端，维护命令对该父下的 key 重新生成 a0/a1/a2 一次收敛。

思源没有排序字段——顺序就是 .sy 文件里数组的下标。它的存储单位是整篇文档一个文件，数组怎么排都只是重写文件；Wem 的存储单位是行，按下标模型一次插入要重写一串兄弟行，撤销记录和广播跟着放大。position 让「改顺序」和「插一块」一样只动一行。

一条容易踩的坑要写死：**position 只在同一父之内可比**。l9 的 key 是 b2n，li8 也是 b2n——同 key 不同父，互不冲突也互不可比。「整篇文档的线性序」（导出、AI 投影用）必须先按树深度优先展开：同一父下按 position 排，然后先序遍历。

## 五、块的类型

例子已出场六种，全集合分三族：

- **容器块**（有子块）：list、list_item、blockquote、callout、super_block
- **叶子块**（content 存文本）：paragraph、heading、table、code_block、math_block、thematic_break、diagram
- **资源引用块**（ref_id 指向外部）：image、audio、video、file、iframe、query_embed、document_ref、database_ref

块类型对齐 markdown：容器和叶子就是它的原生块，再加三条**生态约定**的扩展——callout（`> [!X]` 标记行）、diagram（` ```mermaid ` 围栏，fenced code + info string 装新内容）、super_block（`::: row` 围栏，Pandoc fenced divs）。三条都走「markdown 生态已有的扩展语法」通道，不发明私有语法；没有 markdown 对应物的（页签、脑图、HTML 块）不引入。

几个类型的特别之处：

- **diagram** 是「源码 + 渲染器」：content 存图示源码，properties.engine 定引擎。engine 是开放字符串——将来「演示动图」是一个新引擎，块模型零改动；前端认不出的引擎显示源码原文，块永远可读。AI 画图 = 写一个 diagram 块，改图 = 改它的 content，和改文字是同一种操作。
- **table** 不拆行成块：content 直接存 markdown 表格源码。单元格没有块身份、不能被引用——拆行成块让一个表格变成几十行数据，而单元格引用的需求不存在。
- **query_embed** 是「活块」：content 存查询语句，渲染时执行、动态出结果（第四期）。它和 iframe（静态嵌网页）是两种东西，块型分开。
- **任务列表**不是类型：list_item 的 checked 是参数，任务项和普通项互转不换块 ID（换 ID 引用就断）。

哪种容器装什么，四条规则，内核在 insert/move 时校验：list 只装 list_item（markdown 列表语义：容器装项、项装内容，三层各司其职）；list_item、blockquote、callout、super_block 装任意块；叶子不装任何块；文档根装任意块。非法组合整个事务拒绝——不做「悄悄包一层修好它」的自动修复，改写用户数据的事要明说。

## 六、块的字段

拿 c3（callout）这一行逐列讲：

```
block_id        "c3…"             UUID，创建后永不改变；引用、撤销、AI 锚点的定位都靠它。
                                  数据库层的概念，永不写进 markdown 文本。
doc_id          "d_blocktree…"    属于哪篇文档。
parent_block_id NULL              父块；NULL = 挂文档根。
block_type      "callout"         类型（snake_case 字符串）。
content         NULL              容器块恒 NULL；叶子和表格存源码。
properties      {"kind":"warning"}类型参数 + custom-* 用户属性。heading 的 level、
                                  code_block 的 language、diagram 的 engine 都住这里。
ref_id          NULL              资源块专用：资产哈希 / URL / 目标 doc_id。
position        "a4"              兄弟顺序键，只在同一父下可比。
created/modified "1762…"          epoch 毫秒。modified 只在本块被改时更新，不向父级
                                  传播——传播等于一次叶子编辑重写整条祖先链，而
                                  「容器最新时间」用子树最大 modified 的查询同样能算。
author          "user:mipo"       或 agent:{session}，协同写作里区分改动来源的唯一依据。
```

类型参数放 properties 而不放独立列，看一次「段落转标题」就明白：Update 改 block_type 为 heading、properties 补 {"level":2}，块还是那个块（ID 没变、引用没断），参数跟着类型走是数据行的天性。哪天某个参数要进索引（按 engine 找全部图示），提升为列或进属性表，路是通的。

块 ID 用 UUID 而不是思源的「时间戳 + 随机」：created 列已经存时间，不需要 ID 兼职；UUID 不依赖时钟，将来多端同步（另案）不背时钟漂移的包袱。

## 七、类型参数总表（参考）

| 类型           | content                   | properties 参数                      | 默认         |
| -------------- | ------------------------- | ------------------------------------ | ------------ |
| heading        | 标题文本                  | level（1-6）                         | 1            |
| paragraph      | 正文（markdown 行内语法） | —                                   | —           |
| list           | —                        | ordered、tight                       | false / true |
| list_item      | —                        | checked（None=非任务项）             | None         |
| blockquote     | —                        | —                                   | —           |
| callout        | —                        | emoji、kind                          | 💡 / note    |
| super_block    | —                        | layout（row/col）                    | row          |
| table          | 表格源码                  | —                                   | —           |
| code_block     | 代码                      | language                             | plaintext    |
| math_block     | LaTeX                     | —                                   | —           |
| diagram        | 图示源码                  | engine                               | mermaid      |
| thematic_break | —                        | —                                   | —           |
| image          | —                        | alt、width、caption；ref_id=资产哈希 | —           |
| audio / video  | —                        | 同 image                             | —           |
| file           | —                        | name；ref_id=资产哈希                | —           |
| iframe         | —                        | —；ref_id=URL                       | —           |
| query_embed    | 查询语句                  | —                                   | —           |
| document_ref   | —                        | —；ref_id=doc_id                    | —           |
| database_ref   | —                        | —；ref_id=视图 ID（占位）           | —           |

叶子块之间的类型互转是单块 Update（参数按上表补默认值）；叶子转容器（「转成引用块」）是结构操作——新建容器块 + 把原块 Move 进去，由客户端编排成操作组合。

## 八、思源块模型对照（参考）

| 思源                                                                | Wem                        | 差异说明                                           |
| ------------------------------------------------------------------- | -------------------------- | -------------------------------------------------- |
| NodeDocument 根块                                                   | 文档行                     | 不做根块，标题不存两份                             |
| Paragraph / Heading / CodeBlock / MathBlock / Table / ThematicBreak | 同名同义                   | heading 同为叶子；思源另存语义父级做换算，我们派生 |
| List / ListItem + 任务属性                                          | list / list_item + checked | 同构                                               |
| Blockquote / Callout（参数在 AST 字段）                             | 同名（参数在 properties）  | 同构                                               |
| SuperBlock                                                          | super_block                | ::: 围栏（Pandoc fenced divs）                     |
| NodeBlockQueryEmbed                                                 | query_embed                | content 存查询，动态渲染                           |
| IFrame / Video / Audio                                              | 同名                       | 同构                                               |
| NodeHTMLBlock                                                       | —                         | 暂缓（渲染需 sanitize，iframe 已覆盖嵌入）         |
| Tabs / Mindmap / CustomBlock                                        | —                         | 私有能力，不引入                                   |
| IAL 属性系统（{: k="v"}）                                           | properties + custom-*      | 可查询属性进属性派生表                             |
| ID = 时间戳+随机；updated 向父级传播                                | UUID；modified 不传播      | created 独立成列，不依赖时钟                       |

## 设计精华

模型只立三个事实：父是谁、排第几、内容是什么。这一篇所有例子反复验证的是同一件事——折叠区间、AI 的重写范围、导出顺序、大纲，全部都是从这三个事实**算出来**的，没有一份派生物落库。给派生物留位置（大纲父级列、全文档排序键），就是在给「两份数据不一致」这种 bug 预留床位。
