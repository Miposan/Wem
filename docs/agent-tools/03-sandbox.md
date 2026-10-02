# 沙箱设计（草案，独立立项）

> 状态：草案（2026-10-02 起草）——本文是设计稿，实施独立立项，不在当前批次。
> 定位：权限引擎（[02-工具系统架构.md](02-工具系统架构.md) 阶段三）是**调用级**防线——判定每个工具调用该不该跑；沙箱是 **OS 级**防线——就算判定被绕过（提示注入、工具 bug、模型越界），进程能力本身有硬边界。两者正交，不可互相替代。

## 现状

没有任何操作系统层面的隔离：shell_exec / exec_command / MCP 子进程都以用户完整权限运行——可读写任意路径、发任意网络请求、起任意后台进程。权限引擎拦的是"我们代码里发起的调用"，覆盖不了：子进程自己 fork 的孙进程、脚本内部的越界动作、以及模型被注入内容后发出的合法格式的危险调用（后者靠危险识别降级询问，但询问之外的路径仍直通）。

## 参照系

codex 是三档沙箱的完整实现：**read-only**（只读 + 网络默认关）、**workspace-write**（工作目录可写 + 网络默认关）、**danger-full-access**（无沙箱）。平台实现按 OS 分：Linux landlock / bwrap、macOS seatbelt、Windows 受限令牌 + ACL；另有 execpolicy（命令级策略）与 network-proxy（网络围栏）独立层。Claude Code 提供 permission 模式档位但 OS 隔离依赖容器场景。共识：**档位枚举 + 平台各自实现 + 网络独立开关**。

## 设计

### 档位（与权限模式正交）

```rust
pub enum SandboxMode {
    /// 无沙箱（现状；默认，保证行为不变）
    Off,
    /// 工作目录可写（其余只读；网络默认关，按域名白名单开）
    WorkspaceWrite,
    /// 全只读（网络默认关）
    ReadOnly,
}
```

配置落在 `wem.json [agent].sandbox`（daemon 级；MCP 连接类变更需重启，沙箱档同样）。**与 bypass 的关系**：bypass 管"问不问用户"，沙箱管"进程做得到什么"——WorkspaceWrite 下即使用户对危险命令按了允许，写工作目录外仍会被 OS 拒绝（引擎判定在最外层，沙箱在内层，内层不因外层放行而失效）。

### 平台实现路径（分平台独立落地）

| 平台 | 机制 | 备注 |
|---|---|---|
| Linux | landlock（无 root、内核 5.13+）为主，bwrap 为增强 | landlock 做文件访问围栏，网络靠 seccomp/proxy |
| macOS | seatbelt（sandbox-exec 的 SBPL profile） | 成熟但 API 未文档化，profile 需实测校准 |
| Windows | 受限令牌（CreateRestrictedToken）+ 目录 ACL + Job Object | 无现成围栏原语，工程最重；先做"写范围限制"的近似——Job Object 限进程组 + 目标目录 ACL 只给工作目录 |

### 适用面

- **凡是 spawn 子进程的工具**：shell_exec、exec_command（PTY）、run_in_background、MCP stdio server——都经统一的 spawn 包装过沙箱（一处收口，各工具不感知）。
- 进程内工具（file_read/write 等）不适用 OS 沙箱——但它们的路径判定已有权限引擎与危险路径两道，属调用级防线的覆盖范围。

### 网络

独立开关（沙箱内默认关）：`[agent].sandbox_network = "off" | "proxy" | "full"`。proxy 模式由 daemon 起本地代理，白名单域名放行（web_fetch 走 API 不占这条）。v1 只做 off/full 两值。

## 落地分期（实施立项时按此拆）

1. **设计确认**（本文评审）→ 档位枚举与配置面先行（类型 + 配置解析 + 全 Off 行为不变）
2. **Windows 最小实现**：Job Object + 工作目录 ACL（WorkspaceWrite 档），shell 系工具接入 + 越界写测试
3. **网络开关**：off 档的强制（Windows 无原生网络围栏——用代理强制 + 防火墙规则两方案评估）
4. Linux landlock / macOS seatbelt 各自跟进

## 明确不做（本设计边界）

- **容器方案**（Docker/WSL 隔离整机）：与"本地个人 agent"的定位冲突——启动成本与文件互访代价大于收益。
- **WASM/解释器沙箱**（约束模型生成的代码而非进程）：模型本来就经 shell 执行任意命令，约束生成代码层没有意义。
- **与审批流的合并**：沙箱拒绝是硬失败（工具结果报"沙箱拒绝"），不进审批——审批是"用户放行一次"，沙箱是"进程根本没有这个能力"，混在一起会让用户误按允许而无效。
