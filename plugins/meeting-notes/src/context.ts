/**
 * 类型桥 — 宿主插件 API 的类型面
 *
 * import type 引用宿主 wem-web 的 PluginContext 等类型（构建期擦除，
 * 运行时零依赖：产物里没有任何宿主代码）。__wemPlugin 是宿主注入的
 * 全局注册回调，这里补上声明。
 */
import type { PluginContext, PluginEntry } from '@wem/plugins/types'

export type { PluginContext, PluginEntry }

declare global {
  // eslint-disable-next-line no-unused-vars
  const __wemPlugin: (entry: PluginEntry) => void
}
