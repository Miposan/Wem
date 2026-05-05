/**
 * useCopilotChat — Copilot 聊天 Hook（Free 模式）
 *
 * 职责：
 * - 管理消息列表（纯前端状态 + localStorage 历史缓存）
 * - SSE 流式发送消息
 * - 权限审批
 * - 用户上下文同步
 *
 * 无 session 管理：Free 模式全局唯一，消息后端不持久化。
 */

import { useState, useRef, useCallback, useEffect } from 'react'
import {
  chatFree,
  abortFree,
  resolveFreePermission,
  updateFreeContext,
  type ChatMessage,
  type AgentEvent,
  type UserContextPayload,
} from '@/api/agent'

// ─── Helpers ───

function genId(): string {
  return crypto.randomUUID()
}

const CACHE_KEY = 'wem-copilot-messages'

function loadMessages(): ChatMessage[] {
  try {
    const raw = localStorage.getItem(CACHE_KEY)
    if (!raw) return []
    return JSON.parse(raw) as ChatMessage[]
  } catch {
    return []
  }
}

function saveMessages(messages: ChatMessage[]): void {
  try {
    localStorage.setItem(CACHE_KEY, JSON.stringify(messages))
  } catch {
    // quota exceeded
  }
}

// ─── Hook ───

export function useCopilotChat() {
  const [messages, setMessages] = useState<ChatMessage[]>(loadMessages)
  const [isLoading, setIsLoading] = useState(false)
  const [pendingPermission, setPendingPermission] = useState<{
    toolName: string
  } | null>(null)

  const abortRef = useRef<AbortController | null>(null)
  const assistantIdRef = useRef<string | null>(null)

  // ─── 持久化：debounce 写入 ───

  const persistTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)

  const prevMsgsLen = useRef(messages.length)
  useEffect(() => {
    if (messages.length === 0 && prevMsgsLen.current === 0) return
    prevMsgsLen.current = messages.length
    if (persistTimerRef.current) clearTimeout(persistTimerRef.current)
    persistTimerRef.current = setTimeout(() => saveMessages(messages), 500)
  }, [messages])

  // ─── SSE text_delta 批量化（同一 rAF 内的多次 delta 只触发一次 setState）───

  const textDeltaBatch = useRef<{ asstId: string; text: string; rafId: number | null }>({
    asstId: '',
    text: '',
    rafId: null,
  })

  const flushTextDelta = useCallback(() => {
    const batch = textDeltaBatch.current
    batch.rafId = null
    if (!batch.text) return
    const { asstId, text } = batch
    batch.text = ''
    setMessages((prev) =>
      prev.map((m) =>
        m.id === asstId ? { ...m, content: m.content + text } : m,
      ),
    )
  }, [])

  const handleAgentEvent = useCallback(
    (event: AgentEvent, asstId: string) => {
      switch (event.type) {
        case 'text_delta': {
          const batch = textDeltaBatch.current
          batch.asstId = asstId
          batch.text += event.text
          if (!batch.rafId) {
            batch.rafId = requestAnimationFrame(flushTextDelta)
          }
          break
        }

        case 'tool_call_begin':
          setMessages((prev) =>
            prev.map((m) =>
              m.id === asstId
                ? {
                    ...m,
                    toolCalls: [
                      ...m.toolCalls,
                      {
                        id: event.id,
                        name: event.name,
                        args: event.args,
                        status: 'running' as const,
                      },
                    ],
                  }
                : m,
            ),
          )
          break

        case 'tool_call_end':
          setMessages((prev) =>
            prev.map((m) =>
              m.id === asstId
                ? {
                    ...m,
                    toolCalls: m.toolCalls.map((tc) =>
                      tc.id === event.id
                        ? { ...tc, result: event.result_summary, status: 'done' as const }
                        : tc,
                    ),
                  }
                : m,
            ),
          )
          break

        case 'permission_required':
          setPendingPermission({ toolName: event.tool_name })
          break

        case 'phase_changed':
        case 'step_progress':
          break
      }
    },
    [flushTextDelta],
  )

  // ─── 发送消息 ───

  const sendMessage = useCallback(
    (text: string) => {
      if (!text.trim() || isLoading) return

      const userMsg: ChatMessage = {
        id: genId(),
        role: 'user',
        content: text.trim(),
        toolCalls: [],
        status: 'done',
      }

      const asstId = genId()
      assistantIdRef.current = asstId
      const assistantMsg: ChatMessage = {
        id: asstId,
        role: 'assistant',
        content: '',
        toolCalls: [],
        status: 'pending',
      }

      setMessages((prev) => [...prev, userMsg, assistantMsg])
      setIsLoading(true)

      const controller = chatFree(
        text.trim(),
        (event) => {
          if (event.type === 'text_delta') {
            setMessages((prev) =>
              prev.map((m) =>
                m.id === asstId && m.status === 'pending'
                  ? { ...m, status: 'streaming' }
                  : m,
              ),
            )
          }
          handleAgentEvent(event, asstId)
        },
        (error) => {
          setMessages((prev) =>
            prev.map((m) =>
              m.id === asstId ? { ...m, status: 'error', error: error.message } : m,
            ),
          )
          setIsLoading(false)
        },
        () => {
          setMessages((prev) =>
            prev.map((m) => (m.id === asstId ? { ...m, status: 'done' } : m)),
          )
          setIsLoading(false)
        },
      )

      abortRef.current = controller
    },
    [isLoading, handleAgentEvent],
  )

  // ─── 中止 ───

  const abort = useCallback(async () => {
    abortRef.current?.abort()
    await abortFree().catch(() => {})
    if (assistantIdRef.current) {
      setMessages((prev) =>
        prev.map((m) =>
          m.id === assistantIdRef.current && m.status === 'streaming'
            ? { ...m, status: 'done' }
            : m,
        ),
      )
    }
    setIsLoading(false)
  }, [])

  // ─── 权限审批 ───

  const resolvePerm = useCallback(async (approved: boolean) => {
    setPendingPermission(null)
    await resolveFreePermission(approved).catch(() => {})
  }, [])

  // ─── 用户上下文 ───

  const updateCtx = useCallback(async (context: UserContextPayload) => {
    await updateFreeContext(context).catch(() => {})
  }, [])

  // ─── 清空消息 ───

  const clearMessages = useCallback(() => {
    abortRef.current?.abort()
    setMessages([])
    setIsLoading(false)
    setPendingPermission(null)
    localStorage.removeItem(CACHE_KEY)
  }, [])

  // ─── 清理 ───

  useEffect(() => {
    return () => {
      if (persistTimerRef.current) clearTimeout(persistTimerRef.current)
      if (textDeltaBatch.current.rafId != null) cancelAnimationFrame(textDeltaBatch.current.rafId)
    }
  }, [])

  return {
    messages,
    isLoading,
    pendingPermission,
    sendMessage,
    abort,
    resolvePerm,
    updateCtx,
    clearMessages,
  }
}

/** @deprecated 使用 useCopilotChat 替代 */
export const useCopilotSession = useCopilotChat
