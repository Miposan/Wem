/**
 * tabStore — 标签页状态管理
 *
 * 管理打开的文档标签页列表和当前活跃标签。
 */

import { create } from 'zustand'

export type TabType = 'document' | 'file'

export interface TabInfo {
  id: string
  title: string
  icon?: string
  type: TabType
  filePath?: string
}

interface TabStore {
  tabs: TabInfo[]
  activeTabId: string | null
  openTab: (tab: TabInfo) => void
  closeTab: (id: string) => void
  switchTab: (id: string) => void
  updateTab: (id: string, updates: Partial<TabInfo>) => void
  closeAllTabs: () => void
  closeOtherTabs: (id: string) => void
}

export const useTabStore = create<TabStore>()((set) => ({
  tabs: [],
  activeTabId: null,

  openTab: (tab) =>
    set((state) => {
      // 已存在则仅激活，否则追加
      if (state.tabs.some((t) => t.id === tab.id)) {
        return { activeTabId: tab.id }
      }
      return { tabs: [...state.tabs, tab], activeTabId: tab.id }
    }),

  closeTab: (id) =>
    set((state) => {
      const idx = state.tabs.findIndex((t) => t.id === id)
      if (idx === -1) return state

      const tabs = state.tabs.filter((t) => t.id !== id)
      let activeTabId = state.activeTabId

      // 关闭的是当前标签 → 选相邻标签
      if (activeTabId === id) {
        if (tabs.length === 0) {
          activeTabId = null
        } else if (idx < tabs.length) {
          activeTabId = tabs[idx].id
        } else {
          activeTabId = tabs[tabs.length - 1].id
        }
      }

      return { tabs, activeTabId }
    }),

  switchTab: (id) => set({ activeTabId: id }),

  updateTab: (id, updates) =>
    set((state) => ({
      tabs: state.tabs.map((t) => (t.id === id ? { ...t, ...updates } : t)),
    })),

  closeAllTabs: () => set({ tabs: [], activeTabId: null }),

  closeOtherTabs: (id) =>
    set((state) => {
      const tab = state.tabs.find((t) => t.id === id)
      if (!tab) return state
      return { tabs: [tab], activeTabId: id }
    }),
}))
