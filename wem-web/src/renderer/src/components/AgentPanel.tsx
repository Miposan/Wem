/**
 * AgentPanel — Agent 对话面板（对齐 TUI 的 agent 交互）
 *
 * 完整渲染 agent 事件流：
 * - 用户消息 / assistant 正文（markdown）
 * - thinking 折叠（∴ 摘要，点击展开）
 * - 工具调用卡片（● name，结果默认折叠 ▲，点击展开 diff）
 * - 审批弹窗（permission_required → allow / deny）
 *
 * 事件格式对齐 api/types.ts 的 AgentEvent（后端 serde 内部标记 `{"type":"..."}`）。
 */
import { useState, useEffect, useCallback, useRef } from 'react'
import { Send, ChevronRight, ChevronDown, Check, X, Plus, MessageSquare } from 'lucide-react'
import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import { wsClient } from '@/api/ws'
import { createSession, listSessionSummaries, getSession } from '@/api/agent'
import { useProjectStore } from '@/stores/projectStore'
import type { AgentEvent, ApprovalDecision, SessionMessage, SessionSummary } from '@/api/types'

// ─── 对话条目（对齐 TUI 的 ChatEntry） ───

type Entry =
  | { kind: 'user'; content: string }
  | { kind: 'assistant'; content: string; thinking?: string; thinkingOpen?: boolean }
  | { kind: 'tool'; id: string; name: string; argsSummary: string; status: 'running' | 'done' | 'error'; result?: string; open?: boolean }
  | { kind: 'error'; message: string }

interface PendingApproval {
  toolName: string
  message: string
  suggestions: unknown[]
}

/** JSON args → "key: value" 摘要 */
function formatArgs(args: unknown): string {
  if (args && typeof args === 'object' && !Array.isArray(args)) {
    return Object.entries(args as Record<string, unknown>)
      .map(([k, v]) => `${k}: ${typeof v === 'string' ? v : JSON.stringify(v)}`)
      .join(', ')
      .slice(0, 80)
  }
  return ''
}

/** 会话历史（SessionMessage[]）→ 对话条目（Entry[]），切换会话时重建 */
function rebuildEntries(messages: SessionMessage[]): Entry[] {
  const entries: Entry[] = []
  const toolIndex = new Map<string, number>() // tool_use_id → entry 索引
  for (const msg of messages) {
    for (const block of msg.content) {
      if (block.type === 'text') {
        if (block.text && msg.role === 'user') {
          entries.push({ kind: 'user', content: block.text })
        } else if (block.text && msg.role === 'assistant') {
          entries.push({ kind: 'assistant', content: block.text })
        }
      } else if (block.type === 'tool_use') {
        const idx = entries.length
        entries.push({
          kind: 'tool',
          id: block.id,
          name: block.name,
          argsSummary: formatArgs(block.input),
          status: 'running',
        })
        toolIndex.set(block.id, idx)
      } else if (block.type === 'tool_result') {
        const idx = toolIndex.get(block.tool_use_id)
        if (idx !== undefined) {
          const e = entries[idx]
          if (e.kind === 'tool') {
            e.status = block.is_error ? 'error' : 'done'
            e.result = block.content
          }
        }
      }
    }
  }
  return entries
}

export function AgentPanel() {
  const [entries, setEntries] = useState<Entry[]>([])
  const [input, setInput] = useState('')
  const [sessions, setSessions] = useState<SessionSummary[]>([])
  const [sessionId, setSessionId] = useState<string | null>(null)
  const [streaming, setStreaming] = useState(false)
  const [pendingApproval, setPendingApproval] = useState<PendingApproval | null>(null)
  const scrollRef = useRef<HTMLDivElement>(null)

  // 启动：连 WS → 拉会话列表 → 有则选第一个，无则新建
  useEffect(() => {
    let cancelled = false
    wsClient.connect().then(async () => {
      if (cancelled) return
      try {
        const list = await listSessionSummaries()
        if (cancelled) return
        setSessions(list)
        if (list.length > 0) {
          await switchSession(list[0].id, cancelled)
        } else {
          await newSession(cancelled)
        }
      } catch (e) {
        console.error('[agent] init sessions', e)
      }
    })
    return () => {
      cancelled = true
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  // 新建会话：带上当前工作空间目录作为 agent 的 working_dir
  const newSession = useCallback(async (cancelled?: boolean) => {
    try {
      // getState 读最新值，避免把 dir 拉进闭包依赖（工作空间切换不重建 callback）
      const dir = useProjectStore.getState().dir
      const { sessionId: id } = await createSession({ workingDir: dir ?? undefined })
      if (cancelled) return
      setSessionId(id)
      setEntries([])
      const list = await listSessionSummaries()
      if (!cancelled) setSessions(list)
    } catch (e) {
      console.error('[agent] new session', e)
    }
  }, [])

  // 切换会话：加载历史并重建 entries
  const switchSession = useCallback(async (id: string, cancelled?: boolean) => {
    try {
      const { messages } = await getSession(id)
      if (cancelled) return
      setSessionId(id)
      setEntries(rebuildEntries(messages))
      setStreaming(false)
      setPendingApproval(null)
    } catch (e) {
      console.error('[agent] switch session', e)
    }
  }, [])

  // 订阅 agent 事件流（对齐 TUI handle_agent_event）
  useEffect(() => {
    if (!sessionId) return
    const off = wsClient.onNotification('agent.event', (raw) => {
      const ev = raw as AgentEvent
      switch (ev.type) {
        case 'text_delta':
          setEntries((prev) => {
            const last = prev[prev.length - 1]
            if (last?.kind === 'assistant') {
              return [...prev.slice(0, -1), { ...last, content: last.content + ev.text }]
            }
            return [...prev, { kind: 'assistant', content: ev.text }]
          })
          break
        case 'thinking':
          setEntries((prev) => {
            const last = prev[prev.length - 1]
            if (last?.kind === 'assistant') {
              return [...prev.slice(0, -1), { ...last, thinking: (last.thinking ?? '') + ev.text }]
            }
            return [...prev, { kind: 'assistant', content: '', thinking: ev.text }]
          })
          break
        case 'tool_call_begin':
          setEntries((prev) => [
            ...prev,
            { kind: 'tool', id: ev.id, name: ev.name, argsSummary: formatArgs(ev.args), status: 'running' },
          ])
          break
        case 'tool_call_end':
          setEntries((prev) =>
            prev.map((e) =>
              e.kind === 'tool' && e.id === ev.id
                ? {
                    ...e,
                    status: ev.result_summary.startsWith('Error:') ? ('error' as const) : ('done' as const),
                    result: ev.result_summary,
                  }
                : e,
            ),
          )
          break
        case 'permission_required':
          setPendingApproval({ toolName: ev.tool_name, message: ev.message, suggestions: ev.suggestions })
          break
        case 'done':
          setStreaming(false)
          break
        case 'error':
          setStreaming(false)
          setEntries((prev) => [...prev, { kind: 'error', message: ev.message }])
          break
        default:
          break
      }
    })
    return off
  }, [sessionId])

  // 自动滚动到底部
  useEffect(() => {
    scrollRef.current?.scrollTo({ top: scrollRef.current.scrollHeight })
  }, [entries])

  const handleSend = useCallback(async () => {
    if (!input.trim() || !sessionId || streaming) return
    const msg = input.trim()
    setInput('')
    setEntries((prev) => [...prev, { kind: 'user', content: msg }])
    setStreaming(true)
    try {
      await wsClient.rpc('agent.chat', { session_id: sessionId, message: msg })
    } catch (e) {
      setStreaming(false)
      console.error('[agent] chat', e)
    }
  }, [input, sessionId, streaming])

  const handleApproval = useCallback(
    async (decision: ApprovalDecision) => {
      if (!sessionId) return
      setPendingApproval(null)
      try {
        await wsClient.rpc('agent.resolvePermission', { session_id: sessionId, decision })
      } catch (e) {
        console.error('[agent] resolvePermission', e)
      }
    },
    [sessionId],
  )

  const toggleEntry = useCallback((idx: number) => {
    setEntries((prev) =>
      prev.map((e, i) => {
        if (i !== idx) return e
        if (e.kind === 'assistant' && e.thinking) {
          return { ...e, thinkingOpen: !e.thinkingOpen }
        }
        if (e.kind === 'tool') {
          return { ...e, open: !e.open }
        }
        return e
      }),
    )
  }, [])

  return (
    <div className="flex flex-col h-full">
      {/* 会话栏：切换 + 新建 */}
      <div className="shrink-0 flex items-center gap-2 px-3 py-2 border-b border-border">
        <MessageSquare className="h-4 w-4 text-muted-foreground" />
        <select
          value={sessionId ?? ''}
          onChange={(e) => switchSession(e.target.value)}
          className="flex-1 bg-transparent text-sm outline-none px-2 py-1 rounded-lg border border-border cursor-pointer"
        >
          {sessions.map((s) => (
            <option key={s.id} value={s.id} className="bg-background">
              {s.title || s.id.slice(0, 8)}（{s.message_count}）
            </option>
          ))}
        </select>
        <button
          onClick={() => newSession()}
          title="新建会话"
          className="shrink-0 w-7 h-7 flex items-center justify-center rounded-lg hover:bg-muted cursor-pointer"
        >
          <Plus className="h-4 w-4" />
        </button>
      </div>

      {/* 消息列表 */}
      <div ref={scrollRef} className="flex-1 overflow-y-auto p-4 space-y-3 min-h-0">
        {entries.length === 0 && (
          <p className="text-sm text-muted-foreground text-center mt-8">输入消息开始对话…</p>
        )}
        {entries.map((entry, i) => (
          <EntryView key={i} entry={entry} onToggle={() => toggleEntry(i)} />
        ))}
        {streaming && (
          <div className="bg-muted/40 rounded-lg px-3 py-2 text-sm text-muted-foreground inline-block">
            <span className="animate-pulse">●●●</span>
          </div>
        )}
      </div>

      {/* 审批弹窗 */}
      {pendingApproval && (
        <div className="shrink-0 border-t border-border p-3 bg-muted/40">
          <p className="text-sm font-medium">🔑 需要批准：{pendingApproval.toolName}</p>
          <p className="text-xs text-muted-foreground mt-1">{pendingApproval.message}</p>
          <div className="flex gap-2 mt-2">
            <button
              onClick={() => handleApproval({ action: 'allow_once' })}
              className="flex items-center gap-1 px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-sm cursor-pointer"
            >
              <Check className="h-3.5 w-3.5" /> 允许
            </button>
            <button
              onClick={() => handleApproval({ action: 'deny' })}
              className="flex items-center gap-1 px-3 py-1.5 rounded-lg bg-destructive/10 text-destructive text-sm cursor-pointer"
            >
              <X className="h-3.5 w-3.5" /> 拒绝
            </button>
          </div>
        </div>
      )}

      {/* 输入框 */}
      <div className="shrink-0 p-3 border-t border-border flex gap-2">
        <input
          value={input}
          onChange={(e) => setInput(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter' && !e.shiftKey) {
              e.preventDefault()
              handleSend()
            }
          }}
          placeholder="输入消息…（Shift+Enter 换行）"
          className="flex-1 bg-transparent text-sm outline-none px-3 py-2 rounded-lg border border-border focus:ring-1 focus:ring-ring"
        />
        <button
          onClick={handleSend}
          disabled={!input.trim() || streaming}
          className="shrink-0 w-9 h-9 flex items-center justify-center rounded-lg bg-primary text-primary-foreground disabled:opacity-40 cursor-pointer"
        >
          <Send className="h-4 w-4" />
        </button>
      </div>
    </div>
  )
}

/** 单条对话条目渲染 */
function EntryView({ entry, onToggle }: { entry: Entry; onToggle: () => void }) {
  switch (entry.kind) {
    case 'user':
      return (
        <div className="text-right">
          <div className="inline-block max-w-[85%] rounded-lg px-3 py-2 text-sm bg-primary/10 text-foreground whitespace-pre-wrap text-left">
            {entry.content}
          </div>
        </div>
      )
    case 'assistant':
      return (
        <div>
          {entry.thinking && (
            <button
              onClick={onToggle}
              className="flex items-center gap-1 text-xs text-muted-foreground hover:text-foreground cursor-pointer mb-1"
            >
              {entry.thinkingOpen ? <ChevronDown className="h-3 w-3" /> : <ChevronRight className="h-3 w-3" />}
              <span className="italic">∴ {thinkingSummary(entry.thinking)}</span>
            </button>
          )}
          {entry.thinkingOpen && entry.thinking && (
            <div className="text-xs text-muted-foreground italic border-l-2 border-muted pl-2 mb-2 whitespace-pre-wrap">
              {entry.thinking}
            </div>
          )}
          {entry.content && (
            <div className="inline-block max-w-[85%] rounded-lg px-3 py-2 text-sm bg-muted/40 text-foreground">
              <div className="prose prose-sm dark:prose-invert max-w-none [&>*:first-child]:mt-0 [&>*:last-child]:mb-0">
                <ReactMarkdown remarkPlugins={[remarkGfm]}>{entry.content}</ReactMarkdown>
              </div>
            </div>
          )}
        </div>
      )
    case 'tool':
      return (
        <div className="pl-2 border-l-2 border-muted/50">
          <button onClick={onToggle} className="flex items-center gap-2 text-sm cursor-pointer w-full text-left">
            {entry.open ? <ChevronDown className="h-3.5 w-3.5" /> : <ChevronRight className="h-3.5 w-3.5" />}
            <span
              className={`h-2 w-2 rounded-full ${
                entry.status === 'running' ? 'bg-yellow-500' : entry.status === 'done' ? 'bg-green-500' : 'bg-red-500'
              }`}
            />
            <span className="font-medium">{entry.name}</span>
            {entry.argsSummary && <span className="text-muted-foreground text-xs truncate">({entry.argsSummary})</span>}
          </button>
          {entry.open && entry.result && (
            <div className="mt-1 pl-6 text-xs font-mono text-muted-foreground whitespace-pre-wrap max-h-48 overflow-y-auto">
              {entry.result}
            </div>
          )}
        </div>
      )
    case 'error':
      return (
        <div className="rounded-lg px-3 py-2 text-sm bg-destructive/10 text-destructive">{entry.message}</div>
      )
  }
}

/** thinking 摘要：拼前几行到 ~50 字符（对齐 TUI） */
function thinkingSummary(thinking: string): string {
  const parts = thinking
    .split('\n')
    .map((l) => l.trim())
    .filter(Boolean)
  const joined = parts.join(' ')
  return joined.length > 50 ? joined.slice(0, 50) + '…' : joined
}
