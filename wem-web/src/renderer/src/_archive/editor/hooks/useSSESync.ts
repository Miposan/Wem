/**
 * useSSESync — SSE 实时同步
 *
 * 订阅后端 SSE 事件，批量处理 block_updated，结构性变更触发 refetch。
 * 自身操作的回声通过 editor_id 匹配抑制。
 */

import { useCallback, useEffect, useRef } from 'react'
import type { BlockNode } from '@/types/api'
import { getDocument } from '@/api/client'
import { updateBlockInTree } from '../core/BlockOperations'
import { useDocumentSSE } from '@/hooks/useDocumentSSE'
import type { BlockUpdatedEvent } from '@/hooks/useDocumentSSE'
import { syncBlockContent, findEditable } from '../core/SelectionManager'

interface UseSSESyncOptions {
  documentId: string
  getTree: () => BlockNode[]
  pendingEditorIds: React.RefObject<Set<string>>
  setTreeSync: (updater: (prev: BlockNode[]) => BlockNode[]) => void
  setTreeAsync: (updater: (prev: BlockNode[]) => BlockNode[]) => void
}

export function useSSESync({
  documentId,
  pendingEditorIds,
  setTreeSync,
  setTreeAsync,
}: UseSSESyncOptions) {
  const refetchDocument = useCallback(() => {
    if (!documentId) return
    getDocument(documentId)
      .then((res) => setTreeSync(() => res.blocks))
      .catch((err) => console.error('[SSE] refetch 失败:', err))
  }, [documentId, setTreeSync])

  const handleStructuralEvent = useCallback(
    (event: { editor_id?: string }) => {
      if (event.editor_id && pendingEditorIds.current.has(event.editor_id)) return
      refetchDocument()
    },
    [refetchDocument, pendingEditorIds],
  )

  // ── block_updated rAF 批量化 ──

  const sseBatch = useRef<{
    updates: Map<string, BlockUpdatedEvent>
    rafId: number | null
  }>({ updates: new Map(), rafId: null })

  const flushSSEUpdates = useCallback(() => {
    const batch = sseBatch.current
    batch.rafId = null
    const { updates } = batch
    if (updates.size === 0) return
    batch.updates = new Map()

    setTreeAsync((prev) => {
      let tree = prev
      for (const event of updates.values()) {
        tree = updateBlockInTree(tree, event.id, {
          content: event.content,
          block_type: event.block_type,
          properties: event.properties,
          version: event.version,
          modified: event.modified,
        })
      }
      return tree
    })

    for (const event of updates.values()) {
      const el = findEditable(event.id)
      if (!el || document.activeElement !== el) {
        syncBlockContent(event.id, event.content)
      }
    }
  }, [setTreeAsync])

  useDocumentSSE(documentId, {
    onBlockUpdated: useCallback(
      (event: BlockUpdatedEvent) => {
        const batch = sseBatch.current
        batch.updates.set(event.id, event)
        if (!batch.rafId) {
          batch.rafId = requestAnimationFrame(flushSSEUpdates)
        }
      },
      [flushSSEUpdates],
    ),
    onBlockCreated: handleStructuralEvent,
    onBlockDeleted: handleStructuralEvent,
    onBlockMoved: handleStructuralEvent,
    onBlockRestored: handleStructuralEvent,
    onBlocksBatchChanged: handleStructuralEvent,
  })

  useEffect(() => {
    return () => {
      if (sseBatch.current.rafId != null) {
        cancelAnimationFrame(sseBatch.current.rafId)
      }
    }
  }, [])
}
