# VSCode 界面与状态

## 两层页面

插件先进入当前工作目录的启动页：

- 顶部显示 Wem、daemon 状态和「本地模式」；
- 中间显示当前目录、新建会话按钮和会话列表；
- 每条会话显示标题、消息数和更新时间，点击进入，悬停可删除。

进入会话后，侧栏从上到下分四层：

```mermaid
flowchart TB
    toolbar["会话栏<br/>返回 / 标题 / 新建 / 压缩"]
    messages["对话流<br/>用户 / 回复 / 思考 / 工具 / 错误"]
    interrupt["中断层<br/>审批 / 提问"]
    composer["输入层<br/>模型 / 思考 / 用量 / 发送"]

    toolbar --> messages --> interrupt --> composer
```

会话栏保持一行，不在侧栏里复刻桌面端的多栏布局。模型和思考档位放在输入框下方，用户写完内容后可以顺手切换；上下文用量只显示百分比，详细数据留给状态页。图标使用 `@vscode/codicons`，操作按钮默认图标化，文字留给状态和内容。

## 状态归约

`chatState.ts` 只维护当前观察的会话：

| 状态 | 来源 |
|---|---|
| `sessionId` | 会话创建、切换或恢复 |
| `entries` | 历史消息与运行时事件 |
| `queuedInputs` | `input_queued` |
| `pendingApproval` | `permission_required` |
| `pendingQuestions` | `user_question_required` |
| `usage` | `usage` |
| `streaming` | 本地提交置 true，`run_settled` / `error` 置 false |

事件处理按 session id 过滤，插件只更新当前视图；切换会话时重新拉取历史并丢弃旧状态。

## 输入与排队

提交后输入框立即清空，会话进入等待态；用户消息不本地插入。收到 `input_queued` 时显示排队项，收到 `input_claimed` 时移除排队项并把文本转成正式用户消息。

这保证两种场景一致：

| 场景 | `input_queued` | `input_claimed` |
|---|---|---|
| 空闲发送 | 短暂进入账本 | 马上转成用户消息并开跑 |
| 忙时输入 | 留在排队区 | 上一轮达到投递边界后转成用户消息 |

输出默认跟随底部；用户向上滚动时暂停跟随并显示「最新」按钮，点击或滚回底部后恢复跟随。助手回复悬停时提供复制按钮；思考内容默认折叠，工具调用以时间线形式弱化展示。

## 审批与提问

审批卡显示工具名和风险说明，动作只有「允许一次」和「拒绝」。不提供「始终允许」快捷按钮：要沉淀规则就走权限配置，凭一条摘要做长期授权靠不住。

`ask_user` 使用同一中断层。单选题用 radio，多选题用 checkbox，并自动追加「其它…」自由输入。提交时按问题 id 组装答案，再调用 `session.resolve_question`。

## 主题与可读性

界面全部使用 VSCode 提供的主题变量：

| UI 元素 | 变量 |
|---|---|
| 侧栏背景与文字 | `--vscode-sideBar-*` |
| 输入框 | `--vscode-input-*` |
| 按钮 | `--vscode-button-*` |
| 错误 | `--vscode-errorForeground` |
| 代码块 | `--vscode-textCodeBlock-background` |
| 边框 | `--vscode-panel-border` |

亮色、暗色和高对比主题不需要插件自己判断。用户消息用轻微的品牌色底，助手回复用低对比内容底，工具调用折叠展示；窄侧栏中所有长路径和参数都可截断，正文可换行。

## 键盘行为

| 键 | 行为 |
|---|---|
| Enter | 发送 |
| Shift+Enter | 换行 |
| Esc | 停止当前运行 |

选区右键动作把引用块连同默认问题预填进输入框，回车即发送，不代用户直接发出（`extension.ts` 的 `sendWithSelection` 走 `pushPrefill`）。输入历史、@ 引用和 / 命令提示尚未实现。
