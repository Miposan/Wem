# 路线图

设计定了目标形态，落地按「先把地基做正、再叠功能」排四期，每期结束都是可发布状态。这一篇列每期的范围、文件级的任务分解、验收标准和风险，以及与思源功能面的对照。

## 一、四期总览

| 期 | 主题 | 交付后能做什么 |
|---|---|---|
| 一 | 模型与操作地基 | 任意嵌套结构 + 事务 + 内核撤销 + 双端实时 + AI 读写 |
| 二 | 查询面 | 引用反链 + 属性查询 + 中文搜索 |
| 三 | 资源与互操作 | 图片附件 + markdown 进出 + 历史快照 |
| 四 | 产品功能 | 图示渲染 + 模板 + 日记 + 嵌入块 |

每期结束系统都是完整的——不存在「半个块模型」这种中间态，也不允许「先上线平铺、后台慢慢切」的双轨期。

## 二、第一期：模型与操作地基（本次重构主体）

### 任务分解（依赖顺序，后面的踩在前面之上）

**1. 协议字段**（wem-protocol：knowledge.rs、rpc.rs）
- Block：加 parent_block_id、sort 改 position、删 indent；BlockType 加 diagram；
- RPC 常量：blocks.transaction / undo / redo / undo_state；删 blocks.replace_all（已删）；
- 通知常量：knowledge.transaction。
- 这是一切的前提，前后端一批提交。

**2. 表结构与迁移**（wem-core：repo/schema.rs、knowledge/storage/sqlite/）
- knowledge_blocks 新结构（外键、索引）；删 block_tree_index；
- assets 两张表建好（空表，第三期填功能）；
- user_version 迁移：拷数据 + indent 栈算法重建父子 + position 重生成 + 派生表全量重算；
- tree_index.rs 退役（算法迁进迁移代码，表删除）。

**3. 原子操作 + 容器校验**（wem-core：knowledge/storage/sqlite/blocks.rs 重写为 ops.rs）
- 四操作的执行语义（编辑管道一篇第三节逐条）；
- 容器规则表 + 防环校验；
- 派生表维护点矩阵（存储一篇第五节）；
- position 生成改造：查询范围从 doc 收窄到 (doc_id, parent)。

**4. 事务管道 + 撤销 + 广播**（wem-core：knowledge/storage/，新增 transaction.rs、undo.rs）
- 事务执行器（单写者、错误路径矩阵）；
- 逆操作生成（四规则）；撤销栈（64 条、按文档分栈、跨文档联动、失效规则、ID 复用）；
- StoreEvent 收敛为 Transaction 变体；daemon broadcaster 转发 knowledge.transaction 通知（排除发起连接）。

**5. RPC 层**（wem-daemon：ws/knowledge_rpc.rs）
- 单操作薄包装（create/update/move/delete → 一个操作的事务）；
- blocks.transaction / undo / redo / undo_state 全量接线。

**6. AI 通道**（wem-core：agent/tools/knowledge_ops.rs 重写）
- 投影（行文法 + 类型标记表）；
- 六件工具 + document_replace_section + markdown 参数路径（依赖内核 markdown 解析器——第三期的解析器在第一期先出最小版：段落/标题/列表/代码四类，够 AI 写内容用）；
- 错误码三类与自纠提示。

**7. 编辑器接入**（wem-web：components/editor/）
- 组树对齐（后端字段补齐，buildBlockTree 直接工作）；
- 广播增量应用（ops → 本地树更新 + 光标锚定算法）；
- UndoStack 下线，撤销走内核（防抖合并保留客户端）。

### 验收清单

- [ ] 编辑器建任意嵌套（callout 套 list、blockquote 套 code），内核拒绝非法容器组合（错误信息可读）；
- [ ] 回车 / 退格 / 拖拽 / 缩进全走事务：一个动作一次撤销，撤销粒度正确；
- [ ] 撤销重做在内核：两个窗口各自撤销不串栈，AI 改动一步撤回，撤销 Delete 恢复原块 ID（引用不断）；
- [ ] 双窗口同文档：一边改另一边增量刷新，光标不动，断线重连 refetch 对齐；
- [ ] agent 投影读 → 锚点改：改动实时出现在编辑器且带 agent 标记；子树替换一步完成可一步撤销；
- [ ] 旧库迁移：块全在、缩进嵌套重建为真实父子、顺序不变（迁移测试样例断言）；
- [ ] 编译零警告、全量测试过、TUI/web/daemon 三端联调通过。

## 三、第二期：查询面

任务：引用解析器 + refs 差集维护（编辑管道挂钩子）；反链面板 RPC + 前端面板；失效检测查询；attributes 维护 + blocks.by_attribute；FTS external content + jieba tokenizer 重建；搜索 RPC 参数（关键词 + 表达式前缀 + SQL 逃生门）。

验收：正文写 ((id "锚文本")) 反链面板即时出现；删被引块引用处显示失效；中文按词搜索有相关性排序；custom- 属性按值查块；表达式和 SQL 逃生门各有一个测试用例。

## 四、第三期：资源与互操作

任务：assets 上传链路（整块 + 分块 RPC）；asset_refs 维护；未引用反连接 + 清理命令；markdown 导出遍历器 + 导入解析器（完整版：全类型 + 嵌套容器）+ Obsidian 预处理规则表；文档快照（触发、格式、恢复、保留策略）；维护命令（重建派生表、清孤儿资产、缺失检查）。

验收：图片粘贴去重（同图二贴不新增文件）；未引用资产一键清理（确认态）；Obsidian 目录整树导入（wiki 链接、附件归位、frontmatter 转 tags）；误删文档从快照恢复且块引用不断；快照往返（导出再恢复）逐字段无损。

## 五、第四期：产品功能

任务：diagram 渲染器注册表（mermaid 起步：前端按 engine 找渲染器，未识别显示源码）；模板（文档模板复制块树）；日记（按日期模板建文档）；嵌入块（query embed，SQL 逃生门是前置）。

验收：AI 写 mermaid 源码前端渲染成图，改源码图跟着变，撤销一步回滚；模板建文档块树完整；嵌入块渲染查询结果。

## 六、与思源功能面的对照

调研把思源的 700+ 个 API 端点分了三档（temp/siyuan 的 kernel/api/router.go 是全量路由表），Wem 的取舍：

| 档 | 思源的能力 | Wem 的处置 |
|---|---|---|
| 内核必需 | 文档树、事务管道、块读写、属性、反链、搜索、资源、历史 | 全部纳入四期，模型重做，功能对齐 |
| 产品功能 | 模板、闪卡、数据库视图（AV）、导入导出全家、图谱、同步 | 模板 / 日记 / 嵌入块第四期；导入导出第三期；闪卡、AV、图谱、同步不在本次规划 |
| 生态外围 | 插件系统、集市、AI 客户端、OCR、发布、加密笔记本、多工作区 | 不做 |

两处刻意落后：数据库视图（AV）是它最大的单体（50 多种事务操作、独立 JSON 状态机），等真实需求；同步是已识别方向、另案设计，本组不含。

## 七、Loro 代码的处置

同步另案期间，loro_backend.rs / persistence.rs 保持在 feature 关闭状态不动（cfg 排除在编译之外，不影响构建、不产生警告）。同步设计启动时按新模型（邻接树 + 每块 position 字段）重写或删除——Loro 的 MovableTree 结构与邻接树一一对应，届时重写的心智负担不大；现在提前重写等于押注一个未定的同步设计。

## 八、风险与对策

| 风险 | 对策 |
|---|---|
| 编辑器改造体量（Commands 近千行、乐观更新与撤销耦合深） | 分三批可回退：组树对齐（小）→ 广播增量应用（中）→ 撤销下线（换内核，对齐防抖语义） |
| 迁移正确性 | 算法与现有 tree_index 同源；同一批样例双向验证（旧算法推导 = 迁移结果） |
| 投影格式漂移 | 行文法进 wem-protocol 文档注释，当协议对待；变更走协议版本 |
| 内核 markdown 解析器第一期最小版不够 AI 用 | 最小版覆盖段落/标题/列表/代码（AI 写作 90% 的形态）；复杂类型 AI 用显式 block_type 逐块插 |
| 事务广播让前端复杂化 | 应用算法收在一个模块（apply_ops），编辑器各组件只订阅树变化 |

## 设计精华

四期排的不是功能优先级，是依赖深度：模型不立，操作无立足；操作不正，撤销和广播都是补丁；管道不通，客户端接得越早返工越多。判断一期切分是否正确，看它的验收清单能不能独立演示——每一期结束时，用户手里的系统都是完整可用的，只是能力面比上一期宽一圈。
