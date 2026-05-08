/**
 * useUserContext — Copilot 用户上下文追踪
 *
 * 监听当前打开的文档和 block 选中状态，
 * debounce 同步到后端 Agent session。
 */

import { useState, useRef, useEffect, useMemo, useCallback } from 'react'
import type { UserContextPayload } from '@/api/agent'

export function useUserContext(
  activeDocId: string | null,
  activeDocTitle: string | undefined,
  updateContext: (ctx: UserContextPayload) => void,
) {
  const [selectedBlocks, setSelectedBlocks] = useState<UserContextPayload['selected_blocks']>(undefined)

  const userContext = useMemo(() => {
    if (!activeDocId) return undefined
    return {
      open_document_id: activeDocId,
      open_document_title: activeDocTitle,
      selected_blocks: selectedBlocks,
    }
  }, [activeDocId, activeDocTitle, selectedBlocks])

  useEffect(() => {
    const handler = (e: Event) => {
      const { blocks } = (e as CustomEvent).detail
      if (blocks?.length > 0) {
        setSelectedBlocks(blocks.map((b: { id: string }) => ({ id: b.id })))
      } else {
        setSelectedBlocks(undefined)
      }
    }
    window.addEventListener('wem:block-selection', handler)
    return () => window.removeEventListener('wem:block-selection', handler)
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
