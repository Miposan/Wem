/**
 * tabStore — 多组标签页（VS Code 式编辑器分栏）
 *
 * 所有「可打开的东西」都是标签页：document / file / agent / backlinks。
 * 标签页分属多个「组」（group），组水平排列 = 左右分栏。
 * 默认单栏；拖 tab 到编辑器边缘 = 新分栏；拖到别的组 = 移动；组空则移除。
 */

import { create } from 'zustand'

export type TabType = 'document' | 'file' | 'agent' | 'backlinks'

export interface TabInfo {
  /** 唯一 id：document 用 doc_id，file 用路径，agent/backlinks 用固定 id */
  id: string
  title: string
  icon?: string
  type: TabType
  /** type=file 时的本地路径 */
  filePath?: string
}

export interface TabGroup {
  id: string
  tabs: TabInfo[]
  activeTabId: string | null
  /** 宽度比例（默认 1，分割线拖拽调整） */
  flex: number
}

interface TabStore {
  groups: TabGroup[]
  activeGroupId: string | null

  openTab: (tab: TabInfo) => void
  closeTab: (tabId: string) => void
  switchTab: (tabId: string) => void
  /** 拖 tab 到另一组 */
  moveTabToGroup: (tabId: string, groupId: string) => void
  /** 拖 tab 到编辑器左/右边缘 → 新建分栏 */
  splitTab: (tabId: string, side: 'left' | 'right') => void
  /** 组内重排：把 tab 移到指定下标 */
  reorderTab: (groupId: string, tabId: string, toIndex: number) => void
  setGroupFlex: (groupId: string, flex: number) => void
  updateTab: (tabId: string, updates: Partial<TabInfo>) => void
  closeAllTabs: () => void
  closeOtherTabs: (tabId: string) => void
}

export const AGENT_TAB: TabInfo = { id: 'agent', title: 'Agent', type: 'agent' }
export const BACKLINKS_TAB: TabInfo = { id: 'backlinks', title: '反链', type: 'backlinks' }

let groupSeq = 1
const nextGroupId = () => `g${++groupSeq}`

const newGroup = (tabs: TabInfo[], activeTabId: string | null): TabGroup => ({
  id: nextGroupId(),
  tabs,
  activeTabId,
  flex: 1,
})

/** 默认：单栏（空） */
const DEFAULT_GROUPS: TabGroup[] = [{ id: 'g1', tabs: [], activeTabId: null, flex: 1 }]

function findGroup(groups: TabGroup[], tabId: string): TabGroup | undefined {
  return groups.find((g) => g.tabs.some((t) => t.id === tabId))
}

export const useTabStore = create<TabStore>()((set) => ({
  groups: DEFAULT_GROUPS,
  activeGroupId: DEFAULT_GROUPS[0].id,

  openTab: (tab) =>
    set((state) => {
      const existing = findGroup(state.groups, tab.id)
      if (existing) {
        return {
          activeGroupId: existing.id,
          groups: state.groups.map((g) =>
            g.id === existing.id ? { ...g, activeTabId: tab.id } : g,
          ),
        }
      }
      const gid = state.activeGroupId ?? state.groups[0]?.id
      return {
        activeGroupId: gid,
        groups: state.groups.map((g) =>
          g.id === gid ? { ...g, tabs: [...g.tabs, tab], activeTabId: tab.id } : g,
        ),
      }
    }),

  closeTab: (tabId) =>
    set((state) => {
      const groups = state.groups
        .map((g) => {
          if (!g.tabs.some((t) => t.id === tabId)) return g
          const tabs = g.tabs.filter((t) => t.id !== tabId)
          const activeTabId =
            g.activeTabId === tabId ? (tabs[tabs.length - 1]?.id ?? null) : g.activeTabId
          return { ...g, tabs, activeTabId }
        })
        .filter((g) => g.tabs.length > 0)

      if (groups.length === 0) groups.push(newGroup([], null))
      return { groups }
    }),

  switchTab: (tabId) =>
    set((state) => {
      const g = findGroup(state.groups, tabId)
      if (!g) return {}
      return {
        activeGroupId: g.id,
        groups: state.groups.map((x) => (x.id === g.id ? { ...x, activeTabId: tabId } : x)),
      }
    }),

  moveTabToGroup: (tabId, groupId) =>
    set((state) => {
      const from = findGroup(state.groups, tabId)
      if (!from || from.id === groupId) return {}
      const tab = from.tabs.find((t) => t.id === tabId)!

      const groups = state.groups
        .map((g) => {
          if (g.id === from.id) {
            const tabs = g.tabs.filter((t) => t.id !== tabId)
            const activeTabId =
              g.activeTabId === tabId ? (tabs[tabs.length - 1]?.id ?? null) : g.activeTabId
            return { ...g, tabs, activeTabId }
          }
          if (g.id === groupId) return { ...g, tabs: [...g.tabs, tab], activeTabId: tabId }
          return g
        })
        .filter((g) => g.tabs.length > 0)

      return { groups, activeGroupId: groupId }
    }),

  splitTab: (tabId, side) =>
    set((state) => {
      const fromIdx = state.groups.findIndex((g) => g.tabs.some((t) => t.id === tabId))
      if (fromIdx < 0) return {}
      const from = state.groups[fromIdx]
      const tab = from.tabs.find((t) => t.id === tabId)!

      const fromTabs = from.tabs.filter((t) => t.id !== tabId)
      const fromActive =
        from.activeTabId === tabId ? (fromTabs[fromTabs.length - 1]?.id ?? null) : from.activeTabId
      const target = newGroup([tab], tabId)

      let groups: TabGroup[]
      if (fromTabs.length === 0) {
        groups = state.groups.map((g) => (g.id === from.id ? target : g))
      } else {
        groups = state.groups.map((g) =>
          g.id === from.id ? { ...g, tabs: fromTabs, activeTabId: fromActive } : g,
        )
        const newFromIdx = groups.findIndex((g) => g.id === from.id)
        groups.splice(side === 'left' ? newFromIdx : newFromIdx + 1, 0, target)
      }
      return { groups, activeGroupId: target.id }
    }),

  reorderTab: (groupId, tabId, toIndex) =>
    set((state) => ({
      groups: state.groups.map((g) => {
        if (g.id !== groupId) return g
        const fromIndex = g.tabs.findIndex((t) => t.id === tabId)
        if (fromIndex < 0) return g
        const tabs = [...g.tabs]
        const [moved] = tabs.splice(fromIndex, 1)
        tabs.splice(toIndex, 0, moved)
        return { ...g, tabs }
      }),
    })),

  setGroupFlex: (groupId, flex) =>
    set((state) => ({
      groups: state.groups.map((g) =>
        g.id === groupId ? { ...g, flex: Math.max(0.2, flex) } : g,
      ),
    })),

  updateTab: (tabId, updates) =>
    set((state) => ({
      groups: state.groups.map((g) => ({
        ...g,
        tabs: g.tabs.map((t) => (t.id === tabId ? { ...t, ...updates } : t)),
      })),
    })),

  closeAllTabs: () =>
    set((state) => ({
      groups: state.groups.map((g) => ({ ...g, tabs: [], activeTabId: null })),
    })),

  closeOtherTabs: (tabId) =>
    set((state) => ({
      groups: state.groups.map((g) =>
        g.tabs.some((t) => t.id === tabId)
          ? { ...g, tabs: g.tabs.filter((t) => t.id === tabId), activeTabId: tabId }
          : g,
      ),
    })),
}))
