# 跨语言类型生成

写客户端的人迟早会碰到这件事：Rust 里给协议类型加了一个字段，TypeScript 那边手抄的一份没跟着改。编译不报错，等界面拿到这条消息才发现字段对不上。跨语言类型生成把这件靠人记住的事换成跑命令：Rust 协议类型是唯一来源，由它生成 TypeScript 类型和 RPC 常量，Web 与 VSCode 各留一份生成副本，运行时仍各自实现。

## 生成什么

`wem-protocol` 通过 `ts-rs` 生成下面这些内容：

- `AgentEvent`、`Message`、权限、会话快照（`SessionSnapshot`）、上下文快照（`ContextSnapshot`）、插件协议类型；
- 知识库的块树和接口形状：`DocTree`、`BlockNode`、`Position`、`BlockChange`、`DocumentSnapshot`、`DocumentSummary`、`SearchHit`；
- `rpcMethods` 与 `rpcNotifications` 常量表；
- 每个生成文件的头部一行 `// This file was generated from wem-protocol. Do not edit manually.`，生成物不手改。

ts-rs 只认得一部分 serde 属性：改名、跳过、平铺、默认值。一个字段上出现它不认识的 serde 属性，比如 `skip_serializing_if`，那个字段上的 serde 属性就整条被忽略，生成出来的键名会是字段名。所以线上的键名和字段名不一致、或者键可以不出现的时候，`#[ts(rename)]`、`#[ts(optional)]` 要和 serde 的属性各写一遍。

两份副本分别落在 `wem-web/src/renderer/src/api/generated` 与 `wem-vscode/src/webview-ui/generated`，目录由生成脚本指定。

## 命令

```powershell
cd L:\CCSpace\Wem\wem-rs
.\scripts\gen-ts.ps1
```

检查生成物是否漂移（生成后要求 Git diff 为空）：

```powershell
.\scripts\gen-ts.ps1 -Check
```

## 防漂移

- 类型定义新增、删除或改字段后必须重新生成；
- Web / VSCode 的 TypeScript 检查必须通过；
- `gen-ts.ps1 -Check` 要求重新生成后 Git diff 为空；
- 手写 UI 专属类型可以存在，但线上协议形状必须从生成类型导入或 re-export。

判据只有一条：生成目录里只放线上协议形状，界面自己的状态类型留在手写代码里。
