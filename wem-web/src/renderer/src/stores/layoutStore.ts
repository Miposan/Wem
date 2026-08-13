/**
 * layoutStore — 侧边栏 + ActivityBar 布局管理
 *
 * - 左右两个侧边栏，每个有多个 tab（同一时间只显示一个）
 * - 左右 ActivityBar 支持点击切换面板 + 拖拽移动面板到对侧
 * - 布局持久化到 localStorage（zustand persist）
 *
 * 注意：persist 存储格式为 { state, version }，与旧手写格式
 * { version, panels, sidebars } 不兼容 —— 升级后旧布局重置为默认。
 * merge 中保留了对「已注册但未持久化」面板的补全逻辑，确保
 * 未来新增面板类型时，旧持久化数据里也能自动补上。
 */

import { create } from 'zustand'
import { persist } from 'zustand/middleware'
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

interface LayoutState {
  panels: PanelConfig[]
  sidebars: Record<SlotPosition, SidebarState>
}

interface LayoutActions {
  toggleSidebar: (slot: SlotPosition) => void
  setSidebarActiveTab: (slot: SlotPosition, panelId: string | null) => void
  setSidebarSize: (slot: SlotPosition, size: number) => void
  movePanel: (panelId: string, targetSlot: SlotPosition) => void
  resetLayout: () => void
}

type LayoutStore = LayoutState & LayoutActions

// ─── 默认配置 ───

function buildDefaultPanels(): PanelConfig[] {
  return getRegisteredPanelTypes().map((type, index) => {
    const def = PANEL_REGISTRY[type]
    return { id: type, type, slot: def.defaultSlot, order: index }
  })
}

function firstPanelId(slot: SlotPosition, panels: PanelConfig[]): string | null {
  const sorted = panels.filter((p) => p.slot === slot).sort((a, b) => a.order - b.order)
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

// ─── Store ───

export const useLayoutStore = create<LayoutStore>()(
  persist(
    (set) => ({
      ...getDefaultState(),

      toggleSidebar: (slot) =>
        set((state) => ({
          sidebars: {
            ...state.sidebars,
            [slot]: { ...state.sidebars[slot], collapsed: !state.sidebars[slot].collapsed },
          },
        })),

      setSidebarActiveTab: (slot, panelId) =>
        set((state) => {
          const sidebar = state.sidebars[slot]
          // 点击同一个 tab → 折叠/展开侧边栏
          if (sidebar.activeTab === panelId && !sidebar.collapsed) {
            return {
              sidebars: { ...state.sidebars, [slot]: { ...sidebar, collapsed: true } },
            }
          }
          // 点击不同 tab 或侧边栏折叠时 → 切换到该面板并展开
          return {
            sidebars: { ...state.sidebars, [slot]: { ...sidebar, activeTab: panelId, collapsed: false } },
          }
        }),

      setSidebarSize: (slot, size) =>
        set((state) => ({
          sidebars: { ...state.sidebars, [slot]: { ...state.sidebars[slot], size } },
        })),

      movePanel: (panelId, targetSlot) =>
        set((state) => {
          const slotPanels = state.panels.filter((sp) => sp.slot === targetSlot && sp.id !== panelId)
          const maxOrder = slotPanels.length > 0 ? Math.max(...slotPanels.map((sp) => sp.order)) : -1

          const panels = state.panels.map((p) =>
            p.id === panelId ? { ...p, slot: targetSlot, order: maxOrder + 1 } : p,
          )

          // 移动后自动设为 active tab 并展开
          const sidebars = { ...state.sidebars }
          sidebars[targetSlot] = { ...sidebars[targetSlot], activeTab: panelId, collapsed: false }

          // 如果源侧边栏的 activeTab 是被移走的面板，切换到第一个
          const sourceSlot = state.panels.find((p) => p.id === panelId)?.slot
          if (sourceSlot && sourceSlot !== targetSlot && sidebars[sourceSlot].activeTab === panelId) {
            const remaining = panels.filter((p) => p.slot === sourceSlot)
            sidebars[sourceSlot] = {
              ...sidebars[sourceSlot],
              activeTab: remaining.length > 0 ? remaining[0].id : null,
            }
          }

          return { panels, sidebars }
        }),

      resetLayout: () => set(getDefaultState()),
    }),
    {
      name: 'wem-layout',
      version: 1,
      partialize: (s) => ({ panels: s.panels, sidebars: s.sidebars }),
      // 补全 + 清理：持久化数据中缺失的已注册面板自动追加；已从 registry 移除的
      // 幽灵面板（如旧的 'file-tree' → 现在的 'files'/'documents'）过滤掉，
      // 否则 ActivityBar 出现无图标按钮、侧栏因 getPanelDefinition 返回 undefined 空白。
      merge: (persisted, current) => {
        const p = (persisted ?? {}) as Partial<LayoutState>
        const validIds = new Set(current.panels.map((x) => x.id))
        const persistedPanels = (p.panels ?? []).filter((x) => validIds.has(x.id))
        const existing = new Set(persistedPanels.map((x) => x.id))

        let nextOrder = persistedPanels.length > 0
          ? Math.max(...persistedPanels.map((x) => x.order)) + 1
          : 0

        const panels = [...persistedPanels]
        for (const def of current.panels) {
          if (!existing.has(def.id)) {
            panels.push({ ...def, order: nextOrder++ })
          }
        }

        // sidebars.activeTab 指向被过滤面板时，回退到该侧第一个有效面板，避免侧栏空白
        const sidebars = { ...current.sidebars, ...(p.sidebars ?? {}) }
        for (const slot of ['left', 'right'] as const) {
          const s = sidebars[slot]
          if (s?.activeTab && !validIds.has(s.activeTab)) {
            const first = panels.filter((x) => x.slot === slot).sort((a, b) => a.order - b.order)[0]
            sidebars[slot] = { ...s, activeTab: first?.id ?? null }
          }
        }

        return {
          ...current,
          panels,
          sidebars,
        }
      },
    },
  ),
)
