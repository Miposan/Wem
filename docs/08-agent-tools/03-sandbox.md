# 沙箱

沙箱是工具调用的第二层边界。

- 权限系统决定“这一次调用要不要执行”；
- 沙箱决定“即使执行，进程实际能访问什么”。

当前版本尚未实现操作系统级沙箱。`shell_exec` 和 MCP 子进程仍以 daemon 用户的权限运行，网络访问也随之保持当前用户的本机能力。权限规则和审批不是沙箱边界。

## 为什么还需要沙箱

权限系统只能看到工具在调用前交出的信息：

```text
文件名
命令字符串
危险路径与危险命令的静态特征
```

它看不到：

- 命令内部启动的孙进程；
- 脚本运行后临时决定要访问的路径；
- 动态拼接或经过解释器执行的命令；
- 第三方工具的完整行为。

因此权限规则和静态识别会存在绕过面。沙箱负责提供进程级的最终限制。

## 档位

```rust
pub enum SandboxMode {
    Off,
    WorkspaceWrite,
    ReadOnly,
}
```

| 档位 | 文件 | 网络 |
|---|---|---|
| `Off` | 当前用户权限 | 当前用户权限 |
| `WorkspaceWrite` | 工作区可写，其余只读 | 默认关闭，按配置开放 |
| `ReadOnly` | 全部只读 | 默认关闭，按配置开放 |

网络单独配置：

```text
off   -> 不允许网络
proxy -> 只允许代理白名单
full  -> 不限制网络
```

沙箱档与权限规则相互独立。用户批准一次调用，只表示权限层允许；如果进程没有目标路径的 OS 权限，操作仍会失败。

## 覆盖范围

所有会启动子进程的路径都经过同一个沙箱启动器：

- `shell_exec` 前台命令；
- `shell_exec` 后台命令；
- `shell_exec` 持久进程；
- MCP stdio server；
- 其它后续增加的外部进程工具。

`file_read`、`file_write`、`apply_patch` 这些进程内工具不经过 OS 沙箱；它们依赖路径权限检查。未来的第三方进程工具也必须走统一启动器。

```mermaid
flowchart LR
    tool["进程型工具"] --> spawn["统一进程启动器"]
    spawn --> sandbox["OS 沙箱"]
    sandbox --> child["子进程"]
    child --> deny["越界访问被 OS 拒绝"]

    fileTool["进程内文件工具"] --> permission["PermissionEngine"]
    permission --> fs["文件操作"]
```

## 平台实现

| 平台 | 文件隔离 | 进程/网络 |
|---|---|---|
| Linux | Landlock，必要时 bwrap | seccomp 或本地网络代理 |
| macOS | Seatbelt profile | Seatbelt 网络规则 |
| Windows | 受限令牌 + 目录 ACL + Job Object | Job Object 管进程树，网络用代理或防火墙 |

三端机制不同，但对外只暴露同一组 `SandboxMode` 和网络档位。

## 实施顺序

1. 配置类型与校验，默认 `Off`；
2. Windows 最小实现：工作目录 ACL + Job Object；
3. 将统一进程启动器接到 shell 与 MCP；
4. Linux Landlock；
5. macOS Seatbelt；
6. 网络 `off` / `proxy` / `full`；
7. 越界读写、子进程逃逸、网络访问和取消清理测试。

## 验收

- `ReadOnly` 下进程无法写入工作区；
- `WorkspaceWrite` 下只能写工作区和临时目录；
- 孙进程仍受同一限制；
- 网络 `off` 时无法发起外部连接；
- 用户批准权限后，越界操作仍被 OS 拒绝；
- 会话取消或销毁后，受限进程树被清理。
