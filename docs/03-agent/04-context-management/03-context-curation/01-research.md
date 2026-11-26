# 上下文裁剪研究：历史选择与尾部增长控制

本文保留调研证据；压缩的正式方案以 `02-design.md` 为准，第四、五节的设想不再逐条维护。

长任务里，上下文增长来自两种不同问题：

- 历史越来越长，旧工具结果、失败探索和已完成任务仍被重复携带；
- 每一步不断产生新内容，尾部即使没有超过窗口，也会持续抬高后续请求成本。

本文把它们拆成两个研究课题：

1. **历史压缩**：压缩发生时，先用打分和选择筛出重要内容，减少对生成式摘要的依赖；
2. **尾部压缩**：在每个 Step 的写入边界治理新尾部，降低上下文增长斜率。

两个课题共享完整事件日志、原子工作单元、JEV 判断和 artifact 归档，但触发频率、处理对象和风险不同。

## 一、两个课题的边界

| 维度 | 历史压缩 | 尾部压缩 |
|---|---|---|
| 要解决的问题 | 已积累历史太大 | 新内容持续推高每一步输入 |
| 处理对象 | 已变旧的完整任务段、工具轮和对话 | 最近新增、尚未处理的尾部 |
| 触发时机 | 预算阈值、阶段边界、未处理块达到上限 | 每个 Step 观察，低频执行 |
| 主要动作 | 打分、选择原文、归档、组摘要 | 去重、裁剪、外置、固定小块 |
| 关键收益 | 降低峰值和长期历史体积 | 降低每一步上下文面积 |
| 关键风险 | 丢失跨轮因果和重要证据 | 反复改写导致 cache miss 和近期任务不连续 |
| 合适频率 | 低频 | 每步评估，按阈值提交 |

历史压缩关注“哪些过去还值得留下”。尾部压缩关注“这一步新增的内容以什么形态留给后续”。

```mermaid
flowchart LR
    log["AgentEventLog<br/>完整历史"]
    tail["新尾部"]
    hot["Hot<br/>最近任务原文"]
    historical["历史压缩<br/>低频打分与选择"]
    warm["Warm<br/>固定压缩块"]
    cold["Cold<br/>artifact 与索引"]
    context["ModelContext"]

    tail --> hot
    log --> historical
    hot --> historical
    historical --> warm
    historical --> cold
    hot --> context
    warm --> context
    cold -. "按需检索 / 回取" .-> context
```

## 二、现有证据

### 长上下文并不等于有效上下文

- [Lost in the Middle](https://arxiv.org/abs/2307.03172) 发现相关信息位于长上下文中部时，模型性能明显下降。
- [RULER](https://arxiv.org/abs/2404.06654) 表明模型声明的上下文长度与实际有效长度存在差距。

这两项结果支持限制模型实际携带的上下文，而不是只依赖更大的窗口。

### 工具 observation 适合直接裁剪

[The Complexity Trap](https://arxiv.org/abs/2508.21433) 在 SWE-bench Verified 上比较了 observation masking 和 LLM 摘要。作者报告：

- 简单 masking 相对完整上下文可将成本减半；
- 解决率与 LLM 摘要相当，部分配置略高；
- 混合策略进一步降低了成本。

这说明工具 observation 不一定需要生成式摘要。先判断“还需要吗”，再决定保留、归档或摘要，可能更便宜。

### 长任务需要显式管理上下文

- [Context-Folding](https://arxiv.org/abs/2510.11967) 在子任务结束后折叠中间轨迹，只保留结果摘要。该工作目前是 preprint。
- [TRACE](https://arxiv.org/abs/2608.06503) 的初步实验发现，递归压缩会削弱最近交互的影响，造成被阻塞动作、重复探索和运行间不稳定。该工作目前是 preprint。
- [CompactionBench](https://doi.org/10.20944/preprints202611.0780.v1) 分析了生产 coding agent 的压缩行为，并提出异步、渐进、可索引摘要来减少关键路径延迟和缓存破坏。该工作目前是 preprint。

这些工作共同指出：压缩内容的选择、执行时机和缓存影响与压缩率同样重要。

### JEV 适合作为判断层

TypeSafe 官方文档把 JEV 定义为 System One 决策模型：

- 输入 state 和类型化问题；
- 输出 Choice、Score、Noul 等结构化结果；
- 不生成自由文本；
- 同一请求中的多个问题可以并行判断。

官方入口：[TypeSafe Docs](https://docs.typesafe.ai/introduction)。

现有围绕 JEV 的上下文文件夹分别验证了不同部分：

#### [jev-gc](https://pypi.org/project/jev-gc/0.1.0/)

- 确定性规则处理 pin、错误、最近内容和零输出；
- 只把模糊 span 交给 JEV；
- JEV 只返回分数、置信度和固定选项；
- 内容分为 HOT、WARM、COLD，进入 COLD 时保存不可变快照；
- 提供冷索引和 rehydrate；
- JEV 超时、失败或置信度不足时保持原层级；
- 完整历史不硬删除。

它的文档同时明确说明：当前的 token 节省统计没有比较 prompt cache 命中，因此不能直接证明 API 成本下降。

#### [hermes-jev-compact](https://pypi.org/project/hermes-jev-compact/0.1.1/)

- 只处理保护尾部之前的陈旧工具调用；
- tool call 和 tool result 作为原子单元；
- 对每个单元询问“调用还有用吗”“完整结果还有用吗”；
- 处理动作只有 keep、截断结果、移除整组；
- 保护系统消息、最近尾部和未完成工具调用；
- 输出必须通过配对、重复和顺序校验；
- 缩减不足 25% 时回退到确定性处理；
- JEV 失败或低置信度时失败开放。

#### [Pi JEV compaction](https://pi.dev/packages/@dereknex/pi-jev-compaction)

- 只裁剪工具调用和结果；
- 用户消息、assistant 回复、thinking 和消息顺序保持原文；
- 决策写入 append-only ledger，原始会话文件不被修改；
- 默认在上下文使用达到 60% 时触发；
- 默认冷却 8k token，保留最近 6 条消息；
- 缩减不足 25% 时不提交；
- API 失败时回退到宿主原有压缩。

#### [jevmem](https://github.com/illescasDaniel/jev-mem)

- 面向跨会话长期记忆；
- 向量检索先粗筛，JEV 再精判；
- 无关任务可以不注入记忆；
- 支持本地兼容判断模型，但文件夹文档明确说明本地模型需要重新校准阈值，筛选质量通常弱于 hosted JEV；
- 不是当前会话尾部压缩器。

这些实现共同采用一个结构：

```text
代码负责规则、边界和安全
JEV 负责模糊判断
执行器负责截断、归档或摘要
```

这些文件夹用于验证机制，不应直接视为 Wem 的运行时依赖。Wem 需要把判断接口、决策账本、归档和执行动作映射到自己的 Session、AgentRuntime 和 ModelContext。

## 三、成本基准

JEV 本身不生成摘要，因此成本必须拆开：

\[
C_{\text{total}}
=
C_{\text{rule}}
+C_{\text{judge}}
+C_{\text{reduce}}
+C_{\text{cache}}
+C_{\text{risk}}
\]

其中：

- `C_rule`：确定性去重、pin、大小判断，接近 0；
- `C_judge`：JEV 输入成本；
- `C_reduce`：小模型摘要或确定性截断；
- `C_cache`：改写上下文导致的 cache miss；
- `C_risk`：误删或误压缩造成的额外调用和任务退化。

第三方路由当前给出的 JEV 量级约为：

- 输入 `$0.042/M token`；
- 输出 `$0 token`。

这是第三方价格，不是 TypeSafe 的正式报价。按该量级：

| JEV state | 单次输入成本 |
|---:|---:|
| 2k | 约 $0.000084 |
| 10k | 约 $0.00042 |
| 25k | 约 $0.00105 |
| 100k | 约 $0.0042 |

JEV 的金额通常不是主要瓶颈；网络延迟和错误判断更重要。多个问题对同一 state 批量判断时，状态读取通常比问题数量更影响成本。

`jev-gc` 的公开 benchmark 在 Fake Jev、无网络条件下测得约 96 微秒/span 和低毫秒级 `build_context`。这些数字只说明本地编排开销，真实 JEV 网络调用仍需单独测量。

## 四、课题一：历史对话如何选择式压缩

### 研究问题

> 对历史工具轮和任务段做类型化打分与选择，能否在相同或更好的任务成功率下，替代大部分生成式摘要？

### 待验证假设

**H1：工具 observation 适合选择，不适合统一生成摘要。**

高分工具结果保留原文，低分结果归档或保留指针；只有多个工具轮共同形成结论时才生成组摘要。

**H2：用户要求、错误、架构决策和未完成工具轮必须 pin。**

这些内容的重要性不能只依赖当前问题相关性。某个早期错误可能在多个步骤后才成为关键证据。

**H3：选择之后仍需要少量结构化摘要。**

打分只能决定“保留什么”，不能自动形成“为什么这样做”“哪条证据支持哪个结论”。跨轮状态仍需一段紧凑的任务检查点。

### 处理单元

历史不能按单个 Message 随意做 top-k。建议按以下原子单元处理：

| 单元 | 边界 |
|---|---|
| 用户轮 | 用户消息及其后续执行序列 |
| tool pair | assistant 的 tool call 和紧随其后的全部 tool result |
| 子任务 | 从计划到结果的一段连续执行 |
| 文件/命令观察 | 单个大结果及其后续引用 |
| 结构化事实 | 决策、约束、未解决错误、下一步 |

选择结果必须保持：

- tool call 与 result 配对；
- 同一轮的多个结果不拆分；
- 保留下来的消息相对顺序不变；
- 最新用户目标和未完成工作不丢失。

### 判断问题

JEV 不返回单一的“重要性”总分，而是回答多项原子问题：

```text
这个单元与当前目标相关吗？
它是否包含尚未解决的事实或错误？
它的完整原文是否仍被后续步骤引用？
它是否已经被更新的结果取代？
它可以安全地只保留 artifact 指针吗？
```

代码再组合概率和置信度，得到处理动作：

| 动作 | 场景 |
|---|---|
| `keep_verbatim` | 当前任务、精确证据、错误、代码片段 |
| `keep_excerpt` | 大工具结果中只有少数行重要 |
| `keep_artifact_ref` | 原文有价值，但后续可按需读取 |
| `fold_into_summary` | 多个已完成单元只留下任务状态 |
| `drop_from_prompt` | 已被取代或重复，完整历史仍保留 |

### 预算分配

设单元 `i` 的 token 大小为 `k_i`，选择价值为 `v_i`，是否保留为 `x_i`：

\[
\max \sum_i v_i x_i
\quad
\text{s.t.}
\quad
\sum_i k_i x_i \le B
\]

工程上不需要精确求解背包。先分配固定预算：

1. 最新用户目标和未完成工作；
2. 最近对话尾部；
3. 错误、约束和当前计划；
4. 高相关历史原文；
5. artifact 指针；
6. 组摘要；
7. 其他内容移出下一轮 prompt。

### 何时需要摘要

摘要只承担选择无法表达的内容：

- 多个步骤之间的因果链；
- 已完成子任务的最终结果；
- 架构决策及理由；
- 尚未解决的冲突；
- 当前计划的变化。

不应对每个工具结果单独生成摘要。

## 五、课题二：尾部如何抑制增长

### 研究问题

> 在不增加 Step 数的前提下，怎样的尾部处理规则能降低累计输入面积，同时不破坏近期任务连续性？

设每个 Step 平均新增 `n` token，每 `x` 个 Step 形成大小 `B=xn` 的未处理块，处理一次后压缩块大小为 `M`：

\[
\text{长期增长斜率} \approx \frac{M}{x}
\]

保持相同调用次数 `N` 时，累计输入面积：

\[
S=\sum_{t=1}^{N}L_t
\]

主模型输入成本近似为：

\[
C_{\text{main}}
=bS+(a-b)M_{\text{new}}
\]

其中：

- `a`：cache miss 输入价格；
- `b`：cache hit 输入价格；
- `M_new`：新进入主模型的 token。

单块尾部处理的经济条件：

\[
\boxed{
B H b
-
M\left[a+(H-1)b\right]
-
C_{\text{judge}}
-
C_{\text{reduce}}
-
R
>0
}
\]

`H` 是该块原本还会被携带的次数。公式结果不大于 0 时，该块不处理。

### 尾部窗口

建议保留三段：

| 区域 | 内容 | 处理 |
|---|---|---|
| Pinned | 最新用户目标、当前计划、错误、未完成工具轮 | 永不自动压缩 |
| Hot | 最近 20k～50k token 的原文 | 保持连续性 |
| Warm | 离开 Hot、尚未归档的内容 | JEV 判断，选择或摘要 |

更旧的固定压缩块进入 Cold。Cold 仍然可以从 artifact 或索引回取。

### 每 Step 做什么

每个 Step 都可以运行廉价检查，但不一定每次都改写上下文：

1. 追加新单元；
2. 标记 pinned；
3. 去重；
4. 将超大工具输出外置；
5. 更新 Hot 和未处理 tail 的 token 数；
6. 满足条件时启动一次 JEV 判断。

### 何时执行压缩

建议使用组合触发：

- 上下文达到预算的 60%；
- 未处理尾部达到 50k～100k；
- 距离上次处理新增 8k～20k token；
- 预计缩减比例至少 25%；
- 块剩余生命周期 `H` 足以覆盖首次 miss 和小模型成本。

每次 Step 都调用 JEV 不是默认方案。JEV 判断可以便宜，但网络延迟会进入关键路径。

### 尾部动作

| 条件 | 动作 |
|---|---|
| 最新几轮、当前错误、未完成工具 | `keep_verbatim` |
| 大测试/构建/搜索结果 | `keep_excerpt` 或 `keep_artifact_ref` |
| 重复或已被取代的 observation | `drop_from_prompt` |
| 完整子任务已完成 | `fold_into_summary` |
| 仍需精确细节 | 保留 artifact 引用 |

### 压缩块

研究候选策略：

```text
最近 20k～50k：原文
每累计 100k 未处理尾部：
    先由规则和 JEV 剔除非必要内容
    再将剩余内容整理成 5k～10k 固定块
```

该策略的目标是把平均增长降到 `0.5k～1k token/Step`。实际压缩率必须根据 Wem 自己的工具轨迹测量，不能直接假设 95%。

已经生成的固定块不再反复摘要。只有固定块总量超过下一阈值时，才做一次二级合并。

## 六、两个课题如何组合

```mermaid
flowchart TB
    new["新 Step 内容"] --> rules["确定性规则<br/>pin / 去重 / 大小"]
    rules --> tailgate{"尾部达到处理条件？"}
    tailgate -- 否 --> hot["保留在 Hot"]
    tailgate -- 是 --> jev["JEV 类型化判断"]
    jev --> select["选择原文 / excerpt / artifact"]
    select --> reduce["固定小摘要或指针"]
    reduce --> context["下一次 ModelContext"]
    hot --> context

    old["更旧历史"] --> historygate{"历史达到阈值或阶段边界？"}
    historygate -- 是 --> jev
    jev --> archive["Warm / Cold 归档"]
    archive --> coldindex["关键词与 artifact 索引"]
```

### 责任划分

**TailCurator**

- 每 Step 运行；
- 只看新增单元和 Hot 边界；
- 做 pin、去重、大小判断、artifact 外置；
- 满足阈值时触发 JEV；
- 不重写历史，不反复处理固定块。

**HistoricalCompactor**

- 低频运行；
- 对旧任务段和工具轮做打分、选择和组摘要；
- 把结果投影成新的 Warm 块；
- 保持 append-only 决策记录；
- 支持之后的 rewind、审计和 rehydrate。

两者共享：

- `AgentMessageLog`；
- JEV 判断接口；
- tail decision ledger；
- artifact store；
- cold index；
- cache hit/miss 统计。

## 七、实验设计

### 基线

至少比较以下策略：

1. 完整上下文；
2. 当前“摘要 + 保留尾部”；
3. 仅 JEV 选择，不生成摘要；
4. 选择 + 确定性截断和 artifact；
5. 选择 + 小模型组摘要；
6. 不同尾部频率和压缩率。

当前实现的默认策略是一条压缩线（预算的 85%）、机械压缩优先，LLM 摘要保留最后 4 条消息（`ContextPolicy::compact_keep_tail`）。研究仍需验证：摘要的保留尾部按消息条数切分，是否该换成按原子工作单元和 token 预算切分。

### 固定变量

- 初始上下文 `200k`；
- 每 Step 平均新增 `10k`；
- 任务和 Step 数相同；
- 相同模型和工具；
- 比较实际 cache hit、miss 和成本。

### 长任务矩阵

| 变量 | 取值 |
|---|---|
| 总 Step 数 | 10 / 20 / 40 / 100 / 200 |
| 尾部处理频率 | 每 1 / 2 / 5 / 10 Step |
| 压缩率 | 20% / 50% / 90% / 95% |
| 触发阈值 | 50% / 60% / 75% / 85% |
| 冷却 | 8k / 20k / 50k |
| JEV state | 2k / 10k / 25k |
| 判断方式 | deterministic / hosted JEV / local decision model |

### 指标

任务质量：

- pass rate / solve rate；
- 与完整上下文基线相比的失败案例；
- 额外 Step 数；
- 重复文件读取、重复命令和重复搜索次数；
- 同一任务多次运行的方差。

成本：

- `Σ L_t`，累计上下文面积；
- uncached input tokens；
- cached input tokens；
- prompt cache hit ratio；
- JEV 调用数和延迟；
- 摘要模型 tokens 和延迟；
- total API cost；
- 端到端完成时间。

恢复与审计：

- false eviction rate；
- rehydrate 成功率；
- decision ledger 可解释性；
- rewind 后能否重建相同视图；
- cold index 大小和检索延迟。

### 防回归方法

1. 离线重放真实 AgentMessageLog；
2. 从相同环境状态开始，对比完整上下文和裁剪上下文的后续轨迹；
3. 对每个裁剪事件做 paired continuation，观察下一条 action 是否改变；
4. 线上先用 shadow 模式生成决策但不应用；
5. 通过门槛后再进入小比例 A/B。

只比较 token 数不够。必须同时看 cache、行为稳定性和任务成功率。

## 八、待回答的问题

1. Wem 的真实轨迹里，工具 observation 占上下文增长的多大比例？
2. 单独打分选择能否把旧历史压到目标预算，还是必须保留组摘要？
3. JEV 应使用 hosted、local compatible model，还是确定性规则就足够？
4. 100k 尾部块在 Wem 的实际可压缩率是多少？
5. 固定块 `5k`、`10k`、`20k` 中，哪一种成功率/成本最好？
6. 每 Step 的轻量规则能否独立处理大部分内容，把 JEV 限制在低频事件？
7. prompt cache 在哪些压缩动作后真正失效？
8. 何时应创建子 Agent 代替尾部压缩？

## 九、当前研究判断

- 工具 observation 最适合打分、选择和归档；
- 用户目标、错误、计划和工具配对必须显式保护；
- JEV 应作为判断层，不能替代摘要生成器；
- 历史压缩适合低频选择式处理；
- 尾部压缩适合每 Step 观察、低频提交；
- 长期策略应把新内容压成固定小块，并避免反复改写；
- 任何方案都必须同时计算 token 面积、cache 命中和行为风险。
