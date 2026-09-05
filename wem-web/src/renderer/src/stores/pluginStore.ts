/**
 * pluginStore — 插件系统的响应式状态
 *
 * manifests：全部已发现的插件声明（未加载也算），ActivityBar 从这里
 * 渲染入口图标（manifest 贡献点，插件代码零执行）。
 * pages/panels/commands：运行时注册的挂载点实现（activate 后可用）。
 * ActivityBar 点击入口时经 ensurePluginLoaded 按需加载，再渲染实现。
 */

import { create } from 'zustand'
import type { PanelConfig, PageConfig, CommandConfig, PluginManifest } from '@/plugins/types'

// ─── 类型 ─────────────────────────────────────────────────────

export interface PluginPanelItem {
  /** 面板全局 ID（plugin: 前缀 + 插件自己声明的 id） */
  panelId: string
  config: PanelConfig
  pluginName: string
}

export interface PluginPageItem {
  /** 页面全局 ID（plugin: 前缀 + 插件声明的 id，同时是 tab id） */
  pageId: string
  config: PageConfig
  pluginName: string
}

export interface PluginCommandItem {
  config: CommandConfig
  pluginName: string
}

interface PluginState {
  /** 已发现的插件 manifest（含未加载；入口图标的来源） */
  manifests: PluginManifest[]
  /** 已注册的面板实现（SidebarSlot 渲染用） */
  panels: PluginPanelItem[]
  /** 已注册的页面实现（EditorArea 渲染用） */
  pages: PluginPageItem[]
  /** 已注册的命令（命令面板用） */
  commands: PluginCommandItem[]
  /** 已加载的插件列表（关于页显示） */
  loaded: PluginManifest[]
  /** 加载错误信息 */
  errors: Array<{ name: string; error: string }>

  /** 全量替换 manifest 列表（启动拉取 + 热加载推送） */
  setManifests: (manifests: PluginManifest[]) => void
  addPanel: (item: PluginPanelItem) => void
  removePanel: (panelId: string) => void
  addPage: (item: PluginPageItem) => void
  removePage: (pageId: string) => void
  addCommand: (item: PluginCommandItem) => void
  removeCommand: (name: string) => void
  setLoaded: (manifests: PluginManifest[]) => void
  addError: (name: string, error: string) => void
}

// ─── Store ────────────────────────────────────────────────────

export const usePluginStore = create<PluginState>()((set) => ({
  manifests: [],
  panels: [],
  pages: [],
  commands: [],
  loaded: [],
  errors: [],

  setManifests: (manifests) => set({ manifests }),

  addPanel: (item) =>
    set((s) => ({
      panels: [...s.panels.filter((p) => p.panelId !== item.panelId), item],
    })),

  removePanel: (panelId) => set((s) => ({ panels: s.panels.filter((p) => p.panelId !== panelId) })),

  addPage: (item) =>
    set((s) => ({
      pages: [...s.pages.filter((p) => p.pageId !== item.pageId), item],
    })),

  removePage: (pageId) => set((s) => ({ pages: s.pages.filter((p) => p.pageId !== pageId) })),

  addCommand: (item) =>
    set((s) => ({
      commands: [...s.commands.filter((c) => c.config.name !== item.config.name), item],
    })),

  removeCommand: (name) => set((s) => ({ commands: s.commands.filter((c) => c.config.name !== name) })),

  setLoaded: (manifests) => set({ loaded: manifests }),

  addError: (name, error) =>
    set((s) => ({ errors: [...s.errors.filter((e) => e.name !== name), { name, error }] })),
}))
