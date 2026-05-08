/**
 * layoutStore — 侧边栏 + ActivityBar 布局管理
 *
 * - 左右两个侧边栏，每个有多个 tab（同一时间只显示一个）
 * - 左右 ActivityBar 支持点击切换面板 + 拖拽移动面板到对侧
 * - 布局持久化到 localStorage
 */

import { createContext, useContext, useState, useCallback, useEffect, useMemo, type ReactNode } from 'react'
import { type PanelType, PANEL_REGISTRY, getRegisteredPanelTypes } from '@/components/layout/panelRegistry'

// ─── Types ───

export type SlotPosition = 'left' | 'right'

export interface PanelConfig {
  id: string
  type: PanelType
  slot: SlotPosition
  order: number
}

export interface SidebarState {
  collapsed: boolean
  size: number
  activeTab: string | null
}

// ─── 持久化 schema ───

const CURRENT_LAYOUT_VERSION = 6

interface PersistedLayoutState {
  version: number
  panels: PanelConfig[]
  sidebars: Record<SlotPosition, SidebarState>
}

interface LayoutState {
  panels: PanelConfig[]
  sidebars: Record<SlotPosition, SidebarState>
}

interface LayoutActions {
  toggleSidebar: (slot: SlotPosition) => void
  setSidebarActiveTab: (slot: SlotPosition, panelId: string | null) => void
  setSidebarSize: (slot: SlotPosition, size: number) => void
  movePanel: (panelId: string, targetSlot: SlotPosition) => void
  getSlotPanels: (slot: SlotPosition) => PanelConfig[]
  getSidebarState: (slot: SlotPosition) => SidebarState
  resetLayout: () => void
}

type LayoutStore = LayoutState & LayoutActions

const LayoutContext = createContext<LayoutStore | null>(null)

// ─── 默认配置 ───

function buildDefaultPanels(): PanelConfig[] {
  return getRegisteredPanelTypes().map((type, index) => {
    const def = PANEL_REGISTRY[type]
    return { id: type, type, slot: def.defaultSlot, order: index }
  })
}

function firstPanelId(slot: SlotPosition, panels: PanelConfig[]): string | null {
  const sorted = panels.filter(p => p.slot === slot).sort((a, b) => a.order - b.order)
  return sorted.length > 0 ? sorted[0].id : null
}

function buildDefaultSidebars(panels: PanelConfig[]): Record<SlotPosition, SidebarState> {
  return {
    left: { collapsed: false, size: 260, activeTab: firstPanelId('left', panels) },
    right: { collapsed: false, size: 224, activeTab: firstPanelId('right', panels) },
  }
}

function getDefaultState(): LayoutState {
  const panels = buildDefaultPanels()
  return { panels, sidebars: buildDefaultSidebars(panels) }
}

// ─── 持久化与迁移 ───

const STORAGE_KEY = 'wem-layout'

function migrateLayoutState(raw: unknown): LayoutState | null {
  if (!raw || typeof raw !== 'object') return null
  const data = raw as Record<string, unknown>

  if (data.version === CURRENT_LAYOUT_VERSION) {
    const state = data as unknown as PersistedLayoutState
    if (!Array.isArray(state.panels) || typeof state.sidebars !== 'object') return null
    return { panels: state.panels, sidebars: state.sidebars as Record<SlotPosition, SidebarState> }
  }

  return migrateOld(data)
}

function migrateOld(data: Record<string, unknown>): LayoutState {
  const oldPanels = (data.panels as Array<Record<string, unknown>> | undefined) ?? []
  const panels: PanelConfig[] = oldPanels
    .map(p => {
      const type = p.type as string
      if (!PANEL_REGISTRY[type as PanelType]) return null
      return {
        id: (p.id as string) || type,
        type: type as PanelType,
        slot: (p.slot as SlotPosition) ?? 'left',
        order: (p.order as number) ?? 0,
      }
    })
    .filter((p): p is PanelConfig => p !== null)

  const registeredTypes = getRegisteredPanelTypes()
  const existingIds = new Set(panels.map(p => p.id))
  let nextOrder = panels.length > 0 ? Math.max(...panels.map(p => p.order)) + 1 : 0
  for (const type of registeredTypes) {
    if (!existingIds.has(type)) {
      const def = PANEL_REGISTRY[type]
      panels.push({ id: type, type, slot: def.defaultSlot, order: nextOrder++ })
    }
  }

  const oldSlots = data.slots as Record<string, { size?: number }> | undefined
  const oldSidebars = data.sidebars as Record<string, { collapsed?: boolean; size?: number; activeTab?: string }> | undefined

  const sidebars: Record<SlotPosition, SidebarState> = {
    left: {
      collapsed: oldSidebars?.left?.collapsed ?? false,
      size: oldSidebars?.left?.size ?? oldSlots?.left?.size ?? 260,
      activeTab: oldSidebars?.left?.activeTab ?? firstPanelId('left', panels),
    },
    right: {
      collapsed: oldSidebars?.right?.collapsed ?? false,
      size: oldSidebars?.right?.size ?? oldSlots?.right?.size ?? 224,
      activeTab: oldSidebars?.right?.activeTab ?? firstPanelId('right', panels),
    },
  }

  return { panels, sidebars }
}

function loadState(): LayoutState | null {
  try {
    const raw = localStorage.getItem(STORAGE_KEY)
    if (!raw) return null
    return migrateLayoutState(JSON.parse(raw))
  } catch {
    return null
  }
}

function saveState(state: LayoutState) {
  try {
    const persisted: PersistedLayoutState = { version: CURRENT_LAYOUT_VERSION, ...state }
    localStorage.setItem(STORAGE_KEY, JSON.stringify(persisted))
  } catch { /* ignore */ }
}

// ─── Provider ───

export function LayoutProvider({ children }: { children: ReactNode }) {
  const [state, setState] = useState<LayoutState>(() => loadState() || getDefaultState())

  useEffect(() => { saveState(state) }, [state])

  const toggleSidebar = useCallback((slot: SlotPosition) => {
    setState(prev => ({
      ...prev,
      sidebars: {
        ...prev.sidebars,
        [slot]: { ...prev.sidebars[slot], collapsed: !prev.sidebars[slot].collapsed },
      },
    }))
  }, [])

  const setSidebarActiveTab = useCallback((slot: SlotPosition, panelId: string | null) => {
    setState(prev => {
      const sidebar = prev.sidebars[slot]
      // 点击同一个 tab → 折叠/展开侧边栏
      if (sidebar.activeTab === panelId && !sidebar.collapsed) {
        return {
          ...prev,
          sidebars: { ...prev.sidebars, [slot]: { ...sidebar, collapsed: true } },
        }
      }
      // 点击不同 tab 或侧边栏折叠时 → 切换到该面板并展开
      return {
        ...prev,
        sidebars: { ...prev.sidebars, [slot]: { ...sidebar, activeTab: panelId, collapsed: false } },
      }
    })
  }, [])

  const setSidebarSize = useCallback((slot: SlotPosition, size: number) => {
    setState(prev => ({
      ...prev,
      sidebars: {
        ...prev.sidebars,
        [slot]: { ...prev.sidebars[slot], size },
      },
    }))
  }, [])

  const movePanel = useCallback((panelId: string, targetSlot: SlotPosition) => {
    setState(prev => {
      const slotPanels = prev.panels.filter(sp => sp.slot === targetSlot && sp.id !== panelId)
      const maxOrder = slotPanels.length > 0 ? Math.max(...slotPanels.map(sp => sp.order)) : -1

      const panels = prev.panels.map(p =>
        p.id === panelId ? { ...p, slot: targetSlot, order: maxOrder + 1 } : p
      )

      // 移动后自动设为 active tab 并展开
      const sidebars = { ...prev.sidebars }
      sidebars[targetSlot] = { ...sidebars[targetSlot], activeTab: panelId, collapsed: false }

      // 如果源侧边栏的 activeTab 是被移走的面板，切换到第一个
      const sourceSlot = prev.panels.find(p => p.id === panelId)?.slot
      if (sourceSlot && sourceSlot !== targetSlot && sidebars[sourceSlot].activeTab === panelId) {
        const remaining = panels.filter(p => p.slot === sourceSlot)
        sidebars[sourceSlot] = {
          ...sidebars[sourceSlot],
          activeTab: remaining.length > 0 ? remaining[0].id : null,
        }
      }

      return { panels, sidebars }
    })
  }, [])

  const getSlotPanels = useCallback((slot: SlotPosition): PanelConfig[] => {
    return state.panels.filter(p => p.slot === slot).sort((a, b) => a.order - b.order)
  }, [state.panels])

  const getSidebarState = useCallback((slot: SlotPosition): SidebarState => {
    return state.sidebars[slot]
  }, [state.sidebars])

  const resetLayout = useCallback(() => { setState(getDefaultState()) }, [])

  const store: LayoutStore = useMemo(() => ({
    ...state,
    toggleSidebar,
    setSidebarActiveTab,
    setSidebarSize,
    movePanel,
    getSlotPanels,
    getSidebarState,
    resetLayout,
  }), [state, toggleSidebar, setSidebarActiveTab, setSidebarSize, movePanel, getSlotPanels, getSidebarState, resetLayout])

  return <LayoutContext.Provider value={store}>{children}</LayoutContext.Provider>
}

export function useLayoutStore(): LayoutStore {
  const store = useContext(LayoutContext)
  if (!store) throw new Error('useLayoutStore must be used within LayoutProvider')
  return store
}
