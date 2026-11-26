# 界面插件

插件只扩展界面：加面板、页面、命令。工具一律走 MCP——stdio 子进程，或者 Streamable HTTP 加 `tools/list`——没有工具插件，也没有第二套插件协议。Rust 没有稳定 ABI，进程内加载第三方代码不成立；另立一套比 MCP 只会把「装一个外部工具来源」这件事说两遍。内核能力（provider、存储、上下文策略）同样是编译进 daemon 的第一方代码，不经过插件机制。

界面插件的类型全在 `wem-web/src/renderer/src/plugins/types.ts`，主进程的扫描在 `wem-web/src/main/plugins.ts`。

## 一、生命周期

```ts
export interface PluginEntry {
  name: string
  activate(ctx: PluginContext): void | Promise<void>
  deactivate?: () => void | Promise<void>
}

export interface Disposable {
  dispose(): void
}
```

插件入口代码调 `__wemPlugin(entry)` 把自己交出来，宿主拿到 entry 之后才调 `activate(ctx)`。activate 期间的每一次注册都返回 `Disposable`，宿主收进这个插件的 `disposables`；卸载时先调 `deactivate`，再逐个 dispose，单个 dispose 抛错不影响其余。

`LoadedPlugin.status` 四态：`loading` 表示正在求值，`active` 表示 activate 完成，`error` 表示求值或 activate 抛错（错误文本留在 `error`），`inactive` 表示已卸载。

## 二、清单

一个插件是一个目录加一份 `plugin.json`。类型有两份、同构：渲染进程叫 `PluginManifest`，主进程叫 `PluginManifestData`——主进程不做校验，只透传。

```ts
export interface PluginManifest {
  name: string
  version: string
  title: string
  description?: string
  /** 入口 JS 相对路径（默认 ./index.js；有构建步骤的插件自己声明指向产物） */
  entry?: string
  panels?: ManifestPanel[]
  pages?: ManifestPage[]
  settings?: ManifestSetting[]
}
```

清单只说入口在哪、有哪些贡献点，不带代码：界面启动时读清单就能画出侧边栏图标和设置表单，此时插件代码零执行。

## 三、PluginContext

插件能接触的全部世界就是这一个对象：

```ts
export interface PluginContext {
  pluginName: string
  rpc: PluginRpc
  storage: PluginStorage
  fs: PluginFs
  ui: { openPage(pageId: string): void }
  registerPanel(config: PanelConfig): Disposable
  registerPage(config: PageConfig): Disposable
  registerCommand(config: CommandConfig): Disposable
  on(event: PluginEvent, handler: (data: unknown) => void): Disposable
}
```

- `rpc` 走宿主同一条 WebSocket 连接：`call(method, params)` 覆盖 daemon 的全部接口，另有 `createDocument`、`createBlock`、`sendToAgent` 三个便捷方法。
- `storage` 是插件自己的键值存储，键统一加 `plugin:<插件名>:` 前缀，插件之间不会撞名。
- `fs` 读写插件专属数据目录，路径逃逸出该目录直接报错。
- `on` 能订阅的事件：`agent:event`、`agent:error`、`connection:changed`、`plugin:loaded`、`plugin:unloaded`。

## 四、贡献点与挂载点

插件能加三样：面板、页面、命令。

```ts
export interface PanelConfig {
  id: string
  title: string
  mount(el: HTMLElement): (() => void) | void
}

export interface PageConfig {
  id: string
  title: string
  mount(el: HTMLElement): (() => void) | void
}

export interface CommandConfig {
  name: string
  description: string
  handler(): void | Promise<void>
}
```

面板和页面都是 DOM 挂载点：插件自带渲染框架往里画，宿主不经手插件的组件树。注册出来的 id 形如 `plugin:<插件名>:<清单里的 id>`，页面用同一个形态开成主区域 tab。

清单里声明的 `panels`、`pages`、`settings` 决定入口在哪、长什么样；`registerPanel`、`registerPage` 交出对应的实现。两边缺一都不成：只有声明没有实现，点开是空的；只有实现没有声明，界面上没有入口。

## 五、加载与卸载

主进程扫 `~/.wem/plugins/` 下的每个子目录，读 `plugin.json`，把清单经 IPC 送到渲染进程；目录变化由 `fs.watch` 触发重扫并重新推送，渲染进程比对新旧清单：消失的插件卸载，变了的重新加载。

点到入口时才经 `plugins:getCode` 取入口代码，用 `new Function('__wemPlugin', code)` 求值。求值、注册、activate 都包在同一个 try 里，崩了只影响这一个插件。

入口路径必须落在插件目录内，`entry` 写 `../../` 之类会被主进程拒绝。

## 六、状态与失败边界

| 状态或资源 | 所有者 |
|---|---|
| 有哪些插件、每个插件加什么 | 主进程扫描 `~/.wem/plugins/`，目录就是事实 |
| 插件代码的执行与注册 | 渲染进程的插件宿主，按插件收集 `disposables` |
| 插件 KV | 主进程，落在 `userData/plugin-storage/` |
| 插件数据目录 | 主进程，落在 `userData/plugin-data/<插件名>/` |
| 会话、Agent、历史和控制事件 | Rust 内核 |
| 折叠、草稿、滚动和选中 | 各界面自己 |

失败处理：

- 求值或 activate 抛错：插件状态转 `error`，错误文本留在 `LoadedPlugin.error` 并进错误列表，宿主和其他插件照常；
- 单个 dispose 抛错：忽略它，继续撤掉其余注册；
- 插件的事件回调抛错：不让它连累宿主的事件分发。

## 七、边界

插件代码现在与宿主同进程、同权限：能调通的 daemon 接口就是它做得到的事，但没有隔离，它拿得到 `window`，也拿得到宿主的一切。这是已知差距，隔离环境与窄通道还没有做。

VSCode 端没有这套加载。webview 的 CSP 和扩展信任模型不允许运行期取任意 JS，VSCode 的界面插件只能静态编入扩展产物。

## 八、暂不进入基础方案

- 插件包的签名、版本校验与来源记录；
- 插件之间的依赖声明与启动顺序；
- 按 id 组合的启用列表——现在插件装进目录就在，删掉目录就没；
- 通用的插件状态存储和恢复协议；
- 插件之间的直接通信。
