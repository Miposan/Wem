# 跨语言类型生成

> 范围：从协议类型生成前端用的 TypeScript。协议层装什么、逐方法参考，不在这一篇。

## 为什么要生成

桌面端与 VSCode 端的协议类型是 TypeScript，与 Rust 侧是两套语言。手抄同一套类型迟早漂移——方法名这类字面量只要两边各写一遍，就会有对不上的时候，而且不会报错，只在运行时表现为「客户端认不出这个方法」。

生成之后这件事不存在了：**Rust 写一遍，TypeScript 自动得到。**

## 生成什么

1. **类型**（消息、事件、配置形状）——直接对应 Rust 的 struct / enum；
2. **常量表**（方法名、事件名）——从 `rpc::methods` 与 `rpc::notifications` 两个表导出，杜绝字面量手抄。

## 方案

用 `ts-rs`：给协议类型加一个 derive，一个专门的命令（如 `cargo xtask gen-ts`）把 `.ts` 写进指定目录。选择理由：

- 我们已经在用 `serde` 与 `schemars`（工具 schema 那条线），`ts-rs` 与 `serde` 的标注体系一致（`rename_all` 等直接生效），不需要引入中间格式（JSON Schema 再转 TypeScript 那种两跳的做法，多一处会漂移的映射）；
- 生成物是普通的 `.ts`，前端不需要任何运行时依赖。

## 产物放哪

```
wem-rs/crates/wem-protocol/  ──生成──▶  wem-web/src/renderer/src/api/generated/
                                       wem-vscode/src/protocol/generated/
```

两个 TypeScript 端直接引用生成目录里的文件（类型 + 常量表）。**生成物不手改**——文件头写明来源与生成命令。

## 防漂移

生成物进仓库（前端构建不依赖 Rust 工具链），但有一条硬约束：**生成物与协议源不一致就是错误**。做法：加一个检查（`cargo xtask check-ts`，或在测试里比对），在提交与 CI 时跑，不一致就失败并把差异打出来。

## 落地步骤

1. **接入生成**：给协议类型加 `ts-rs` derive，加生成命令，产物落到两个 TypeScript 端的引用路径。
2. **前端切换**：`wem-web` 与 `wem-vscode` 的手写类型、手抄常量改为引用生成物，删掉旧文件。
3. **加校验**：生成物与源不一致即失败，进提交流程。

---

**上一篇** [02-api-reference.md](02-api-reference.md)——客户端侧的契约参考；这一篇讲怎么让这份契约在两种语言里只有一份定义。
