/**
 * PluginHost — 插件加载、求值、生命周期管理
 *
 * Electron main 扫描插件目录 → 读 manifest + 编译产物 → IPC 送 renderer →
 * 这里求值执行（new Function），插件调 __wemPlugin() 注册入口 →
 * PluginHost 调 activate(ctx) → 面板和命令出现在 UI 里。
 *
 * 卸载：调 deactivate() + 批量 dispose 所有注册。插件不写 deactivate
 * 也能干净拆掉（disposables 兜底）。
 */

import type {
  CommandConfig,
  Disposable,
  LoadedPlugin,
  PanelConfig,
  PluginContext,
  PluginEntry,
  PluginManifest,
  PluginRpc,
  PluginStorage,
} from './types'
import { wsClient } from '@/api/ws'
import { usePluginStore } from '@/stores/pluginStore'

// ─── 插件面板注册表（ActivityBar 和 layoutStore 从这里读）────

export interface PluginPanelEntry {
  config: PanelConfig
  pluginName: string
}

/** 已注册的面板（id → entry），pluginStore 从这里读给布局系统 */
const pluginPanels = new Map<string, PluginPanelEntry>()

/** 已注册的命令（name → entry），命令系统从这里读 */
const pluginCommands = new Map<string, { config: CommandConfig; pluginName: string }>()

/** 事件监听器（event → Set of handlers） */
const eventListeners = new Map<string, Set<(data: unknown) => void>>()

/** 已加载的插件 */
const loadedPlugins = new Map<string, LoadedPlugin>()

// ─── 面板/命令注册表的外部读取接口 ───────────────────────────

export function getPluginPanels(): PluginPanelEntry[] {
  return [...pluginPanels.values()]
}

export function getPluginCommands(): Array<{ config: CommandConfig; pluginName: string }> {
  return [...pluginCommands.values()]
}

export function getLoadedPlugins(): LoadedPlugin[] {
  return [...loadedPlugins.values()]
}

/** 广播事件给插件监听器（宿主事件源调用） */
export function emitPluginEvent(event: string, data?: unknown): void {
  const handlers = eventListeners.get(event)
  if (!handlers) return
  for (const h of handlers) {
    try { h(data) } catch { /* 插件崩了不连累宿主 */ }
  }
}

// ─── RPC 实现（复用宿主 WS 连接）─────────────────────────────

function createRpc(): PluginRpc {
  return {
    call: async <T>(method: string, params?: unknown): Promise<T> => {
      return wsClient.rpc<T>(method, params ?? {})
    },
    createDocument: async (doc) => {
      await wsClient.rpc('documents.create', { doc })
    },
    createBlock: async (block) => {
      await wsClient.rpc('blocks.create', { block })
    },
    sendToAgent: async (chatRoomId, message) => {
      await wsClient.rpc('chat_room.send', { chat_room_id: chatRoomId, message })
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

    registerPanel(config: PanelConfig): Disposable {
      const panelId = `plugin:${config.id}`
      pluginPanels.set(panelId, { config, pluginName })
      // 响应式 UI：pluginStore 更新后 ActivityBar 出现新图标
      usePluginStore.getState().addPanel({ panelId, config, pluginName, manifest })
      return track({
        dispose: () => {
          pluginPanels.delete(panelId)
          usePluginStore.getState().removePanel(panelId)
        },
      })
    },

    registerCommand(config: CommandConfig): Disposable {
      pluginCommands.set(config.name, { config, pluginName })
      usePluginStore.getState().addCommand({ config, pluginName })
      return track({
        dispose: () => {
          pluginCommands.delete(config.name)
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

// ─── 插件加载/卸载 ──────────────────────────────────────────

/**
 * 加载一个插件：求值编译产物、调 activate。
 * 编译产物调用 __wemPlugin(entry) 注册入口，宿主拿到 entry 后执行 activate。
 */
export async function loadPlugin(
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
    // new Function 的第二个参数是代码字符串，第一个参数是 __wemPlugin。
    // 代码执行时调用 __wemPlugin(entry)，我们把 entry 存起来。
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

  // 批量 dispose 所有注册（面板、命令、事件监听）
  for (const d of plugin.disposables) {
    try { d.dispose() } catch { /* 忽略单个清理失败 */ }
  }
  plugin.disposables.clear()
  plugin.status = 'inactive'

  loadedPlugins.delete(name)
  const store = usePluginStore.getState()
  store.setLoaded(store.loaded.filter((m) => m.name !== name))
}

/** 从 Electron main 收到插件列表后批量加载 */
export async function loadPluginsFromMain(
  plugins: Array<{ manifest: PluginManifest; code: string }>,
): Promise<void> {
  for (const { manifest, code } of plugins) {
    await loadPlugin(manifest, code)
  }
}
