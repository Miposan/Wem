/**
 * workspaceStore — 窗口化面板布局管理
 *
 * 管理右侧弹性区域的 4 个 slot：
 *   slot 0: 中列上   slot 1: 中列下
 *   slot 2: 右列上   slot 3: 右列下
 *
 * - 面板可打开/关闭/交换位置
 * - 列宽、分栏比例可调
 * - 布局持久化到 localStorage（debounce）
 */

import { createContext, useContext, useState, useCallback, useEffect, useRef, useMemo, type ReactNode } from 'react'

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
  setCenterSplit: (ratio: number) => void
  setRightSplit: (ratio: number) => void
  setRightColumnWidth: (width: number) => void
}

export type WorkspaceStore = WorkspaceState & WorkspaceActions

// ─── Persistence ───

const STORAGE_KEY = 'wem-workspace'
const VERSION = 2

const DEFAULT_STATE: WorkspaceState = {
  slots: ['document', null, null, null],
  centerSplit: 0.5,
  rightSplit: 0.5,
  rightColumnWidth: 360,
}

function loadState(): WorkspaceState {
  try {
    const raw = localStorage.getItem(STORAGE_KEY)
    if (!raw) return DEFAULT_STATE
    const data = JSON.parse(raw)
    if (data.v !== VERSION || !Array.isArray(data.slots) || data.slots.length !== 4) return DEFAULT_STATE
    return {
      slots: data.slots,
      centerSplit: data.centerSplit ?? 0.5,
      rightSplit: data.rightSplit ?? 0.5,
      rightColumnWidth: data.rightColumnWidth ?? 360,
    }
  } catch { return DEFAULT_STATE }
}

function saveState(state: WorkspaceState) {
  try { localStorage.setItem(STORAGE_KEY, JSON.stringify({ v: VERSION, ...state })) } catch { /* */ }
}

// ─── Slot helpers ───

const FILL_ORDER: SlotIndex[] = [1, 2, 3, 0]

function firstEmptySlot(slots: Slots): SlotIndex | null {
  for (const i of FILL_ORDER) { if (!slots[i]) return i }
  return null
}

// ─── Provider ───

const Ctx = createContext<WorkspaceStore | null>(null)

export function WorkspaceProvider({ children }: { children: ReactNode }) {
  const [state, setState] = useState<WorkspaceState>(loadState)

  // Debounce localStorage saves
  const saveTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  useEffect(() => {
    if (saveTimerRef.current) clearTimeout(saveTimerRef.current)
    saveTimerRef.current = setTimeout(() => saveState(state), 300)
    return () => { if (saveTimerRef.current) clearTimeout(saveTimerRef.current) }
  }, [state])

  const openPanel = useCallback((panelId: string) => {
    setState(prev => {
      if (prev.slots.includes(panelId)) return prev
      const slot = firstEmptySlot(prev.slots)
      if (slot !== null) {
        const slots = [...prev.slots] as Slots
        slots[slot] = panelId
        return { ...prev, slots }
      }
      // All full → replace first non-document occupied slot
      const slots = [...prev.slots] as Slots
      const idx = slots[1] ?? (slots.findIndex((s, i) => i > 0 && s !== null) || 1)
      slots[idx as SlotIndex] = panelId
      return { ...prev, slots }
    })
  }, [])

  const closePanel = useCallback((panelId: string) => {
    setState(prev => {
      const idx = prev.slots.indexOf(panelId) as SlotIndex
      if (idx < 0) return prev
      const slots = [...prev.slots] as Slots
      slots[idx] = null
      return { ...prev, slots }
    })
  }, [])

  const swapPanels = useCallback((a: SlotIndex, b: SlotIndex) => {
    setState(prev => {
      const slots = [...prev.slots] as Slots
      const tmp = slots[a]; slots[a] = slots[b]; slots[b] = tmp
      return { ...prev, slots }
    })
  }, [])

  const setCenterSplit = useCallback((centerSplit: number) => {
    setState(prev => ({ ...prev, centerSplit }))
  }, [])

  const setRightSplit = useCallback((rightSplit: number) => {
    setState(prev => ({ ...prev, rightSplit }))
  }, [])

  const setRightColumnWidth = useCallback((rightColumnWidth: number) => {
    setState(prev => ({ ...prev, rightColumnWidth }))
  }, [])

  const store: WorkspaceStore = useMemo(() => ({
    ...state, openPanel, closePanel, swapPanels,
    setCenterSplit, setRightSplit, setRightColumnWidth,
  }), [state, openPanel, closePanel, swapPanels, setCenterSplit, setRightSplit, setRightColumnWidth])

  return <Ctx.Provider value={store}>{children}</Ctx.Provider>
}

export function useWorkspaceStore(): WorkspaceStore
export function useWorkspaceStore<T>(selector: (s: WorkspaceStore) => T): T
export function useWorkspaceStore<T>(selector?: (s: WorkspaceStore) => T): T | WorkspaceStore {
  const store = useContext(Ctx)
  if (!store) throw new Error('useWorkspaceStore must be used within WorkspaceProvider')
  return selector ? selector(store) : store
}
