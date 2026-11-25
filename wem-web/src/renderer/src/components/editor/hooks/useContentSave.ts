/**
 * 正文输入的保存：先改进树里，停手 300 毫秒再发给后端。
 *
 * 输入是高频的，contentEditable 自己画，这里只跟着改数据模型：同一帧里的多次变更合成一次
 * 渲染。保存由编辑器给的 save 发出去，和别的改动排在同一个队列里。别的命令要动这个块
 * 之前，先把它还没发出去的正文取走，或者丢掉。
 */
import { useCallback, useEffect, useRef } from 'react'
import type { BlockNode } from '@/types/knowledge'
import { findBlockById, updateBlockInTree } from '../core/BlockOperations'
import type { UndoStack } from '../core/undo/UndoStack'

const CONTENT_DEBOUNCE_MS = 300

interface UseContentSaveOptions {
  treeRef: React.RefObject<BlockNode[]>
  undoStackRef: React.RefObject<UndoStack>
  /** 提交树快照。只传值，不接受 updater。 */
  setTreeState: (next: BlockNode[]) => void
  /** 把一个块的正文发给后端。 */
  save: (blockId: string, content: string) => void
}

export function useContentSave({
  treeRef,
  undoStackRef,
  setTreeState,
  save,
}: UseContentSaveOptions) {
  const pendingTimers = useRef<Map<string, ReturnType<typeof setTimeout>>>(new Map())
  const frame = useRef<number | null>(null)
  // 定时器到点时要用最新的 save，不能用排定时器那一次渲染捕获的
  const saveRef = useRef(save)
  useEffect(() => {
    saveRef.current = save
  }, [save])

  const renderSoon = useCallback(() => {
    frame.current = null
    setTreeState(treeRef.current)
  }, [setTreeState, treeRef])

  const handleContentChange = useCallback(
    (blockId: string, content: string) => {
      const oldContent = findBlockById(treeRef.current, blockId)?.content ?? ''
      if (content !== oldContent) {
        undoStackRef.current.pushContent(blockId, content, oldContent)
      }

      // 命令读的是 treeRef.current，所以先改它，渲染放到下一帧
      treeRef.current = updateBlockInTree(treeRef.current, blockId, { content })
      if (frame.current == null) frame.current = requestAnimationFrame(renderSoon)

      const previous = pendingTimers.current.get(blockId)
      if (previous !== undefined) clearTimeout(previous)
      const timer = setTimeout(() => {
        pendingTimers.current.delete(blockId)
        // 块已经被删了就不发了
        const latest = findBlockById(treeRef.current, blockId)?.content
        if (latest !== undefined) saveRef.current(blockId, latest)
      }, CONTENT_DEBOUNCE_MS)
      pendingTimers.current.set(blockId, timer)
    },
    [renderSoon, treeRef, undoStackRef],
  )

  /** 丢掉一个块还没发出去的正文。 */
  const cancelPendingSave = useCallback((blockId: string) => {
    const timer = pendingTimers.current.get(blockId)
    if (timer !== undefined) {
      clearTimeout(timer)
      pendingTimers.current.delete(blockId)
    }
  }, [])

  /** 取走一个块还没发出去的正文：定时器取消，交回最新的正文。没有待发的交回 null。 */
  const takePending = useCallback(
    (blockId: string): string | null => {
      const timer = pendingTimers.current.get(blockId)
      if (timer === undefined) return null
      clearTimeout(timer)
      pendingTimers.current.delete(blockId)
      return findBlockById(treeRef.current, blockId)?.content ?? null
    },
    [treeRef],
  )

  const pendingBlockIds = useCallback(
    (): string[] => Array.from(pendingTimers.current.keys()),
    [],
  )

  const pendingCount = useCallback((): number => pendingTimers.current.size, [])

  const clearAllPendingSaves = useCallback(() => {
    pendingTimers.current.forEach((timer) => clearTimeout(timer))
    pendingTimers.current.clear()
  }, [])

  // 卸载时不再触发了。没发出去的正文由编辑器在换文档之前发完，不在这里丢
  useEffect(
    () => () => {
      if (frame.current != null) cancelAnimationFrame(frame.current)
    },
    [],
  )

  return {
    handleContentChange,
    cancelPendingSave,
    takePending,
    pendingBlockIds,
    pendingCount,
    clearAllPendingSaves,
  }
}
