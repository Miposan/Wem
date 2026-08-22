# Wem 设计文档

每篇一个域，头部带状态行（定稿/草案 + 日期）。约定：实现与文档冲突时，要么改实现要么改文档并注明原因；重写历史的重构发生时同步更新对应文档。

## 体系

| 文档 | 域 | 状态 |
|---|---|---|
| protocol.md | 协议层（消息模型/事件流/RPC/配置契约） | 定稿 |
| daemon.md | 服务形态（进程模型/生命周期/鉴权/热重载） | 定稿 |
| chat-room-model.md | 会话模型（群聊容器/事件流真相） | 定稿 |
| context-manager.md | 上下文管理（组装/验证/压缩/计量） | 定稿 |
| agent-loop.md | 执行引擎（turn 生命周期/工具管线/取消） | 待写 |
| provider.md | 模型接入（三协议/compat/模型发现） | 待写 |
| tools-and-permissions.md | 工具系统 + 权限引擎 | 待写 |
| persistence.md | 事件溯源存储（sqlite/派生/恢复） | 待写 |
| knowledge.md | 知识库（block/Loro/文档视图） | 待写（吸收 block-flat-storage-design 草案） |
| tui.md | 终端客户端（事件循环/渲染管线/交互） | 待写 |
| web.md | Electron 桌面端 | 待写 |

调研笔记（输入材料，不进体系）：multi-client-architecture.md、pi-agent-design-notes.md。
