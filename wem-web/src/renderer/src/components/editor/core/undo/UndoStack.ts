/**
 * UndoStack — 纯内存前端撤销/重做栈
 *
 * 两种条目：
 * - content：单块内容变更，同一块在防抖窗口内合并为一条（字符级粒度）
 * - structural：结构操作（split/merge/delete 等），存储操作前后的完整树快照
 *
 * 设计决策：
 * - 栈上限 64 条（与 SiYuan 一致）
 * - 内容变更 800ms 防抖合并（同块连续输入只产生一条记录）
 * - 结构操作存储完整树快照，undo/redo 时直接替换整棵树
 * - 纯前端：不调用后端 undo/redo API，后端快照是独立功能
 */

import type { BlockNode } from '@/types/knowledge'

// ─── Entry Types ────────────────────────────────────────────────

interface ContentEntry {
  type: 'content'
  blockId: string
  before: string
  after: string
}

interface StructuralEntry {
  type: 'structural'
  beforeTree: BlockNode[]
  afterTree: BlockNode[]
  focusBlockId?: string
}

type UndoEntry = ContentEntry | StructuralEntry

// ─── Result Types ───────────────────────────────────────────────

export type UndoResult =
  | { type: 'content'; blockId: string; content: string }
  | { type: 'structural'; tree: BlockNode[]; focusBlockId?: string }
  | null

// ─── Constants ──────────────────────────────────────────────────

const MAX_SIZE = 64
const CONTENT_DEBOUNCE_MS = 800

// ─── UndoStack ──────────────────────────────────────────────────

export class UndoStack {
  private undoStack: UndoEntry[] = []
  private redoStack: UndoEntry[] = []
  private debounceTimer: ReturnType<typeof setTimeout> | null = null
  private debouncedBlockId: string | null = null

  // ─── Content Changes ──────────────────────────────────────────

  pushContent(blockId: string, newContent: string, oldContent: string): void {
    if (this.debounceTimer && this.debouncedBlockId === blockId) {
      const last = this.undoStack[this.undoStack.length - 1]
      if (last?.type === 'content' && last.blockId === blockId) {
        last.after = newContent
      }
      this.resetDebounce()
      return
    }

    this.finalizePending()
    this.undoStack.push({ type: 'content', blockId, before: oldContent, after: newContent })
    this.redoStack = []
    this.trim()

    this.debouncedBlockId = blockId
    this.debounceTimer = setTimeout(() => {
      this.debouncedBlockId = null
      this.debounceTimer = null
    }, CONTENT_DEBOUNCE_MS)
  }

  // ─── Structural Changes ───────────────────────────────────────

  pushStructural(beforeTree: BlockNode[], afterTree: BlockNode[], focusBlockId?: string): void {
    this.finalizePending()
    this.undoStack.push({ type: 'structural', beforeTree, afterTree, focusBlockId })
    this.redoStack = []
    this.trim()
  }

  // ─── Undo / Redo ──────────────────────────────────────────────

  popUndo(): UndoResult {
    this.finalizePending()
    const entry = this.undoStack.pop()
    if (!entry) return null

    this.redoStack.push(entry)

    if (entry.type === 'content') {
      return { type: 'content', blockId: entry.blockId, content: entry.before }
    }
    return { type: 'structural', tree: entry.beforeTree, focusBlockId: entry.focusBlockId }
  }

  popRedo(): UndoResult {
    const entry = this.redoStack.pop()
    if (!entry) return null

    this.undoStack.push(entry)

    if (entry.type === 'content') {
      return { type: 'content', blockId: entry.blockId, content: entry.after }
    }
    return { type: 'structural', tree: entry.afterTree }
  }

  // ─── Lifecycle ────────────────────────────────────────────────

  clear(): void {
    this.undoStack = []
    this.redoStack = []
    this.finalizePending()
  }

  // ─── Internal ─────────────────────────────────────────────────

  private finalizePending(): void {
    if (this.debounceTimer) {
      clearTimeout(this.debounceTimer)
      this.debounceTimer = null
      this.debouncedBlockId = null
    }
  }

  private resetDebounce(): void {
    if (this.debounceTimer) clearTimeout(this.debounceTimer)
    this.debounceTimer = setTimeout(() => {
      this.debouncedBlockId = null
      this.debounceTimer = null
    }, CONTENT_DEBOUNCE_MS)
  }

  private trim(): void {
    while (this.undoStack.length > MAX_SIZE) {
      this.undoStack.shift()
    }
  }
}
