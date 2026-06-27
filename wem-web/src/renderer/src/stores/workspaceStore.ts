/**
 * workspaceStore — 窗口化面板布局管理
 *
 * 管理右侧弹性区域的 4 个 slot：
 *   slot 0: 中列上   slot 1: 中列下
 *   slot 2: 右列上   slot 3: 右列下
 *
 * - 面板可打开/关闭/交换位置
 * - 列宽、分栏比例可调
 * - 布局持久化到 localStorage（zustand persist）
 *
 * 注意：persist 存储格式为 { state, version }，与旧手写格式 { v, slots }
 * 不兼容 —— 升级后旧的 workspace 布局将重置为默认（开发期可接受）。
 */

import { create } from 'zustand'
import { persist } from 'zustand/middleware'

// ─── Types ───

export type SlotIndex = 0 | 1 | 2 | 3

export type Slots = [string | null, string | null, string | null, string | null]

export interface WorkspaceState {
  slots: Slots
  centerSplit: number   // 0–1, top panel ratio
  rightSplit: number    // 0–1, top panel ratio
  rightColumnWidth: number
}

interface WorkspaceActions {
  openPanel: (panelId: string) => void
  closePanel: (panelId: string) => void
  swapPanels: (slotA: SlotIndex, slotB: SlotIndex) => void
  movePanelToSlot: (from: SlotIndex, to: SlotIndex) => void
  setCenterSplit: (ratio: number) => void
  setRightSplit: (ratio: number) => void
  setRightColumnWidth: (width: number) => void
}

export type WorkspaceStore = WorkspaceState & WorkspaceActions

// ─── Default state ───

const DEFAULT_STATE: WorkspaceState = {
  slots: ['document', null, null, null],
  centerSplit: 0.5,
  rightSplit: 0.5,
  rightColumnWidth: 360,
}

// ─── Slot helpers ───

const FILL_ORDER: SlotIndex[] = [1, 2, 3, 0]

function firstEmptySlot(slots: Slots): SlotIndex | null {
  for (const i of FILL_ORDER) {
    if (!slots[i]) return i
  }
  return null
}

// ─── Store ───

export const useWorkspaceStore = create<WorkspaceStore>()(
  persist(
    (set) => ({
      ...DEFAULT_STATE,

      openPanel: (panelId) =>
        set((state) => {
          if (state.slots.includes(panelId)) return state

          const emptySlot = firstEmptySlot(state.slots)
          const slots = [...state.slots] as Slots

          if (emptySlot !== null) {
            slots[emptySlot] = panelId
          } else {
            // 全满 → 替换第一个非 document 的占用 slot
            const idx = slots[1] ?? (slots.findIndex((s, i) => i > 0 && s !== null) || 1)
            slots[idx as SlotIndex] = panelId
          }

          return { slots }
        }),

      closePanel: (panelId) =>
        set((state) => {
          const idx = state.slots.indexOf(panelId) as SlotIndex
          if (idx < 0) return state
          const slots = [...state.slots] as Slots
          slots[idx] = null
          return { slots }
        }),

      swapPanels: (a, b) =>
        set((state) => {
          const slots = [...state.slots] as Slots
          const tmp = slots[a]
          slots[a] = slots[b]
          slots[b] = tmp
          return { slots }
        }),

      movePanelToSlot: (from, to) =>
        set((state) => {
          const slots = [...state.slots] as Slots
          slots[to] = slots[from]
          slots[from] = null
          return { slots }
        }),

      setCenterSplit: (centerSplit) => set({ centerSplit }),
      setRightSplit: (rightSplit) => set({ rightSplit }),
      setRightColumnWidth: (rightColumnWidth) => set({ rightColumnWidth }),
    }),
    {
      name: 'wem-workspace',
      version: 1,
      // 仅持久化数据字段，actions 不写入
      partialize: (s) => ({
        slots: s.slots,
        centerSplit: s.centerSplit,
        rightSplit: s.rightSplit,
        rightColumnWidth: s.rightColumnWidth,
      }),
    },
  ),
)
