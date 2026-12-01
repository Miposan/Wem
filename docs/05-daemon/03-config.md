# 配置：wem.json 怎么读、怎么改、怎么生效

Wem 的配置是一份 `wem.json`（另有与它无关的两份文件，见文末）。它是 daemon 的资产：只有 daemon 读它、写它；三个客户端都不直接碰文件，改配置走界面（背后是 RPC）。

## 文件在哪

查找链从高到低：

1. `WEM_CONFIG` 环境变量：设了就用它；
2. 开发模式：数据根下的 `wem.json`；
3. 生产模式：当前目录下的 `wem.json` 存在就用它，否则用数据根下的。

数据根的位置：`WEM_DATA_ROOT` 设了就用它。否则开发模式取仓库根下的 `.wem_develop/`（仓库根是从可执行文件向上找到的含 `.git` 的目录，找不到就退回启动目录），生产模式取用户主目录下的 `.wem/`。开发与生产的判定在 `wem-layout/src/paths.rs` 的 `is_dev`：`WEM_ENV` 显式指定优先，没设时按编译类型，debug 编译算开发。

测试进程不走这条链：每个测试二进制在碰数据根之前把 `WEM_DATA_ROOT` 指到自己那份临时目录（系统临时目录下以 `wem-test-` 开头），跑测试不碰开发者的 `.wem_develop/`。同一处还把 `USERPROFILE` / `HOME` 指到这份临时目录——`WEM_DATA_ROOT` 管不到家目录，全局助手的工作区（`~/.wem/workspace`）与全局权限配置直接读它，不一起搬就会写进用户家里。那份临时目录进程退出后不删（静态量不跑析构），前缀就是给它留的记号。

读进来之后还会套一层环境变量覆盖（`config/file.rs` 的 `apply_env_overrides`）：`WEM_DB_PATH`、`WEM_DEFAULT_MODEL`。所以值的优先级是**环境变量 > 文件 > 代码默认**。daemon 的监听地址不来自配置文件：它走命令行（`wem daemon --host/--port`），客户端连哪个端口走 `WEM_PORT` 或按构建模式的默认。

两个要知道的边界：

- **文件缺失或写坏时 daemon 照旧启动，但没有模型可用。** 启动时读不到或解析失败会回落到全默认值（只记一条 warn）；默认配置里 `providers` 是空的，`init.rs` 的 `build_model_registry` 只记一条 warn、以空注册表启动（没有内置端点表，模型端点必须写在配置里）。所以首次使用需要一份手写的 `wem.json`，没有任何代码会替你生成它；真去调模型时才会拿到「未配置供应商」的错误。
- 相对路径（如 `database.path`）按 daemon 的启动目录解析。

## 文件长什么样

顶层三段，全部可省：缺的字段用默认值，不认识的键静默忽略（所以可以在文件里用 `_comment` 之类的键写说明文字）。

| 段 | 内容 |
|---|---|
| `database` | `path`——数据库文件位置，默认数据根下的 `wem.db`。启动时打开一次，**改了要重启**。 |
| `agent` | 主体：模型路由、工具、hooks、MCP、上下文策略（逐字段见下） |
| `audio` | 语音识别：`default`（用哪个 provider）+ `providers` 列表（`id` / `name` / `wire`（`openai` 或 `local`）/ `base_url` / `api_key` / `env_key` / `model`）。生效规则：`default` 指定且存在就用它，否则本地 provider 兜底，再否则第一个 |

### agent 段字段表

| 字段 | 含义 | 默认 | 改完怎么生效 |
|---|---|---|---|
| `default_model` | 默认模型名（应存在于某 provider 的 `models` 里；不在则回退第一个已注册模型） | 空 | 热重载，下一步生效 |
| `max_tokens` | 输出上限的全局默认（provider 同名字段可覆盖） | 16384 | 热重载 |
| `providers` | 服务商列表（见下一节）。**空 = 没有可用模型**：daemon 照常启动，只是没有模型可调；界面保存空列表会被拒 | 空 | 热重载 |
| `reasoning_effort` / `thinking_enabled` / `thinking_budget` | 思考参数的全局默认（provider 同名覆盖） | 无（用服务端默认） | 热重载 |
| `custom_headers` | 全局静态 HTTP 头；provider 的 headers 先占位，同名时全局只补缺、不覆盖 | 空 | 热重载 |
| `hooks` | 生命周期钩子（`event` / `command` / `matcher`） | 空 | 热重载（整个引擎替换） |
| `max_sub_agents` | 子 agent 池上限 | 10 | 热重载 |
| `idle_timeout_secs` | 空闲多久释放内存（秒）：子 agent 空闲休眠与会话闲置卸载共用 | 300 | 热重载 |
| `shell` | shell 可执行文件（支持 powershell / pwsh / cmd / bash / sh） | 无（Windows 用 powershell、Unix 用 sh） | **要重启** |
| `mcp_servers` | MCP 服务器列表（stdio：`name` + `command`/`args`/`env`；HTTP：`name` + `url` + `headers`，逐字段见下） | 空 | 热重载，但连接在后台对齐（新加的连上，删掉的断开，配置变了的按新配置重连）；保存不等连接完成 |
| `fallback_model` | 主模型失败后的备选模型 | 无 | **要重启**（启动时拍进快照，只影响之后新建的会话） |
| `budget_tokens` | 单次 Run 的 input+output 累计硬上限；不控制上下文窗口 | 无（不限） | 需要重启 |
| `context_limits` | 主/子 Agent 各自可用的上下文额度；实际额度再与模型窗口取较小值 | 无（跟随模型窗口） | 热重载，下一 Turn 生效 |
| `context_policy` | 上下文策略的全局默认（压缩阈值、保留尾部等；会话可覆盖） | 代码默认 | **要重启** |

（`temperature` 这个字段目前没有消费点：请求用的温度来自会话配置。写了不改变行为。）

主、子 Agent 的额度分开写：

```json
{
  "agent": {
    "context_limits": {
      "main_max_tokens": 200000,
      "sub_agent_max_tokens": 100000
    }
  }
}
```

省略或写 `0` 表示跟随模型声明的 `ctx`。配置值大于模型窗口时，以模型窗口为准。

### providers 列表

每一项是一个服务商（端点）。必填四个：`id`（标识，配置引用与切换按它匹配）、`name`（显示名）、`base_url`、`wire`（协议）。可选：

| 字段 | 含义 |
|---|---|
| `api_key` / `env_key` | key 的两种给法：明文直接写；或写存 key 的环境变量名。读取顺序：明文 > 环境变量 > 都没有（本地无鉴权端点，如 ollama、vLLM）。两个都不给是合法配置 |
| `models` | 该端点可用的模型列表 |
| `reasoning_effort` / `thinking_enabled` / `thinking_budget` | 局域思考参数，覆盖 agent 段全局值 |
| `max_tokens` / `temperature` | 局域请求默认，覆盖全局 |
| `http_headers` / `env_http_headers` | 额外 HTTP 头；后者写「header 名 → 环境变量名」，值运行时读，敏感头不进配置文件。其中带 `Authorization` 时视为用户接管鉴权，daemon 不再自动加 `Bearer` |
| `allow_empty_signature` | Anthropic 系思考回传的兼容开关（默认 false）：无签名的思考块投影成普通文本块；置 true 则按空签名形态回传——给接受空签名的兼容端点用（对齐 Pi 的 `compat.allowEmptySignature`） |

**models 的两种写法**：纯字符串（如 `"deepseek-v4-flash"`）不声明能力；或对象 `{"id": "...", "vision": true, "ctx": 1000000}` 声明能力。`vision` = 能看图（没声明的模型收到图片会降级成文字占位）；`ctx` = 上下文预算 token 数（压缩阈值与截断按它算，缺省用 200k）。模型名可以带展示标注（如 `[1M]`），请求前会被剥掉。

**两级怎么合流**：局域（provider 条目）优先，全局（agent 段）兜底，都没有用代码默认；headers 是特例：局域先占位，全局只补缺。合流在装配时做，见下文「装配链」。

### mcp_servers 列表

每一项是一个外部 MCP server，两种形态：`url` 有值就走 HTTP（Streamable HTTP，此时忽略 `command`/`args`/`env`），否则 spawn 子进程跑 `command`。

| 字段 | 含义 |
|---|---|
| `name` | server 名。工具名按 `mcp__{name}__{工具名}` 拼、来源标识按 `mcp:{name}` 拼，所以不能为空、不能重名、不能含 `__` 与 `:`（冒号会让 `agent.mcp.status` 的失败原因挂到别人的键上） |
| `command` / `args` / `env` | stdio 形态：命令、参数、子进程环境变量。`env` 的键名不能为空、不能含空格或 `=` |
| `url` | HTTP 形态：Streamable HTTP 端点，必须是 `http://` 或 `https://` |
| `headers` | HTTP 形态的额外请求头（托管型 server 的 `Authorization` 一类）。stdio 形态忽略 |

`env` 与 `headers` 的**值**支持 `${VAR}` 取环境变量，只在建立连接时展开：配置文件里保持占位符原文，明文 token 不必落盘，daemon 也不会把展开后的值写回去。变量没设置时这个 server 判定为连不上，原因是「缺环境变量 X」——不会静默传空串（空 token 打到远端只会得到 401，看不出是配置问题）。

密钥也可以直接把明文写在这两处。`agent.config.read` 读给配置界面时它们一律打码成 `***` 加尾四位（原文不出 daemon），表单把打码值原样写回表示「没改动」，daemon 按 server 名 + 键名找回旧真值；给新 server 或已有 server 上新写的键回传打码值会被拒（没有旧值可还原，`***` 不落盘）。

```json
{
  "agent": {
    "mcp_servers": [
      { "name": "local-repo", "command": "npx", "args": ["-y", "some-mcp-server"], "env": { "TOKEN": "${REPO_TOKEN}" } },
      { "name": "hosted", "url": "https://mcp.example.com/mcp", "headers": { "Authorization": "Bearer ${MCP_TOKEN}" } }
    ]
  }
}
```

内核里没有内置联网能力：联网一律由这里配的 MCP server 提供，抓网页（`web-reader`）、搜网页（`web-search-prime`）一类装上就有。可选来源要先用 `source_set_enabled` 启用，才进下一步的工具声明面。

## 怎么改：两条路

### 直接编辑文件

daemon 常驻监听配置文件所在目录，按文件名过滤（编辑器「写临时文件再改名」的原子保存靠这个才看得见），事件到齐后 300ms 防抖合并成一次重载。保存即生效，不用重启，除非改的是上表标「要重启」的字段。

**删除文件不触发重载**（监听只认修改与创建）；重载失败不打扰：解析不过或装配失败都保留旧配置、记一条 warn，等下一次保存再试。

### 配置界面

TUI 的 `/config`、桌面端的「设置 → Agent」和插件端的设置页是同一套 RPC：

- `agent.config.read` 读的是**文件当前的内容**（不是运行中的状态）：保留未知字段，密钥（`api_key` 与 MCP 的 `env` / `headers` 值）打码成 `***` 加尾四位，原文不出 daemon。表单没展示的字段（hooks、手写注释等）保存时原样保留；
- `agent.config.write` 只覆盖 `providers` / `default_model` / `max_tokens` / `mcp_servers` 四个字段。打码值原样回传 = 未修改（provider 按 id、MCP 按 server 名 + 键名找回旧真值），回传空串 = 清除该 key。`mcp_servers` 先按 mcp_servers 的字段规则校验（名字空/重名/含 `__` 或 `:`、既没 `url` 也没 `command`、`url` 不是 http(s)、头名或 env 名不合法都在落盘前拒），再把打码值还原成旧真值（找不到旧值就拒），非法输入退回表单，磁盘和运行时都没动过。写盘先校验（JSON 要能解析、`providers` 不能为空），再临时文件 + rename 原子落盘；
- 桌面端的「设置 → MCP」编的就是 `mcp_servers` 这一节，同一个 RPC；每个 server 最近一次没连上的原因由 `agent.mcp.status` 读（键是 server 名），与 `source_get` 目录里看到的是同一份事实；
- 保存成功后立刻走一次完整重载（不等 watcher 的防抖），有错当场显示在表单里；
- 表单里的「从服务商拉取」调 `agent.provider.models`：拿表单当前填的地址与协议去探测 `GET {base_url}/models`（key 若是打码值，daemon 用已保存的真 key）。**拉取成功 = 地址和 key 都配对了**，兼作一次连接测试；拉到的模型要再保存一次才落盘。

## 改完怎么生效

生效的机制是两阶段提交：

1. **构建**：重读文件、解析、套环境变量覆盖，然后把 `providers` 合流成新的模型注册表（`wem-agent` 的 `agent::endpoints::build_registry`），重建 hooks；
2. **提交**：全部构建成功，才把注册表、hooks、子 agent 池参数替换进运行时共享句柄，并更新进程内的配置快照和 audio 段。

任何一步失败都保留旧态，避免出现「配置文件是新的、运行时是旧的」这种分裂。

生效时机是**下一步**：正在跑的一轮不打断，`prepare_step` 每一步都从共享句柄重新解析，所以重载完成后，下一次模型调用就用新配置。

配置界面保存走 `config::file::edit_section`：先构建并应用，成功才落盘；落盘失败就把运行时回滚回旧配置。写盘和热重载共用同一条提交路径，语义不会各写一遍而漂移。

**MCP 对齐不在提交链上。** 换运行时成功后，新的 `mcp_servers` 只投给后台的一条对齐循环（`mcp_align` 的 `McpAligner`），保存与热重载立刻返回，不等连接握手和 `tools/list` 发现——配置里躺着几个挂死的端点，保存也不会卡住。同一时刻至多一路对齐在跑；跑的过程中又保存了一次，就等这一轮结束后用最新那份再对齐一次，中间的版本直接丢弃。

连不上的原因过后照样看得到：对齐把每个 server 的结果写进注册表的来源失败表，`agent.mcp.status` 与 `source_get` 的目录读的是同一份事实。对齐跑完才有这一轮的结果，所以保存后立刻拉可能还是上一轮的状态，等一会儿再拉一次就刷新了。

## 装配链：配置到运行时

「配置 → 能用的客户端」之间有两段：provider 模块只用已合流的参数构造客户端，把配置读进来、合流、装进运行时的那一段在这里。

```mermaid
flowchart TB
    f["wem.json（文本）"]
    cfg["Config 结构（settings 面的接口对象）"]
    reg["ModelRegistry（模型名 → 客户端实例）"]
    share["放进运行时共享句柄"]
    use["每一步组装上下文前解析路由（模型名 → 端点）"]
    f -- "daemon：查找、解析、环境变量覆盖（config/file）" --> cfg
    cfg -- "core：合流 + 构造（agent::endpoints::build_registry）<br/>每个 provider 的局域字段覆盖 agent 段全局值" --> reg
    reg --> share --> use
```

启动装配与热重载走的是同一个入口（`build_registry`），所以「启动能用」与「改完能用」不会有两套行为。

## 另外两份文件（与 wem.json 无关）

- `settings.json`：前端自己的设置（如编辑器偏好）。daemon 只做原子读写、不校验形状，`settings.get` / `settings.set` 两个 RPC；放在数据库同目录。
- `tui-state.json`：TUI 自己的状态（主题、命令使用计数、上次会话等），客户端本地管理，不进 daemon。

## 现状里的边界

- `agent.temperature` 目前没有读取点（上文已标注），配置里写了不生效。
- 并发写没有锁：两个客户端（或客户端与手改文件）同时保存，后写的覆盖先写的。
