/**
 * 编辑页的停靠面板：有哪三个（大纲、反链、搜索）、各在哪一侧。
 * 位置记在 localStorage；读出来的布局先按现有的面板 id 过一遍，旧配置里已经不存在的面板不占位。
 */
import { useCallback, useState } from 'react'
import { Link2, ListTree, Search } from 'lucide-react'
import type { DockItemDef, DockLayout } from './EditorDock'
import { BacklinksPanel } from './BacklinksPanel'
import { OutlinePanel } from './OutlinePanel'
import { SearchPanel } from './SearchPanel'

const STORAGE_KEY = 'wem-editor-dock-layout'

const DOCK_ITEMS: DockItemDef[] = [
  { id: 'outline', title: '大纲', icon: ListTree, renderContent: () => <OutlinePanel /> },
  { id: 'backlinks', title: '反链', icon: Link2, renderContent: () => <BacklinksPanel /> },
  { id: 'search', title: '搜索', icon: Search, renderContent: () => <SearchPanel /> },
]

const DEFAULT_LAYOUT: DockLayout = { left: ['outline'], right: ['backlinks', 'search'] }

const ITEM_IDS = new Set(DOCK_ITEMS.map((item) => item.id))

/** 存下来的布局里只认现有的面板，一个面板也只能待在一侧。 */
function readLayout(): DockLayout {
  let raw: unknown
  try {
    raw = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? 'null')
  } catch {
    return DEFAULT_LAYOUT
  }
  if (typeof raw !== 'object' || raw === null) return DEFAULT_LAYOUT
  const { left, right } = raw as Record<string, unknown>
  const seen = new Set<string>()
  const side = (ids: unknown): string[] => {
    if (!Array.isArray(ids)) return []
    const kept: string[] = []
    for (const id of ids) {
      if (typeof id !== 'string' || !ITEM_IDS.has(id) || seen.has(id)) continue
      seen.add(id)
      kept.push(id)
    }
    return kept
  }
  return { left: side(left), right: side(right) }
}

export function useEditorDock() {
  const [layout, setLayoutState] = useState<DockLayout>(readLayout)

  const setLayout = useCallback((next: DockLayout) => {
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(next))
    } catch {
      // 存不进去只是下次打开页面不记得这次的位置，这一次照常用
    }
    setLayoutState(next)
  }, [])

  return { items: DOCK_ITEMS, layout, setLayout }
}