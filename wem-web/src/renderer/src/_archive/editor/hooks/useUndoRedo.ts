/**
 * useUndoRedo — 编辑器撤销/重做
 *
 * 纯前端 UndoStack：内容变更（防抖合并）+ 结构操作（树快照）。
 * 不依赖后端 undo/redo API。
 */

import { useCallback } from 'react'
import type { BlockNode } from '@/types/api'
import { updateBlock } from '@/api/client'
import { updateBlockInTree, findBlockById, flattenTree } from '../core/BlockOperations'
import { syncBlockContent, focusBlock } from '../core/SelectionManager'
import type { UndoStack, UndoResult } from '../core/undo/UndoStack'
import type { OperationQueue } from '../core/OperationQueue'

interface UseUndoRedoOptions {
  opQueue: React.RefObject<OperationQueue>
  undoStackRef: React.RefObject<UndoStack>
  setTreeSync: (updater: (prev: BlockNode[]) => BlockNode[]) => void
  cancelPendingSave: (blockId: string) => void
  clearAllPendingSaves: () => void
  addPendingOperationId: (id: string) => void
}

export function useUndoRedo({
  opQueue,
  undoStackRef,
  setTreeSync,
  cancelPendingSave,
  clearAllPendingSaves,
  addPendingOperationId,
}: UseUndoRedoOptions) {
  const applyUndoResult = useCallback((result: UndoResult) => {
    if (!result) return
    if (result.type === 'content') {
      cancelPendingSave(result.blockId)
      setTreeSync((prev) => updateBlockInTree(prev, result.blockId, { content: result.content }))
      syncBlockContent(result.blockId, result.content)
      focusBlock(result.blockId, result.content.length)
      const editorId = crypto.randomUUID()
      addPendingOperationId(editorId)
      updateBlock(result.blockId, { content: result.content, editor_id: editorId }).catch(() => {})
    } else {
      clearAllPendingSaves()
      setTreeSync(() => result.tree)
      const focusId = result.focusBlockId
      if (focusId && findBlockById(result.tree, focusId)) {
        focusBlock(focusId, 0)
      } else {
        const flat = flattenTree(result.tree)
        if (flat.length > 0) focusBlock(flat[0].id, 0)
      }
    }
  }, [setTreeSync, cancelPendingSave, clearAllPendingSaves, addPendingOperationId])

  const handleUndo = useCallback(() => {
    if (opQueue.current.isRunning()) return
    const result = undoStackRef.current.popUndo()
    if (result) applyUndoResult(result)
  }, [applyUndoResult, opQueue, undoStackRef])

  const handleRedo = useCallback(() => {
    if (opQueue.current.isRunning()) return
    const result = undoStackRef.current.popRedo()
    if (result) applyUndoResult(result)
  }, [applyUndoResult, opQueue, undoStackRef])

  return { handleUndo, handleRedo }
}
