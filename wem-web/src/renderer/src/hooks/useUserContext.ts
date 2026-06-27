/**
 * useUserContext — Copilot 用户上下文追踪
 *
 * 监听当前打开的文档/block 选中状态 以及文件查看器的选区，
 * debounce 同步到后端 Agent session。
 */

import { useState, useRef, useEffect, useMemo } from 'react'
import type { UserContextPayload } from '@/api/agent'

export function useUserContext(
  activeDocId: string | null,
  activeDocTitle: string | undefined,
  updateContext: (ctx: UserContextPayload) => void,
) {
  const [selectedBlocks, setSelectedBlocks] = useState<UserContextPayload['selected_blocks']>(undefined)
  const [fileSelection, setFileSelection] = useState<{ text: string; filePath: string } | undefined>(undefined)

  const userContext = useMemo(() => {
    if (fileSelection) {
      return {
        open_document_id: activeDocId ?? undefined,
        open_document_title: activeDocTitle,
        selected_blocks: undefined,
        selected_text: fileSelection.text,
        open_file_path: fileSelection.filePath,
      }
    }
    if (!activeDocId) return undefined
    return {
      open_document_id: activeDocId,
      open_document_title: activeDocTitle,
      selected_blocks: selectedBlocks,
      selected_text: undefined,
      open_file_path: undefined,
    }
  }, [activeDocId, activeDocTitle, selectedBlocks, fileSelection])

  // 监听 Block 编辑器选区
  useEffect(() => {
    const handler = (e: Event) => {
      const { blocks } = (e as CustomEvent).detail
      if (blocks?.length > 0) {
        setSelectedBlocks(blocks.map((b: { id: string }) => ({ id: b.id })))
        setFileSelection(undefined)
      } else {
        setSelectedBlocks(undefined)
      }
    }
    window.addEventListener('wem:block-selection', handler)
    return () => window.removeEventListener('wem:block-selection', handler)
  }, [])

  // 监听文件查看器选区
  useEffect(() => {
    const handler = (e: Event) => {
      const { text, filePath } = (e as CustomEvent).detail
      if (text) {
        setFileSelection({ text, filePath })
        setSelectedBlocks(undefined)
      } else {
        setFileSelection(undefined)
      }
    }
    window.addEventListener('wem:file-selection', handler)
    return () => window.removeEventListener('wem:file-selection', handler)
  }, [])

  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  useEffect(() => {
    if (timerRef.current) clearTimeout(timerRef.current)
    if (userContext) {
      timerRef.current = setTimeout(() => updateContext(userContext), 500)
    }
    return () => {
      if (timerRef.current) clearTimeout(timerRef.current)
    }
  }, [userContext, updateContext])
}
