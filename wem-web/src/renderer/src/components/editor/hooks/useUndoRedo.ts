/**
 * useUndoRedo — 编辑器撤销/重做
 *
 * 纯前端 UndoStack：内容变更（防抖合并）+ 结构操作（树快照）。
 * 不依赖后端 undo/redo API。
 */

import { useCallback } from 'react'
import type { Block } from '@/types/knowledge'
import { updateBlockContent } from '@/api/knowledge'
import { updateBlockInTree, findBlockById, flattenTree } from '../core/BlockOperations'
import { syncBlockContent, focusBlock } from '../core/SelectionManager'
import type { UndoStack, UndoResult } from '../core/undo/UndoStack'
import type { OperationQueue } from '../core/OperationQueue'

interface UseUndoRedoOptions {
  documentId: string
  opQueue: React.RefObject<OperationQueue>
  undoStackRef: React.RefObject<UndoStack>
  setTreeSync: (updater: (prev: Block[]) => Block[]) => void
  cancelPendingSave: (blockId: string) => void
  clearAllPendingSaves: () => void
}

export function useUndoRedo({
  documentId,
  opQueue,
  undoStackRef,
  setTreeSync,
  cancelPendingSave,
  clearAllPendingSaves,
}: UseUndoRedoOptions) {
  const applyUndoResult = useCallback(
    (result: UndoResult) => {
      if (!result) return
      if (result.type === 'content') {
        cancelPendingSave(result.blockId)
        setTreeSync((prev) => updateBlockInTree(prev, result.blockId, { content: result.content }))
        syncBlockContent(result.blockId, result.content)
        focusBlock(result.blockId, result.content.length)
        updateBlockContent(documentId, result.blockId, result.content).catch(() => {})
      } else {
        clearAllPendingSaves()
        setTreeSync(() => result.tree)
        const focusId = result.focusBlockId
        if (focusId && findBlockById(result.tree, focusId)) {
          focusBlock(focusId, 0)
        } else {
          const flat = flattenTree(result.tree)
          if (flat.length > 0) focusBlock(flat[0].block_id, 0)
        }
      }
    },
    [documentId, setTreeSync, cancelPendingSave, clearAllPendingSaves],
  )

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
