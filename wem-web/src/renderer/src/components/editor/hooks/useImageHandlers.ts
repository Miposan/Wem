/**
 * 粘贴或拖进图片：把文件交给编辑器存进文档的包里，再插一个图片块。
 *
 * 剪贴板里没有图片时什么都不做，文字照常走浏览器自己的粘贴。
 */
import { useCallback } from 'react'

interface UseImageHandlersOptions {
  readonly: boolean
  /** 把一个图片文件插到某个块的后面。afterBlockId 为 null 是插到文档末尾。 */
  insertImage: (file: File, afterBlockId: string | null) => void
}

export function useImageHandlers({ readonly, insertImage }: UseImageHandlersOptions) {
  const handleEditorPaste = useCallback(
    (e: React.ClipboardEvent) => {
      if (readonly) return
      const files = Array.from(e.clipboardData.files).filter((file) =>
        file.type.startsWith('image/'),
      )
      if (files.length === 0) return
      e.preventDefault()
      const active = document.activeElement as HTMLElement | null
      const afterBlockId = active?.closest('[data-block-id]')?.getAttribute('data-block-id') ?? null
      for (const file of files) insertImage(file, afterBlockId)
    },
    [readonly, insertImage],
  )

  const handleEditorDrop = useCallback(
    (e: React.DragEvent) => {
      if (readonly) return
      const files = Array.from(e.dataTransfer.files).filter((file) =>
        file.type.startsWith('image/'),
      )
      if (files.length === 0) return
      e.preventDefault()
      e.stopPropagation()
      const afterBlockId =
        (e.target as HTMLElement).closest('[data-block-id]')?.getAttribute('data-block-id') ??
        null
      for (const file of files) insertImage(file, afterBlockId)
    },
    [readonly, insertImage],
  )

  return { handleEditorPaste, handleEditorDrop }
}
