/**
 * useImageHandlers — 粘贴/拖入图片 → 创建图片块
 */

import { useCallback } from 'react'
import type { BlockNode } from '@/types/api'
import { uploadAsset, createBlock } from '@/api/client'
import { insertAfter } from '../core/BlockOperations'

interface UseImageHandlersOptions {
  readonly: boolean
  documentId: string
  getTree: () => BlockNode[]
  setTreeSync: (updater: (prev: BlockNode[]) => BlockNode[]) => void
  addPendingOperationId: (id: string) => void
}

export function useImageHandlers({
  readonly,
  documentId,
  getTree,
  setTreeSync,
  addPendingOperationId,
}: UseImageHandlersOptions) {
  const insertImageBlock = useCallback(async (file: File, afterBlockId?: string) => {
    if (readonly) return
    try {
      const path = await uploadAsset(file)
      const content = `![](${path})`
      const afterId = afterBlockId ?? getTree().at(-1)?.id
      const editorId = crypto.randomUUID()
      addPendingOperationId(editorId)
      const created = await createBlock({
        parent_id: documentId,
        block_type: { type: 'image' },
        content,
        after_id: afterId,
        editor_id: editorId,
      })
      const newBlock: BlockNode = { ...created, children: [] }
      setTreeSync((prev) => insertAfter(prev, afterId ?? null, newBlock))
    } catch (err) {
      console.error('[editor] 图片上传插入失败:', err)
    }
  }, [readonly, documentId, getTree, setTreeSync, addPendingOperationId])

  const handleEditorPaste = useCallback(
    (e: React.ClipboardEvent) => {
      if (readonly) return
      const files = Array.from(e.clipboardData.files).filter((f) => f.type.startsWith('image/'))
      if (files.length === 0) return
      e.preventDefault()
      const active = document.activeElement as HTMLElement | null
      const blockEl = active?.closest('[data-block-id]')
      const afterBlockId = blockEl?.getAttribute('data-block-id')
      for (const file of files) {
        insertImageBlock(file, afterBlockId ?? undefined)
      }
    },
    [readonly, insertImageBlock],
  )

  const handleEditorDrop = useCallback(
    (e: React.DragEvent) => {
      if (readonly) return
      const files = Array.from(e.dataTransfer.files).filter((f) => f.type.startsWith('image/'))
      if (files.length === 0) return
      e.preventDefault()
      e.stopPropagation()
      const blockEl = (e.target as HTMLElement).closest('[data-block-id]')
      const afterBlockId = blockEl?.getAttribute('data-block-id')
      for (const file of files) {
        insertImageBlock(file, afterBlockId ?? undefined)
      }
    },
    [readonly, insertImageBlock],
  )

  return { handleEditorPaste, handleEditorDrop }
}
