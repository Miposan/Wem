/**
 * Plugins — 插件系统入口
 *
 * 导出 PluginHost 的公开 API 和挂载点组件。
 * App 启动时调 initPlugins：拉 manifest 列表注册入口（插件代码零执行），
 * 点击入口时按需加载。页面挂载点 PluginPage 由 EditorArea 渲染。
 */

export {
  setManifests, ensurePluginLoaded, unloadPlugin, openPluginPage, pluginPageTabId,
  isPluginLoaded, getLoadedPlugins, emitPluginEvent,
} from './host'
export { PluginPanel } from './PluginPanel'
export { PluginPage } from './PluginPage'
export type {
  PluginManifest, PluginContext, PanelConfig, PageConfig, CommandConfig, Disposable,
  PluginRpc, PluginStorage, PluginFs, PluginEvent, LoadedPlugin, ManifestPage, ManifestPanel, ManifestSetting,
} from './types'
