# 跨语言类型生成

## 生成什么

Rust 协议类型是唯一来源。`wem-protocol` 通过 `ts-rs` 生成 TypeScript 类型和 RPC 常量，Web 与 VSCode 各保留一份生成副本；两端运行时仍独立实现。

生成内容包括：

- `AgentEvent`、`Message`、权限、会话快照与 App 协议类型；
- `rpcMethods` 与 `rpcNotifications` 常量表；
- 生成文件头标记来源，生成物不手改。

## 命令

```powershell
cd L:\CCSpace\Wem\wem-rs
.\scripts\gen-ts.ps1
```

检查生成物是否漂移：

```powershell
.\scripts\check-ts.ps1
```

## 防漂移

- 类型定义新增、删除或改字段后必须重新生成；
- Web / VSCode 的 TypeScript 检查必须通过；
- `check-ts.ps1` 重新生成后要求 Git diff 为空；
- 手写 UI 专属类型可以存在，但线上协议形状必须从生成类型导入或 re-export。
