/**
 * 撤销和重做。栈只记「改之前是什么」，这里把树换回去，再让后端追上。
 *
 * 栈只在内存里：后端还没有撤销历史，换一篇文档或者重新打开就没有了。
 */
import { useCallback } from 'react'
import type { BlockNode } from '@/types/knowledge'
import { findBlockById, flattenTree, updateBlockInTree } from '../core/BlockOperations'
import { syncBlockContent, focusBlock } from '../core/SelectionManager'
import type { UndoResult, UndoStack } from '../core/undo/UndoStack'

interface UseUndoRedoOptions {
  undoStackRef: React.RefObject<UndoStack>
  getTree: () => BlockNode[]
  setTreeSync: (updater: (prev: BlockNode[]) => BlockNode[]) => void
  cancelPendingSave: (blockId: string) => void
  clearAllPendingSaves: () => void
  /** 保存一个块的正文。 */
  saveContent: (blockId: string, content: string) => void
  /** 把整棵树换成目标的样子，并让后端追上。 */
  restoreTree: (target: BlockNode[]) => void
}

export function useUndoRedo({
  undoStackRef,
  getTree,
  setTreeSync,
  cancelPendingSave,
  clearAllPendingSaves,
  saveContent,
  restoreTree,
}: UseUndoRedoOptions) {
  const apply = useCallback(
    (result: Exclude<UndoResult, null>) => {
      if (result.type === 'content') {
        // 块已经被删了，这一条没法撤销
        if (!findBlockById(getTree(), result.blockId)) return
        cancelPendingSave(result.blockId)
        setTreeSync((prev) => updateBlockInTree(prev, result.blockId, { content: result.content }))
        syncBlockContent(result.blockId, result.content)
        focusBlock(result.blockId, result.content.length)
        saveContent(result.blockId, result.content)
        return
      }
      clearAllPendingSaves()
      restoreTree(result.tree)
      const focus =
        result.focusBlockId && findBlockById(result.tree, result.focusBlockId)
          ? result.focusBlockId
          : flattenTree(result.tree)[0]?.id
      if (focus) requestAnimationFrame(() => focusBlock(focus, 0))
    },
    [getTree, setTreeSync, cancelPendingSave, clearAllPendingSaves, saveContent, restoreTree],
  )

  const handleUndo = useCallback(() => {
    const result = undoStackRef.current.popUndo()
    if (result) apply(result)
  }, [apply, undoStackRef])

  const handleRedo = useCallback(() => {
    const result = undoStackRef.current.popRedo()
    if (result) apply(result)
  }, [apply, undoStackRef])

  return { handleUndo, handleRedo }
}
