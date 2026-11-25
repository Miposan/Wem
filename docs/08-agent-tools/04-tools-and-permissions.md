# 工具权限、审批与 Hook

参数校验回答“调用写得对不对”，权限系统回答“这次调用能不能执行”。两者都在工具真正运行之前完成。

当前 Wem 采用可信本机执行模型：`shell_exec` 以 daemon 当前用户权限运行，不实施操作系统级文件或网络隔离。权限规则、危险命令识别和审批负责在调用前收紧高风险操作，但不构成沙箱边界。

```mermaid
flowchart LR
    permission_call["ToolFacts + working_dir<br/>名称 / 绝对路径 / 命令 / 来源提示"] --> forbid["合并风险结论"]
    forbid --> deny["deny 规则"]
    deny --> bypass["bypass 免打扰"]
    bypass --> allow["Session allow"]
    allow --> ask["ask 规则"]
    ask --> safety["危险路径 / 危险命令"]
    safety --> decision["Allow / Ask / Deny"]
```

## 一、来源状态不改变权限

`source_list` 和 `source_get` 是两个只读 operation。它们可以告诉模型：

```text
有哪些来源
某个来源当前是否 Ready / NeedsConfig
有哪些 operation
某个 operation 为什么不可用
```

但它们不提供任何裁决权：

```text
来源出现在目录中 ≠ 授权
operation 被列出 ≠ 当前 Step 已声明
operation available = true ≠ 本次允许执行
```

真正执行仍要走完整链条：

```text
AgentToolSet 成员判断
参数校验
ToolFacts 收集
PermissionEngine::check
审批
```

来源状态只解释能力面，权限系统仍只认工具名、路径、命令和来源风险事实。

## 二、规则来源

权限规则分成三层：

| 来源 | 存储位置 | 生命周期 |
|---|---|---|
| Session | `PermissionEngine` 内存 | 当前会话 |
| Project | `<working_dir>/.wem/permissions.json` | 文件夹 |
| Global | `~/.wem/permissions.json` | 用户 |

配置文件的形状是：

```json
{
  "bypass": false,
  "deny": [
    "shell_exec(rm -rf:*)",
    "read_file(.env)"
  ],
  "ask": [
    "shell_exec(git push:*)"
  ]
}
```

文件提供 `bypass`、`deny` 和 `ask`。`bypass` 为 `true` 时跳过一切询问（ask 规则、危险路径、危险命令），工具直接放行；`deny` 与工具级 Forbid 仍然生效，bypass 解决的是“被打扰”，不是“无约束”。用户在审批框选择“以后都允许”或“以后都拒绝”时，产生的是 Session 级规则，只影响当前会话。

两个使用细节：

- **加载时机**：配置在会话创建时读入引擎，改完文件后需要新会话（或重启）才生效；
- **合并方向**：`bypass` 是「任一层开了就开」。文件夹文件由仓库内容控制，克隆来的第三方仓库也能替用户打开免打扰，因此生效时引擎会打一条 `tracing::warn` 留痕。

配置文件不存在表示这一层没有规则；文件存在但读不出来或 JSON 解析失败时，`PermissionEngine` 保留错误并 fail-closed，拒绝所有工具调用。错误同时留在引擎的 `config_errors` 中，供启动日志和权限界面展示，不会静默降级成空规则。

规则名有两种形式：

```text
shell_exec
shell_exec(git push:*)
```

只写工具名时匹配整个工具；带括号内容时：

- 文件工具按 glob 匹配路径；
- 命令工具按精确字符串或 `prefix:*` 前缀匹配；
- `prefix:*` 要求前缀后是空白或行尾，`npm run:*` 不会匹配 `npm runtime`。

同一组规则按 `Session > Project > Global` 的优先级匹配。

文件工具交给权限引擎的是按 `working_dir` 解析后的绝对路径。规则匹配时，相对规则会先解析到同一个 `working_dir` 下，再做词法规范化；绝对规则和工具交出的绝对路径落在同一路径工作空间。因此文件夹规则 `src/**` 能匹配 `/work/src/a.rs`，不依赖调用方碰巧传相对路径还是绝对路径。

## 三、一次权限判定

`PermissionEngine::check` 接收工具事实：

```rust
pub struct ToolFacts<'a> {
    pub name: &'a str,
    pub paths: &'a [PathBuf],
    pub command: Option<&'a str>,
    pub provider_verdict: Option<ToolVerdict>,
}
```

判定顺序固定：

1. 权限配置有读取或解析错误：拒绝全部调用，避免损坏文件让 deny/ask 静默消失；
2. 动态命令识别或来源提示合并出的 `Forbid`：直接拒绝，任何 allow 规则都不能绕过；
3. 命中 deny 规则：拒绝；
4. 配置了 `bypass`：直接放行（跳过下面所有询问环节）；
5. 命中 Session allow：直接放行；
6. 命中 ask 规则：询问；
7. 任一目标路径命中危险路径：询问；
8. 合并出的 `ToolVerdict::Confirm`：没有对应 Session allow 时询问；
9. 其余调用放行。

危险命令识别由 `PermissionEngine` 在内部完成；MCP 工具的 `destructiveHint` 作为来源提示进入 `provider_verdict`。两者只收紧审批，不放宽任何规则。外部工具声明的 `readOnlyHint` 不会自动放行调用。

每条危险形态自带豁免键（`DangerPattern::allow_key`，例如 `rm -rf:*`）。用户在审批框选「以后都允许」时，写进 Session allow 的就是这个键，粒度跟着形态走，不会扩成整个 `shell_exec`。

Session allow 位于 ask 和危险路径之前。用户对某条具体命令或路径选择“以后都允许”后，同一会话再次命中该值时不再询问。它的作用范围由保存的 `RuleValue` 决定。

多路径调用会逐条检查规则和危险路径。deny / ask 只要任一路径命中就收紧；Session allow 必须覆盖本次全部路径才可整体放行。审批里的“以后都允许”保存实际命中的那条路径，不会扩展成整个工具。

## 四、危险路径

危险路径检查不依赖普通规则，即使没有 deny/ask 规则，命中也会进入审批。

目录级保护：

```text
.git
.vscode
.idea
.wem
.ssh
.aws
.gnupg
```

文件名保护：

```text
wem.json
.gitconfig
.gitmodules
.bashrc
.bash_profile
.zshrc
.zprofile
.profile
.ripgreprc
.mcp.json
.netrc
.npmrc
.pypirc
.envrc
```

前缀与后缀保护：

```text
.env*
id_rsa*
id_ed25519*
id_ecdsa*
*.pem
*.key
*.p12
*.pfx
```

路径比较会同时检查原始路径和解析符号链接后的路径，比较前先做大小写归一，防大小写不敏感的文件系统被 `.WEM`、`.Git` 这类写法绕过。Windows 还拦截 UNC、长路径前缀、备用数据流、8.3 短名、尾点空格、DOS 设备名和连续三点等绕过形式。

## 五、危险命令

`PermissionEngine` 从 `ToolFacts.command` 取得命令，并在内部调用危险命令识别。当前识别这些形态：

| 形态 | 例子 |
|---|---|
| 递归强删 | `rm -rf build`、`rm -r -f build`、`rm --recursive --force build`、`Remove-Item -Recurse -Force dist`、`rd /s /q dist` |
| 强推远端 | `git push --force`、`git push -f` |
| 硬重置 | `git reset --hard` |
| 清除未跟踪文件 | `git clean -fd` |
| 下载后直接执行 | `curl ... \| sh`、`iwr ... \| iex` |
| 递归改权限/所有者 | `chmod -R 777 .`、`chown -R ...` |
| 覆写设备或系统路径 | `dd if=... of=/dev/sda`、`echo x > /etc/...` |
| 杀全部进程或 fork 炸弹 | `kill -1`、`:(){` |
| 通过命令读取凭据 | `cat .env`、`Get-Content ~/.ssh/id_rsa` |

命中危险命令只会产生 `Confirm`，不会直接禁止。原因是静态识别存在误报和绕过面：

- 命令替换和脚本内部内容不解析；
- 跨平台 shell 语法差异很大；
- `rm -rf build` 和 `rm -rf /` 的共同前缀无法只靠字符串区分。

递归删除按能力组合判断，而不是匹配整段命令字符串：Unix `rm` 必须同时出现递归与强制选项，短选项分离、合并、长选项混用都归一到同一语义；PowerShell `Remove-Item` 和 cmd.exe `del/erase/rd/rmdir` 同理。缺少其中一项（例如 `rm -r build` 或 `rd /s dist`）不按“递归强删”处理。

真正的硬边界仍由 deny 规则、危险路径和后续 OS 沙箱承担。

## 六、审批

权限引擎返回 `Ask` 后，AgentRuntime：

1. 设置 `AgentRunState::WaitingApproval`；
2. 广播 `PermissionRequired`；
3. 保存待审批工具名和参数；
4. 等待客户端回传 `ApprovalDecision`。

用户可以选四种结果：

| 决定 | 本次行为 | 是否写规则 |
|---|---|---|
| `AllowOnce` | 执行 | 否 |
| `AllowAlways` | 执行 | 写入 Session allow |
| `Deny` | 拒绝 | 否 |
| `DenyAlways` | 拒绝 | 写入 Session deny |

审批等待最长 120 秒。取消、超时或通道关闭都按拒绝处理。

## 七、Hook

Hook 在固定生命周期点运行用户脚本。当前事件有：

| 事件 | 位置 | 当前用途 |
|---|---|---|
| `PreToolUse` | 工具执行前（权限判定同一步） | 阻止调用、要求确认、观察参数 |
| `PostToolUse` | 工具执行后 | 返回检查输出、追加模型上下文 |
| `Stop` | 模型准备结束本轮时 | 要求继续执行 |

配置结构：

```json
{
  "event": "pre_tool_use",
  "matcher": "shell_*",
  "command": "python .wem/hooks/check_tool.py"
}
```

`matcher` 用 glob 匹配工具名。没有 matcher 的 hook 对所有同类事件运行。

### 输入和输出

stdin 收到结构化 JSON：

```json
{
  "event": "pre_tool_use",
  "session_id": "...",
  "cwd": "...",
  "tool": "shell_exec",
  "tool_input": {}
}
```

PostToolUse 额外带 `tool_result` 和 `is_error`。

退出码：

| 退出码 | 行为 |
|---|---|
| `0` | 成功；stdout 可携带文本或 JSON 决策 |
| `1` | 记录给用户看的错误，不阻断 |
| `2` | 阻止当前操作，stdout 作为原因 |

stdout 可以是普通文本，也可以是 JSON：

```json
{
  "decision": "block",
  "reason": "tests failed",
  "additionalContext": "see output above"
}
```

`decision` 允许 `block`、`ask`、`approve`。`approve` 会被忽略，因为 hook 只能收紧权限，不能主动放宽。

每个 hook 最多运行 10 秒。超时按执行失败处理：`PreToolUse` 上按拒绝——检查没跑成，就不能证明这次调用可以放行；其余事件按放行并记录日志，它们缺的只是附加信息。

### 当前接入范围

`PreToolUse`：

- 判定发生在权限判定同一步（调度阶段），结论与引擎的判定合成一条，hook 只能收紧；审批放行后执行的路径同样逃不过它；
- `Block` 会阻止工具，原因回灌模型；
- `Ask` 转成一次真实询问，与引擎判出的 `Ask` 走同一条审批通道（取消、超时、没有通道都按拒绝）；引擎已经在问时保留引擎那份理由；
- hook 执行失败或超时按拒绝处理；
- `additionalContext` 当前只记录日志。

`PostToolUse`：

- 普通 stdout 和 `additionalContext` 会附加到工具结果，供模型下一轮读取。

`Stop`：

- `Block` 要求 Agent 继续；
- 连续拒绝最多 3 次，第 4 次强制结束。

## 八、权限与工具职责

工具负责如实交出路径和命令：

```text
FsTool::path_targets
ShellTool::command_target
```

`shell_exec` 交出 `command` 作为命令事实。权限引擎负责危险命令识别、来源提示合并、规则、危险路径和最终决策。Hook 负责在生命周期边界上补充策略，但不能替代权限引擎，也不能把已经禁止的调用重新放行。
