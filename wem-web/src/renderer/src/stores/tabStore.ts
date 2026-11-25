/**
 * tabStore — 多组标签页（VS Code 式编辑器分栏）
 *
 * 所有「可打开的东西」都是标签页：document / file / agent / plugin。
 * 标签页分属多个「组」（group），组水平排列 = 左右分栏。
 * 默认单栏；拖 tab 到编辑器边缘 = 新分栏；拖到别的组 = 移动；组空则移除。
 *
 * flex 规则：组增减时自动重置为等宽（flex=1），只有拖分割线时才产生非均匀值。
 * 这样「分栏 → 移回」后不会残留旧宽度，和 VS Code 行为一致。
 */

import { create } from 'zustand'

export type TabType = 'document' | 'file' | 'agent' | 'assistant' | 'plugin'

export interface TabInfo {
  id: string
  title: string
  icon?: string
  type: TabType
  filePath?: string
  /** 文档标签页所在的工作空间；别的类型的标签页没有。 */
  workspace?: string
}

export interface TabGroup {
  id: string
  tabs: TabInfo[]
  activeTabId: string | null
  flex: number
}

interface TabStore {
  groups: TabGroup[]
  activeGroupId: string | null

  openTab: (tab: TabInfo) => void
  closeTab: (tabId: string) => void
  switchTab: (tabId: string) => void
  moveTabToGroup: (tabId: string, groupId: string) => void
  splitTab: (tabId: string, side: 'left' | 'right') => void
  reorderTab: (groupId: string, tabId: string, toIndex: number) => void
  setGroupFlex: (groupId: string, flex: number) => void
  updateTab: (tabId: string, updates: Partial<TabInfo>) => void
  closeAllTabs: () => void
  closeOtherTabs: (tabId: string) => void
  /** 关掉一个工作空间里的全部文档标签页。工作空间关掉之后留着也打不开。 */
  closeTabsOfWorkspace: (workspace: string) => void
}

export const AGENT_TAB: TabInfo = { id: 'agent', title: '对话', type: 'agent' }
/** 全局助手 tab（跨文件夹陪伴对话；与文件夹对话 tab 并存，可分栏同屏） */
export const ASSISTANT_TAB: TabInfo = { id: 'assistant', title: '助手', type: 'assistant' }

let groupSeq = 1
const nextGroupId = () => `g${++groupSeq}`

const newGroup = (tabs: TabInfo[], activeTabId: string | null): TabGroup => ({
  id: nextGroupId(),
  tabs,
  activeTabId,
  flex: 1,
})

const DEFAULT_GROUPS: TabGroup[] = [{ id: 'g1', tabs: [], activeTabId: null, flex: 1 }]

function findGroup(groups: TabGroup[], tabId: string): TabGroup | undefined {
  return groups.find((g) => g.tabs.some((t) => t.id === tabId))
}

/** 组数量变化时重置所有 flex 为 1（等宽分配） */
function normalizeFlex(groups: TabGroup[]): TabGroup[] {
  return groups.map((g) => ({ ...g, flex: 1 }))
}

/** 从各组里去掉一批标签页。被清空的组删掉；组数变了就重置 flex，全空了留一个空组。 */
function withoutTabs(groups: TabGroup[], drop: (tab: TabInfo) => boolean): TabGroup[] {
  const filtered = groups
    .map((g) => {
      if (!g.tabs.some(drop)) return g
      const tabs = g.tabs.filter((t) => !drop(t))
      // 活动的那一个被去掉了就退到剩下来的最后一个
      const activeTabId =
        g.activeTabId !== null && tabs.some((t) => t.id === g.activeTabId)
          ? g.activeTabId
          : (tabs[tabs.length - 1]?.id ?? null)
      return { ...g, tabs, activeTabId }
    })
    .filter((g) => g.tabs.length > 0)
  if (filtered.length === groups.length) return filtered
  return normalizeFlex(filtered.length === 0 ? [newGroup([], null)] : filtered)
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
    set((state) => ({ groups: withoutTabs(state.groups, (t) => t.id === tabId) })),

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

      const filtered = state.groups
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

      // 组数量变了（from 被移除）→ 重置 flex
      const groups = filtered.length !== state.groups.length ? normalizeFlex(filtered) : filtered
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
      const groupCountChanged = fromTabs.length === 0
        ? false // 源组仅一个 tab → 新组替换原位，组数不变
        : true  // 源组有剩余 tab → 新增一组
      if (fromTabs.length === 0) {
        groups = state.groups.map((g) => (g.id === from.id ? target : g))
      } else {
        groups = state.groups.map((g) =>
          g.id === from.id ? { ...g, tabs: fromTabs, activeTabId: fromActive } : g,
        )
        const newFromIdx = groups.findIndex((g) => g.id === from.id)
        groups.splice(side === 'left' ? newFromIdx : newFromIdx + 1, 0, target)
      }
      // 组数变化时重置 flex；组数不变（原地替换）时保留用户的 resize 状态
      return {
        groups: groupCountChanged ? normalizeFlex(groups) : groups,
        activeGroupId: target.id,
      }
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

  closeTabsOfWorkspace: (workspace) =>
    set((state) => ({ groups: withoutTabs(state.groups, (t) => t.workspace === workspace) })),
}))
