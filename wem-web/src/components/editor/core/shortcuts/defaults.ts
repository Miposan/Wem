import type { ShortcutDef } from './types'

export const DEFAULT_SHORTCUTS: ShortcutDef[] = [
  // ── 行内格式 ──
  { id: 'inline.bold', category: 'inline', label: '加粗', defaultBinding: { key: 'b', mod: true } },
  { id: 'inline.italic', category: 'inline', label: '斜体', defaultBinding: { key: 'i', mod: true } },
  { id: 'inline.underline', category: 'inline', label: '下划线', defaultBinding: { key: 'u', mod: true } },
  { id: 'inline.code', category: 'inline', label: '行内代码', defaultBinding: { key: 'e', mod: true } },
  { id: 'inline.highlight', category: 'inline', label: '高亮', defaultBinding: { key: 'h', mod: true, shift: true } },
  { id: 'inline.inlineMath', category: 'inline', label: '行内公式', defaultBinding: { key: 'm', mod: true } },
  { id: 'inline.clearFormat', category: 'inline', label: '清除格式', defaultBinding: { key: '\\', mod: true } },

  // ── 块操作 ──
  { id: 'block.split', category: 'block', label: '分割块', defaultBinding: { key: 'Enter' } },
  { id: 'block.softBreak', category: 'block', label: '软换行', defaultBinding: { key: 'Enter', shift: true } },
  { id: 'block.indent', category: 'block', label: '缩进（列表项）', defaultBinding: { key: 'Tab' } },
  { id: 'block.outdent', category: 'block', label: '减少缩进（列表项）', defaultBinding: { key: 'Tab', shift: true } },

  // ── 导航 ──
  { id: 'nav.prevBlock', category: 'navigation', label: '跳转上一块', defaultBinding: { key: 'ArrowUp' } },
  { id: 'nav.nextBlock', category: 'navigation', label: '跳转下一块', defaultBinding: { key: 'ArrowDown' } },
  { id: 'nav.prevBlockH', category: 'navigation', label: '跳转上一块（水平）', defaultBinding: { key: 'ArrowLeft' } },
  { id: 'nav.nextBlockH', category: 'navigation', label: '跳转下一块（水平）', defaultBinding: { key: 'ArrowRight' } },
]
