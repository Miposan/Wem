/**
 * ShortcutRegistry — 快捷键注册中心
 *
 * 集中管理所有快捷键定义与用户自定义绑定。
 * 纯数据模块，不依赖 React。
 */

import type { ShortcutBinding, ShortcutDef, ShortcutCategory } from './types'
import { DEFAULT_SHORTCUTS } from './defaults'

// ─── 内部状态 ────────────────────────────────────────────────

const defs = new Map<string, ShortcutDef>(DEFAULT_SHORTCUTS.map(s => [s.id, s]))
let customBindings = new Map<string, ShortcutBinding>()

// ─── 响应式（供 React hook 订阅） ───────────────────────────

type Listener = () => void
const listeners = new Set<Listener>()

function notify() {
  listeners.forEach(l => l())
}

export function subscribe(listener: Listener): () => void {
  listeners.add(listener)
  return () => { listeners.delete(listener) }
}

// ─── 读取 API ────────────────────────────────────────────────

export function getAllDefs(): ShortcutDef[] {
  return DEFAULT_SHORTCUTS
}

export function getDef(id: string): ShortcutDef | undefined {
  return defs.get(id)
}

export function getEffectiveBinding(id: string): ShortcutBinding {
  return customBindings.get(id) ?? defs.get(id)?.defaultBinding ?? { key: '' }
}

export function getByCategory(category: ShortcutCategory): (ShortcutDef & { binding: ShortcutBinding })[] {
  return DEFAULT_SHORTCUTS
    .filter(s => s.category === category)
    .map(s => ({ ...s, binding: getEffectiveBinding(s.id) }))
}

export function getAll(): (ShortcutDef & { binding: ShortcutBinding })[] {
  return DEFAULT_SHORTCUTS.map(s => ({ ...s, binding: getEffectiveBinding(s.id) }))
}

export function isModified(id: string): boolean {
  return customBindings.has(id)
}

/** 导出自定义绑定（用于持久化） */
export function exportCustomBindings(): Record<string, ShortcutBinding> {
  const obj: Record<string, ShortcutBinding> = {}
  customBindings.forEach((v, k) => { obj[k] = v })
  return obj
}

/** 导入自定义绑定（启动时从后端加载） */
export function importCustomBindings(bindings: Record<string, ShortcutBinding>) {
  customBindings = new Map(Object.entries(bindings))
  notify()
}

// ─── 写入 API ────────────────────────────────────────────────

export interface ConflictResult {
  conflict: boolean
  conflictingWith?: string
  conflictingId?: string
}

export function setBinding(id: string, binding: ShortcutBinding, force = false): ConflictResult {
  if (!force) {
    const conflict = findConflict(id, binding)
    if (conflict) return conflict
  }
  customBindings.set(id, binding)
  notify()
  return { conflict: false }
}

export function resetBinding(id: string) {
  customBindings.delete(id)
  notify()
}

export function resetAll() {
  customBindings.clear()
  notify()
}

// ─── 事件匹配 ────────────────────────────────────────────────

export function matchEvent(e: { key: string; ctrlKey: boolean; metaKey: boolean; shiftKey: boolean; altKey: boolean }, id: string): boolean {
  const binding = getEffectiveBinding(id)
  if (!binding.key) return false

  const keyMatch = e.key === binding.key || e.key.toLowerCase() === binding.key.toLowerCase()
  const modMatch = binding.mod ? (e.ctrlKey || e.metaKey) : !e.ctrlKey && !e.metaKey
  const shiftMatch = binding.shift ? e.shiftKey : !e.shiftKey
  const altMatch = binding.alt ? e.altKey : !e.altKey

  return keyMatch && modMatch && shiftMatch && altMatch
}

// ─── 显示辅助 ────────────────────────────────────────────────

const KEY_LABELS: Record<string, string> = {
  Enter: '↵',
  Tab: '⇥',
  Backspace: '⌫',
  Delete: '⌦',
  Escape: 'Esc',
  ArrowUp: '↑',
  ArrowDown: '↓',
  ArrowLeft: '←',
  ArrowRight: '→',
  ' ': 'Space',
}

export function bindingToParts(binding: ShortcutBinding): string[] {
  const isMac = navigator.platform.toUpperCase().includes('MAC')
  const parts: string[] = []
  if (binding.mod) parts.push(isMac ? '⌘' : 'Ctrl')
  if (binding.shift) parts.push(isMac ? '⇧' : 'Shift')
  if (binding.alt) parts.push(isMac ? '⌥' : 'Alt')

  const label = KEY_LABELS[binding.key]
  parts.push(label ?? (binding.key.length === 1 ? binding.key.toUpperCase() : binding.key))
  return parts
}

export function bindingToString(binding: ShortcutBinding): string {
  const isMac = navigator.platform.toUpperCase().includes('MAC')
  return bindingToParts(binding).join(isMac ? '' : '+')
}

export function eventToBinding(e: { key: string; ctrlKey: boolean; metaKey: boolean; shiftKey: boolean; altKey: boolean }): ShortcutBinding | null {
  if (['Control', 'Alt', 'Shift', 'Meta'].includes(e.key)) return null
  return {
    key: e.key,
    mod: e.ctrlKey || e.metaKey,
    shift: e.shiftKey,
    alt: e.altKey,
  }
}

// ─── 内部 ─────────────────────────────────────────────────────

function findConflict(id: string, binding: ShortcutBinding): ConflictResult | null {
  for (const [otherId, def] of defs) {
    if (otherId === id) continue
    const otherBinding = getEffectiveBinding(otherId)
    if (bindingsEqual(binding, otherBinding)) {
      return { conflict: true, conflictingWith: def.label, conflictingId: otherId }
    }
  }
  return null
}

function bindingsEqual(a: ShortcutBinding, b: ShortcutBinding): boolean {
  return a.key.toLowerCase() === b.key.toLowerCase()
    && !!a.mod === !!b.mod
    && !!a.shift === !!b.shift
    && !!a.alt === !!b.alt
}
