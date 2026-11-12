# 编辑信任：快照、回退与审查

agent 修改文件后，用户需要确认两件事：

- 改了什么；
- 能不能退回修改前。

工具结果中的 diff 解决第一件事。编辑快照解决第二件事。

```mermaid
flowchart LR
    edit["编辑落盘前"] --> snapshot["保存文件原文"]
    snapshot --> write["应用修改"]
    write --> diff["返回 diff"]
    diff --> review["用户查看"]
    review --> rewind["/rewind 恢复快照"]
    rewind --> undo["恢复前再存当前状态"]
```

## 一、快照什么时候创建

`apply_patch` 和 `file_write` 在写入既有文件之前调用 `ToolResources.snapshot`。

同一轮内：

- 第一次编辑某个文件时创建一个快照点；
- 同一文件再次编辑不重复保存；
- 快照保留的是这一轮开始前的原文。

新建文件没有原文，不进入快照。删除文件在执行删除前保存原文。

快照点与一个 AgentLoop 实例对应。一个 Run 开始新实例，因此快照粒度是“这一轮 agent 操作”，不是单次工具调用。

## 二、存储格式

快照保存在会话数据目录：

```text
<data_root>/sessions/<session_id>/snapshots/<point_id>/
    manifest.json
    f0
    f1
```

`point_id` 由毫秒时间戳和短随机后缀组成，可以按时间排序。

`manifest.json` 记录：

```json
{
  "created_at": "...",
  "files": [
    {
      "path": "/absolute/path/to/file",
      "stored": "f0",
      "size": 1234
    }
  ]
}
```

原文存成 `f0`、`f1`，不按原路径建目录。这样可以避开非法文件名、同名文件和路径长度问题；manifest 保存恢复目标。

快照属于会话附属数据，不写进消息历史。会话销毁时随会话数据目录清理。

## 三、恢复

恢复一个快照时：

1. 读取 manifest；
2. 对每个文件读取保存的原文；
3. 目标目录不存在时重新创建；
4. 覆盖写回原路径。

恢复前先把当前文件状态另存为一个新快照点。因此“执行回退”本身也可以再次回退。

```mermaid
sequenceDiagram
    participant U as 用户
    participant S as Session
    participant P as SnapshotStore
    participant FS as 文件系统

    U->>S: rewind(point)
    S->>P: 保存当前状态为新快照
    S->>P: 读取目标快照 manifest
    loop 每个文件
        P->>FS: 写回原文
    end
    S-->>U: SystemNotice
```

## 四、文件回退与对话回退

系统有两种回退入口：

| 操作 | 作用 |
|---|---|
| 纯文件快照回退 | 只恢复文件，不截断对话 |
| 统一回退 | 恢复绑定快照中的文件，同时截断对话到指定用户消息 |

统一回退使用 `RewindPoint`。一个对话回退点可以绑定一个快照点；恢复时先恢复文件，再追加 `Rewound` 事件。

`Rewound` 只追加，不删除旧事件。后续派生历史时，目标之后的事实被遮蔽。

统一回退开始前要求：

- 会话空闲；
- 没有排队输入；
- 没有待处理审批或提问；
- 没有运行中的后台任务；
- 没有未释放子 Agent；
- 回退点不会拆开 `tool_use` 与 `tool_result`。

任一条件不满足就拒绝回退，避免对话和文件状态各退回一半。

## 五、当前界面

TUI 的 `/rewind`：

1. 拉取可回退点；
2. 展示时间和摘要；
3. 回车执行统一回退；
4. 服务端通过 `SystemNotice` 报告恢复结果。

服务端 RPC：

```text
session.snapshots
session.rewind
session.rewind_points
session.rewind_conversation
```

## 六、改动审查

当前编辑结果已经包含行级 diff，TUI 和编辑卡片可以直接展示。

hunk 级“接受一部分、退回另一部分”尚未实现。它需要：

- apply_patch 记录每个 hunk 的应用位置；
- 协议返回结构化 patch；
- VSCode 原生 diff 视图展示逐 hunk 操作；
- 用户退回某个 hunk 后，向模型回灌结果。

这部分属于后续增强，不影响当前整文件快照恢复。

## 七、边界

编辑快照不替代 Git：

- 不提交；
- 不创建分支；
- 不管理远端；
- 不做完整版本历史。

它只保存 agent 实际编辑过的文件原文，用于当前会话内的快速恢复。仓库级历史仍由用户和 Git 管理。
