/**
 * pluginStore — 插件面板/命令的响应式状态
 *
 * PluginHost 往这里写入面板注册（pluginPanels 数组变化触发 UI 更新），
 * ActivityBar 和 SidebarSlot 从这里读插件面板（与内置面板并行渲染）。
 * 命令表同理：命令补全从这里读插件命令。
 */

import { create } from 'zustand'
import type { PanelConfig, CommandConfig, PluginManifest } from '@/plugins/types'

// ─── 类型 ─────────────────────────────────────────────────────

export interface PluginPanelItem {
  /** 面板全局 ID（plugin: 前缀 + 插件自己声明的 id） */
  panelId: string
  config: PanelConfig
  pluginName: string
  manifest: PluginManifest
}

export interface PluginCommandItem {
  config: CommandConfig
  pluginName: string
}

interface PluginState {
  /** 已注册的面板（ActivityBar 渲染图标） */
  panels: PluginPanelItem[]
  /** 已注册的命令（/ 命令补全） */
  commands: PluginCommandItem[]
  /** 已加载的插件列表（关于页显示） */
  loaded: PluginManifest[]
  /** 加载错误信息 */
  errors: Array<{ name: string; error: string }>
}

interface PluginActions {
  addPanel: (item: PluginPanelItem) => void
  removePanel: (panelId: string) => void
  addCommand: (item: PluginCommandItem) => void
  removeCommand: (name: string) => void
  setLoaded: (manifests: PluginManifest[]) => void
  addError: (name: string, error: string) => void
}

// ─── Store ────────────────────────────────────────────────────

export const usePluginStore = create<PluginState & PluginActions>()((set) => ({
  panels: [],
  commands: [],
  loaded: [],
  errors: [],

  addPanel: (item) =>
    set((s) => ({
      panels: [...s.panels.filter((p) => p.panelId !== item.panelId), item],
    })),

  removePanel: (panelId) =>
    set((s) => ({ panels: s.panels.filter((p) => p.panelId !== panelId) })),

  addCommand: (item) =>
    set((s) => ({
      commands: [...s.commands.filter((c) => c.config.name !== item.config.name), item],
    })),

  removeCommand: (name) =>
    set((s) => ({ commands: s.commands.filter((c) => c.config.name !== name) })),

  setLoaded: (manifests) => set({ loaded: manifests }),

  addError: (name, error) =>
    set((s) => ({ errors: [...s.errors.filter((e) => e.name !== name), { name, error }] })),
}))
