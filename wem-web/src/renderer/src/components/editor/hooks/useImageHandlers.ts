/**
 * useImageHandlers — 粘贴/拖入图片 → 创建图片块
 */

import { useCallback } from 'react'
import type { Block } from '@/types/knowledge'
import { uploadAsset } from '@/api/asset'
import { createBlock } from '@/api/knowledge'
import { insertAfter } from '../core/BlockOperations'

interface UseImageHandlersOptions {
  readonly: boolean
  documentId: string
  getTree: () => Block[]
  setTreeSync: (updater: (prev: Block[]) => Block[]) => void
}

export function useImageHandlers({
  readonly,
  documentId,
  getTree,
  setTreeSync,
}: UseImageHandlersOptions) {
  const insertImageBlock = useCallback(
    async (file: File, afterBlockId?: string) => {
      if (readonly) return
      try {
        const path = await uploadAsset(file)
        const content = `![](${path})`
        const afterId = afterBlockId ?? getTree().at(-1)?.block_id
        const created = await createBlock({
          doc_id: documentId,
          block_id: crypto.randomUUID(),
          block_type: 'image',
          content,
          ...(afterId ? { after: afterId } : {}),
        })
        const newBlock: Block = { ...created, children: [] }
        setTreeSync((prev) => insertAfter(prev, afterId ?? null, newBlock))
      } catch (err) {
        console.error('[editor] 图片上传插入失败:', err)
      }
    },
    [readonly, documentId, getTree, setTreeSync],
  )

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
