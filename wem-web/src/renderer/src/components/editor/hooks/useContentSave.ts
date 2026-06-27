/**
 * useContentSave — 内容变更 rAF 批量化 + debounce 后端保存
 *
 * 高频输入（长按 Backspace）每秒产生数十次变更。
 * contentEditable / CM6 自己处理视觉更新，React 只需同步数据模型。
 * rAF 将同一帧内的多次变更合并为一次 setState。
 */

import { useCallback, useEffect, useRef } from 'react'
import type { BlockNode } from '@/types/api'
import { updateBlock } from '@/api/client'
import { updateBlockInTree, findBlockById } from '../core/BlockOperations'
import type { UndoStack } from '../core/undo/UndoStack'

const CONTENT_DEBOUNCE_MS = 300

interface UseContentSaveOptions {
  treeRef: React.RefObject<BlockNode[]>
  undoStackRef: React.RefObject<UndoStack>
  setTreeState: React.Dispatch<React.SetStateAction<BlockNode[]>>
  onTreeChange?: (tree: BlockNode[]) => void
  addPendingOperationId: (id: string) => void
}

export function useContentSave({
  treeRef,
  undoStackRef,
  setTreeState,
  onTreeChange,
  addPendingOperationId,
}: UseContentSaveOptions) {
  const pendingTimers = useRef<Map<string, ReturnType<typeof setTimeout>>>(new Map())
  const contentBatchRaf = useRef<number | null>(null)

  const flushContentBatch = useCallback(() => {
    contentBatchRaf.current = null
    setTreeState(treeRef.current)
    onTreeChange?.(treeRef.current)
  }, [setTreeState, onTreeChange, treeRef])

  const handleContentChange = useCallback((blockId: string, content: string) => {
    // 记录 undo（在树更新之前捕获旧内容）
    const block = findBlockById(treeRef.current, blockId)
    const oldContent = block?.content ?? ''
    if (content !== oldContent) {
      undoStackRef.current.pushContent(blockId, content, oldContent)
    }

    // 立即更新 ref（命令读取 treeRef.current 时拿到最新数据）
    treeRef.current = updateBlockInTree(treeRef.current, blockId, { content })

    // rAF 批量更新 React state
    if (contentBatchRaf.current == null) {
      contentBatchRaf.current = requestAnimationFrame(flushContentBatch)
    }

    // Debounce 保存到后端
    const timer = setTimeout(async () => {
      pendingTimers.current.delete(blockId)
      const latest = findBlockById(treeRef.current, blockId)
      const latestContent = latest?.content ?? content
      const editorId = crypto.randomUUID()
      addPendingOperationId(editorId)
      try {
        await updateBlock(blockId, { content: latestContent, editor_id: editorId })
      } catch (err) {
        console.error('自动保存失败:', err)
      }
    }, CONTENT_DEBOUNCE_MS)

    const saves = pendingTimers.current
    if (saves.has(blockId)) clearTimeout(saves.get(blockId)!)
    saves.set(blockId, timer)
  }, [flushContentBatch, addPendingOperationId, treeRef, undoStackRef])

  const cancelPendingSave = useCallback((blockId: string) => {
    const saves = pendingTimers.current
    if (saves.has(blockId)) {
      clearTimeout(saves.get(blockId)!)
      saves.delete(blockId)
    }
  }, [])

  const clearAllPendingSaves = useCallback(() => {
    pendingTimers.current.forEach((t) => clearTimeout(t))
    pendingTimers.current.clear()
  }, [])

  useEffect(() => {
    return () => {
      pendingTimers.current.forEach((t) => clearTimeout(t))
      pendingTimers.current.clear()
      if (contentBatchRaf.current != null) {
        cancelAnimationFrame(contentBatchRaf.current)
      }
    }
  }, [])

  return { handleContentChange, cancelPendingSave, clearAllPendingSaves }
}
