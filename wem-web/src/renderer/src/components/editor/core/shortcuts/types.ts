// ─── Shortcut 类型定义 ────────────────────────────────────────

export interface ShortcutBinding {
  key: string
  /** Ctrl (Win/Linux) 或 Cmd (Mac) */
  mod?: boolean
  shift?: boolean
  alt?: boolean
}

export type ShortcutCategory = 'inline' | 'block' | 'navigation'

export interface ShortcutCategoryMeta {
  id: ShortcutCategory
  label: string
}

export const SHORTCUT_CATEGORIES: ShortcutCategoryMeta[] = [
  { id: 'inline', label: '行内格式' },
  { id: 'block', label: '块操作' },
  { id: 'navigation', label: '导航' },
]

export interface ShortcutDef {
  id: string
  category: ShortcutCategory
  label: string
  defaultBinding: ShortcutBinding
}
