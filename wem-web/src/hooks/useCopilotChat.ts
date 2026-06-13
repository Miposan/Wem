/**
 * useCopilotChat — Copilot 聊天 Hook（Session 模式）
 *
 * 职责：
 * - 管理 session 生命周期（懒创建、存储、恢复）
 * - 管理消息列表（纯前端状态 + localStorage 缓存）
 * - SSE 流式发送消息
 * - 权限审批
 * - 用户上下文同步
 */

import { useState, useRef, useCallback, useEffect } from 'react'
import {
  createSession,
  destroySession,
  chatStream,
  abortSession,
  resolvePermission,
  setPermissionMode as setPermissionModeApi,
  updateUserContext,
  type ApprovalDecision,
  type ChatMessage,
  type DecisionReason,
  type PermissionMode,
  type RuleUpdate,
  type AgentEvent,
  type UserContextPayload,
} from '@/api/agent'

// ─── Helpers ───

const SESSION_KEY = 'wem-copilot-session'
const MESSAGES_KEY = 'wem-copilot-messages'

function loadSessionId(): string | null {
  try {
    return localStorage.getItem(SESSION_KEY)
  } catch {
    return null
  }
}

function saveSessionId(id: string): void {
  try {
    localStorage.setItem(SESSION_KEY, id)
  } catch {
    // quota exceeded
  }
}

function clearSessionId(): void {
  try {
    localStorage.removeItem(SESSION_KEY)
  } catch {
    // ignore
  }
}

function loadMessages(): ChatMessage[] {
  try {
    const raw = localStorage.getItem(MESSAGES_KEY)
    if (!raw) return []
    return JSON.parse(raw) as ChatMessage[]
  } catch {
    return []
  }
}

function saveMessages(messages: ChatMessage[]): void {
  try {
    localStorage.setItem(MESSAGES_KEY, JSON.stringify(messages))
  } catch {
    // quota exceeded
  }
}

// ─── Hook ───

export function useCopilotChat() {
  const [sessionId, setSessionId] = useState<string | null>(loadSessionId)
  const [messages, setMessages] = useState<ChatMessage[]>(loadMessages)
  const [isLoading, setIsLoading] = useState(false)
  const [pendingPermission, setPendingPermission] = useState<{
    toolName: string
    message: string
    reason: DecisionReason
    suggestions: RuleUpdate[]
  } | null>(null)
  const [permissionMode, setPermissionModeState] = useState<PermissionMode>('default')

  const abortRef = useRef<AbortController | null>(null)
  const assistantIdRef = useRef<string | null>(null)

  // Ref mirrors for stable callbacks
  const sessionIdRef = useRef(sessionId)
  sessionIdRef.current = sessionId
  const isLoadingRef = useRef(isLoading)
  isLoadingRef.current = isLoading
  const permissionModeRef = useRef(permissionMode)
  permissionModeRef.current = permissionMode

  // ─── 持久化：debounce 写入 ───

  const persistTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)

  useEffect(() => {
    if (persistTimerRef.current) clearTimeout(persistTimerRef.current)
    persistTimerRef.current = setTimeout(() => saveMessages(messages), 500)
  }, [messages])

  // ─── SSE text_delta 批量化 ───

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
        m.id === asstId
          ? { ...m, content: m.content + text, status: m.status === 'pending' ? 'streaming' as const : m.status }
          : m,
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
          setPendingPermission({
            toolName: event.tool_name,
            message: event.message,
            reason: event.reason,
            suggestions: event.suggestions,
          })
          break

        case 'phase_changed':
        case 'step_progress':
          break
      }
    },
    [flushTextDelta],
  )

  // ─── 确保有效 session（用 ref 防竞态） ───

  const ensureSession = useCallback(async (): Promise<string> => {
    if (sessionIdRef.current) return sessionIdRef.current
    const { sessionId, mode } = await createSession()
    setSessionId(sessionId)
    sessionIdRef.current = sessionId
    saveSessionId(sessionId)
    setPermissionModeState(mode)
    permissionModeRef.current = mode
    return sessionId
  }, [])

  // ─── 发送消息 ───

  const sendMessage = useCallback(
    async (text: string) => {
      if (!text.trim() || isLoadingRef.current) return

      let sid: string
      try {
        sid = await ensureSession()
      } catch {
        return
      }

      const userMsg: ChatMessage = {
        id: crypto.randomUUID(),
        role: 'user',
        content: text.trim(),
        toolCalls: [],
        status: 'done',
      }

      const asstId = crypto.randomUUID()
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

      const requestId = crypto.randomUUID()
      const controller = chatStream(
        sid,
        text.trim(),
        requestId,
        (event) => {
          handleAgentEvent(event, asstId)
        },
        (error) => {
          setMessages((prev) =>
            prev.map((m) =>
              m.id === asstId ? { ...m, status: 'error', error: error.message } : m,
            ),
          )
          setIsLoading(false)
          if (error.message.includes('404')) {
            setSessionId(null)
            sessionIdRef.current = null
            clearSessionId()
          }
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
    [ensureSession, handleAgentEvent],
  )

  // ─── 中止 ───

  const abort = useCallback(async () => {
    abortRef.current?.abort()
    const sid = sessionIdRef.current
    if (sid) {
      await abortSession(sid).catch(() => {})
    }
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

  const handleResolvePermission = useCallback(async (decision: ApprovalDecision) => {
    setPendingPermission(null)
    const sid = sessionIdRef.current
    if (sid) {
      await resolvePermission(sid, decision).catch(() => {})
    }
  }, [])

  // Shift+Tab 循环切换权限模式（default → accept_edits → bypass → default）
  const cyclePermissionMode = useCallback(async () => {
    const sid = sessionIdRef.current
    if (!sid) return
    const prev = permissionModeRef.current
    const next: PermissionMode =
      prev === 'default' ? 'accept_edits' : prev === 'accept_edits' ? 'bypass' : 'default'
    setPermissionModeState(next)
    permissionModeRef.current = next
    await setPermissionModeApi(sid, next).catch(() => {
      // 失败回滚到切换前
      permissionModeRef.current = prev
      setPermissionModeState(prev)
    })
  }, [])

  // ─── 用户上下文 ───

  const updateContext = useCallback(async (context: UserContextPayload) => {
    const sid = sessionIdRef.current
    if (sid) {
      await updateUserContext(sid, context).catch(() => {})
    }
  }, [])

  // ─── 清空消息 ───

  const clearMessages = useCallback(async () => {
    abortRef.current?.abort()
    const sid = sessionIdRef.current
    if (sid) {
      await destroySession(sid).catch(() => {})
    }
    setSessionId(null)
    sessionIdRef.current = null
    clearSessionId()
    setMessages([])
    setIsLoading(false)
    setPendingPermission(null)
    localStorage.removeItem(MESSAGES_KEY)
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
    permissionMode,
    sendMessage,
    abort,
    resolvePermission: handleResolvePermission,
    cyclePermissionMode,
    updateContext,
    clearMessages,
  }
}
