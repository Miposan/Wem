/**
 * Plugin types — 插件系统全部类型定义
 *
 * 插件是编译后的 JS bundle（IIFE），通过 Electron main → IPC → renderer
 * 送到 PluginHost 求值执行。插件调用 __wemPlugin() 注册自己，宿主调
 * activate(ctx) 传入 PluginContext——这是插件能接触的全部 API 面。
 *
 * 贡献点声明（manifest 的 pages/panels/settings）：宿主解析 JSON 即可
 * 渲染入口图标和设置表单，此时插件代码零执行；点击入口才按需取代码加载。
 *
 * 低耦合原则：插件不 import 宿主内部模块、不直接操作宿主 React 树。
 * 页面和面板都是 DOM 挂载点（插件自带渲染框架），通信走 ctx 函数调用。
 */

// ─── 生命周期 ───────────────────────────────────────────────────

/** 注册返回的清理句柄。dispose 后注册自动回退（dsh 的 effect 语义） */
export interface Disposable {
  dispose(): void
}

/** 插件入口的形状（入口代码调用 __wemPlugin 传入） */
export interface PluginEntry {
  name: string
  activate: (ctx: PluginContext) => void | Promise<void>
  deactivate?: () => void | Promise<void>
}

// ─── Manifest 与贡献点声明 ─────────────────────────────────────

/** manifest 里的面板声明（侧边栏窄面板） */
export interface ManifestPanel {
  id: string
  title: string
  /** emoji 或短文本（ActivityBar 图标兜底取 title 前两字符） */
  icon?: string
}

/** manifest 里的页面声明（主区域完整页面，像内置的文档/会话一样） */
export interface ManifestPage {
  id: string
  title: string
  icon?: string
}

/** manifest 里的设置项声明（宿主统一渲染表单，值走 storage） */
export interface ManifestSetting {
  key: string
  label: string
  type: 'string' | 'password' | 'number' | 'boolean' | 'select'
  default?: string | number | boolean
  /** type 为 select 时的选项 */
  options?: Array<{ label: string; value: string }>
  placeholder?: string
}

/** plugin.json 的内容 */
export interface PluginManifest {
  name: string
  version: string
  title: string
  description?: string
  /** 入口 JS 相对路径（默认 ./index.js；有构建步骤的插件自己声明指向产物） */
  entry?: string
  /** 贡献点：侧边栏面板声明 */
  panels?: ManifestPanel[]
  /** 贡献点：主区域页面声明 */
  pages?: ManifestPage[]
  /** 贡献点：设置项声明 */
  settings?: ManifestSetting[]
}

// ─── 注册面（运行时）───────────────────────────────────────────

/** 面板注册配置。mount 拿到一个 DOM 元素，插件往里渲染，返回清理函数 */
export interface PanelConfig {
  /** 面板 ID（与 manifest panels 声明的 id 对应） */
  id: string
  title: string
  /** 挂载：插件拿到 el 后渲染（ctx 在 activate 闭包里，不用传参） */
  mount: (el: HTMLElement) => (() => void) | void
}

/** 页面注册配置（主区域完整页面，同 PanelConfig 但占满编辑区） */
export interface PageConfig {
  /** 页面 ID（与 manifest pages 声明的 id 对应） */
  id: string
  title: string
  mount: (el: HTMLElement) => (() => void) | void
}

/** 斜杠命令注册配置 */
export interface CommandConfig {
  /** 命令名（带 / 前缀，如 "/meeting"） */
  name: string
  description: string
  handler: () => void | Promise<void>
}

// ─── RPC（daemon 通信）─────────────────────────────────────────

/** 插件可调的 RPC 子集（与宿主 wsClient 同一连接） */
export interface PluginRpc {
  /** 通用 RPC 调用（method + params），覆盖所有 daemon 接口 */
  call<T = unknown>(method: string, params?: unknown): Promise<T>

  // 常用便捷方法（类型安全的快捷方式）
  createDocument(doc: { id: string; title: string }): Promise<void>
  createBlock(block: { doc_id: string; id: string; type: string; content: unknown }): Promise<void>
  sendToAgent(chatRoomId: string, message: string): Promise<void>
}

// ─── 存储 ─────────────────────────────────────────────────────

/** 插件自己的键值存储（Electron 本地文件，卸载插件时可选保留或清理） */
export interface PluginStorage {
  get(key: string): Promise<string | null>
  set(key: string, value: string): Promise<void>
  remove(key: string): Promise<void>
}

/** 插件数据目录（音频等二进制大文件；宿主限定在专属目录内，路径逃逸报错） */
export interface PluginFs {
  writeFile(path: string, data: Uint8Array | string): Promise<void>
  readFile(path: string): Promise<Uint8Array>
  readDir(path: string): Promise<Array<{ name: string; isDirectory: boolean }>>
  remove(path: string): Promise<void>
  exists(path: string): Promise<boolean>
}

// ─── PluginContext（插件看到的全部世界）──────────────────────

export interface PluginContext {
  /** 插件自己的名字（从 manifest 来） */
  pluginName: string

  /** daemon RPC（与内置功能同一条 WS 连接） */
  rpc: PluginRpc

  // ── 注册面（全部返回 Disposable，dispose 后自动清理）──
  registerPanel(config: PanelConfig): Disposable
  registerPage(config: PageConfig): Disposable
  registerCommand(config: CommandConfig): Disposable

  // ── 宿主动作 ──
  /** 打开主区域页面（如 ctx.ui.openPage('meeting-notes')） */
  ui: {
    openPage(pageId: string): void
  }

  // ── 能力面 ──
  /** 插件 KV 存储 */
  storage: PluginStorage
  /** 插件数据目录文件读写 */
  fs: PluginFs

  /** 订阅宿主事件。返回取消函数 */
  on(event: PluginEvent, handler: (data: unknown) => void): Disposable
}

/** 宿主事件（插件可订阅的） */
export type PluginEvent =
  | 'agent:event'
  | 'agent:error'
  | 'connection:changed'
  | 'plugin:loaded'
  | 'plugin:unloaded'

// ─── 运行时状态 ───────────────────────────────────────────────

/** 一个已加载插件的运行时状态 */
export interface LoadedPlugin {
  manifest: PluginManifest
  entry: PluginEntry | null
  /** 注册的面板/页面/命令/事件监听的 dispose 函数（卸载时批量执行） */
  disposables: Set<Disposable>
  status: 'loading' | 'active' | 'error' | 'inactive'
  error?: string
}
