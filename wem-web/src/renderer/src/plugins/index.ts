/**
 * Plugins — 插件系统入口
 *
 * 导出 PluginHost 的公开 API 和 PluginPanel 组件。
 * Electron main 在 App 启动时送插件列表过来，renderer 的 App.tsx 调
 * loadPluginsFromMain 加载全部插件。
 */

export { loadPluginsFromMain, unloadPlugin, getPluginPanels, getPluginCommands, getLoadedPlugins, emitPluginEvent } from './host'
export { PluginPanel } from './PluginPanel'
export type { PluginManifest, PluginContext, PanelConfig, CommandConfig, Disposable, PluginRpc, PluginStorage, PluginEvent, LoadedPlugin } from './types'
