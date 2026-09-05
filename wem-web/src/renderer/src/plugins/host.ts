/**
 * PluginHost — 插件发现、按需加载、生命周期管理
 *
 * 流程：Electron main 扫描 ~/.wem/plugins/ 送 manifest 列表（只含声明）→
 * setManifests 注册入口（ActivityBar 图标、设置表单，插件代码零执行）→
 * 用户点击入口时 ensurePluginLoaded 经 IPC 按需取入口代码 → new Function
 * 求值 → 插件调 __wemPlugin() 注册入口 → activate(ctx) → 页面/面板实现
 * 就绪，UI 从 pluginStore 读实现渲染。
 *
 * 卸载：调 deactivate() + 批量 dispose 所有注册。插件不写 deactivate
 * 也能干净拆掉（disposables 兜底）。
 */

import type {
  CommandConfig,
  Disposable,
  LoadedPlugin,
  PageConfig,
  PanelConfig,
  PluginContext,
  PluginEntry,
  PluginFs,
  PluginManifest,
  PluginRpc,
  PluginStorage,
} from './types'
import { usePluginStore } from '@/stores/pluginStore'
import { useTabStore } from '@/stores/tabStore'

/** 已加载的插件 */
const loadedPlugins = new Map<string, LoadedPlugin>()

/** 在途加载（并发点击同一入口只加载一次） */
const loadingPromises = new Map<string, Promise<void>>()

// ─── 外部读取接口（UI 从 pluginStore 读响应式状态；这里给非响应式查询）──

export function getLoadedPlugins(): LoadedPlugin[] {
  return [...loadedPlugins.values()]
}

export function isPluginLoaded(name: string): boolean {
  return loadedPlugins.get(name)?.status === 'active'
}

// ─── Manifest 注册与按需加载 ───────────────────────────────────

/** manifest 列表变化（启动拉取 + 热加载推送）：更新入口注册表 */
export function setManifests(manifests: PluginManifest[]): void {
  usePluginStore.getState().setManifests(manifests)
  wirePluginEvents()
  // 热加载场景：已消失的插件直接卸载
  for (const name of loadedPlugins.keys()) {
    if (!manifests.some((m) => m.name === name)) {
      void unloadPlugin(name)
    }
  }
}

/** 把 daemon 通知转发给插件事件总线（幂等，只接一次线） */
let eventsWired = false
function wirePluginEvents(): void {
  if (eventsWired) return
  eventsWired = true
  void import('@/api/ws').then(({ wsClient }) => {
    wsClient.onNotification('agent.event', (raw) => emitPluginEvent('agent:event', raw))
    wsClient.onNotification('agent.error', (raw) => emitPluginEvent('agent:error', raw))
  })
}

/** 确保插件已加载；未加载则按需取入口代码执行。并发调用合并成一次。 */
export async function ensurePluginLoaded(name: string): Promise<void> {
  if (isPluginLoaded(name)) return
  const pending = loadingPromises.get(name)
  if (pending) return pending

  const promise = (async () => {
    const code = await window.electronFS!.getPluginCode(name)
    const manifest = usePluginStore.getState().manifests.find((m) => m.name === name)
    if (!manifest) throw new Error(`插件 ${name} 的 manifest 不存在`)
    await loadPlugin(manifest, code)
  })().finally(() => {
    loadingPromises.delete(name)
  })

  loadingPromises.set(name, promise)
  return promise
}

/** 卸载一个插件：调 deactivate + 批量 dispose 所有注册 */
export async function unloadPlugin(name: string): Promise<void> {
  const plugin = loadedPlugins.get(name)
  if (!plugin) return

  // 先调插件自己的 deactivate（如果有）
  if (plugin.entry?.deactivate) {
    try {
      await plugin.entry.deactivate()
    } catch (err) {
      console.error(`插件 ${name} deactivate 出错:`, err)
    }
  }

  // 批量 dispose 所有注册（面板、页面、命令、事件监听）
  for (const d of plugin.disposables) {
    try { d.dispose() } catch { /* 忽略单个清理失败 */ }
  }
  plugin.disposables.clear()
  plugin.status = 'inactive'

  loadedPlugins.delete(name)
  const store = usePluginStore.getState()
  store.setLoaded(store.loaded.filter((m) => m.name !== name))
}

// ─── 求值与激活 ───────────────────────────────────────────────

/**
 * 加载一个插件：求值入口代码、调 activate。
 * 入口代码调用 __wemPlugin(entry) 注册入口，宿主拿到 entry 后执行 activate。
 */
async function loadPlugin(
  manifest: PluginManifest,
  code: string,
): Promise<void> {
  if (loadedPlugins.has(manifest.name)) {
    await unloadPlugin(manifest.name)
  }

  const plugin: LoadedPlugin = {
    manifest,
    entry: null,
    disposables: new Set(),
    status: 'loading',
  }
  loadedPlugins.set(manifest.name, plugin)

  try {
    // 求值插件代码。__wemPlugin 是宿主注入的注册回调。
    // 用数组存注册结果（闭包内赋值后 TS 控制流分析会误判为 null，数组绕开）
    const entries: PluginEntry[] = []
    const wemPlugin = (entry: PluginEntry): void => {
      if (entry.name !== manifest.name) {
        console.warn(`插件名不匹配：manifest 说 ${manifest.name}，代码说 ${entry.name}`)
      }
      entries.push(entry)
    }

    // 求值：插件代码在 try 里跑，崩了只影响这个插件
    const fn = new Function('__wemPlugin', code)
    fn(wemPlugin)

    const entry = entries[0]
    if (!entry) {
      throw new Error('插件代码没有调用 __wemPlugin()')
    }

    plugin.entry = entry
    plugin.status = 'active'
    // 响应式 UI：更新已加载列表（关于页显示）
    const store = usePluginStore.getState()
    store.setLoaded([...store.loaded.filter((m) => m.name !== manifest.name), manifest])

    // 调 activate，把 PluginContext 给插件
    const ctx = createPluginContext(manifest, plugin.disposables)
    await entry.activate(ctx)
  } catch (err) {
    plugin.status = 'error'
    plugin.error = err instanceof Error ? err.message : String(err)
    usePluginStore.getState().addError(manifest.name, plugin.error)
    console.error(`插件 ${manifest.name} 加载失败:`, err)
  }
}

// ─── RPC 实现（daemon 通信）──────────────────────────────────

function createRpc(): PluginRpc {
  // 动态 import 避免插件模块被 api/ws 的初始化顺序绑死
  const call = async <T,>(method: string, params?: unknown): Promise<T> => {
    const { wsClient } = await import('@/api/ws')
    return wsClient.rpc<T>(method, params ?? {})
  }
  return {
    call,
    createDocument: async (doc) => {
      await call('documents.create', { doc })
    },
    createBlock: async (block) => {
      await call('blocks.create', { block })
    },
    sendToAgent: async (chatRoomId, message) => {
      await call('chat_room.send', { chat_room_id: chatRoomId, message })
    },
  }
}

// ─── 存储实现（Electron IPC）─────────────────────────────────

function createStorage(pluginName: string): PluginStorage {
  const prefix = `plugin:${pluginName}:`
  return {
    get: async (key) => {
      return window.electronFS?.pluginStorageGet(prefix + key) ?? null
    },
    set: async (key, value) => {
      await window.electronFS?.pluginStorageSet(prefix + key, value)
    },
    remove: async (key) => {
      await window.electronFS?.pluginStorageRemove(prefix + key)
    },
  }
}

// ─── 数据目录实现（Electron IPC，限插件专属目录）──────────────

function createFs(pluginName: string): PluginFs {
  const efs = window.electronFS
  if (!efs) throw new Error('插件数据目录仅 Electron 环境可用')
  return {
    writeFile: (path, data) => efs.pluginFsWrite(pluginName, path, data),
    readFile: (path) => efs.pluginFsRead(pluginName, path),
    readDir: (path) => efs.pluginFsReadDir(pluginName, path),
    remove: (path) => efs.pluginFsRemove(pluginName, path),
    exists: (path) => efs.pluginFsExists(pluginName, path),
  }
}

// ─── PluginContext 构造 ──────────────────────────────────────

function createPluginContext(
  manifest: PluginManifest,
  disposables: Set<Disposable>,
): PluginContext {
  const pluginName = manifest.name

  const track = (d: Disposable): Disposable => {
    disposables.add(d)
    return d
  }

  return {
    pluginName,
    rpc: createRpc(),
    storage: createStorage(pluginName),
    fs: createFs(pluginName),

    ui: {
      /** 打开主区域页面 tab（页面 id 不带 plugin: 前缀，这里拼） */
      openPage(pageId: string): void {
        openPluginPage(pluginName, pageId)
      },
    },

    registerPanel(config: PanelConfig): Disposable {
      const panelId = `plugin:${pluginName}:${config.id}`
      usePluginStore.getState().addPanel({ panelId, config, pluginName })
      return track({
        dispose: () => {
          usePluginStore.getState().removePanel(panelId)
        },
      })
    },

    registerPage(config: PageConfig): Disposable {
      const pageId = `plugin:${pluginName}:${config.id}`
      usePluginStore.getState().addPage({ pageId, config, pluginName })
      return track({
        dispose: () => {
          usePluginStore.getState().removePage(pageId)
        },
      })
    },

    registerCommand(config: CommandConfig): Disposable {
      usePluginStore.getState().addCommand({ config, pluginName })
      return track({
        dispose: () => {
          usePluginStore.getState().removeCommand(config.name)
        },
      })
    },

    on(event, handler): Disposable {
      const key = event as string
      if (!eventListeners.has(key)) {
        eventListeners.set(key, new Set())
      }
      eventListeners.get(key)!.add(handler)
      return track({
        dispose: () => {
          eventListeners.get(key)?.delete(handler)
        },
      })
    },
  }
}

// ─── 页面打开（ActivityBar / 命令面板共用）───────────────────

/** 插件页面 tab id 形态：plugin:<pluginName>:<pageId> */
export function pluginPageTabId(pluginName: string, pageId: string): string {
  return `plugin:${pluginName}:${pageId}`
}

/** 打开插件页面成主区域 tab：确保已加载（拿到 mount 实现）再 openTab */
export async function openPluginPage(pluginName: string, pageId: string): Promise<void> {
  await ensurePluginLoaded(pluginName)
  const manifest = usePluginStore.getState().manifests.find((m) => m.name === pluginName)
  const page = manifest?.pages?.find((p) => p.id === pageId)
  useTabStore.getState().openTab({
    id: pluginPageTabId(pluginName, pageId),
    title: page?.title ?? pluginName,
    type: 'plugin',
  })
}

// ─── 事件分发（宿主事件源调用 emitPluginEvent，这里保留兼容）──

/** 事件监听器（event → Set of handlers） */
const eventListeners = new Map<string, Set<(data: unknown) => void>>()

/** 广播事件给插件监听器（宿主事件源调用） */
export function emitPluginEvent(event: string, data?: unknown): void {
  const handlers = eventListeners.get(event)
  if (!handlers) return
  for (const h of handlers) {
    try { h(data) } catch { /* 插件崩了不连累宿主 */ }
  }
}
