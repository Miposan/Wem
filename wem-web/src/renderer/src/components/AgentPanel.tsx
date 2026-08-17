/**
 * AgentPanel — Agent 对话面板
 *
 * 对齐 Codex / WorkBuddy 的设计语言：
 * - 消息全宽左对齐 + 角色图标（User/Bot），不再右对齐聊天气泡
 * - 多行 textarea 输入（auto-grow），Enter 发送 / Shift+Enter 换行
 * - 工具调用卡片化（圆点状态 + 等宽字体参数 + 折叠结果）
 * - 空状态引导（能力提示）
 * - 会话栏紧凑化（下拉切换 + 新建）
 */

import { useState, useEffect, useCallback, useRef } from 'react'
import { Send, ChevronRight, ChevronDown, Check, X, Plus, Bot, Loader2, Wrench, Square, Folder } from 'lucide-react'
import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import { wsClient } from '@/api/ws'
import { createSession, listChatRoomSummaries, getSession, listModels, setSessionModel, abortSession } from '@/api/agent'
import { useProjectStore } from '@/stores/projectStore'
import type { AgentEvent, ApprovalDecision, SessionMessage, ChatRoomSummary } from '@/api/types'

// ─── 类型 ───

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

function formatArgs(args: unknown): string {
  if (args && typeof args === 'object' && !Array.isArray(args)) {
    return Object.entries(args as Record<string, unknown>)
      .map(([k, v]) => `${k}: ${typeof v === 'string' ? v : JSON.stringify(v)}`)
      .join(', ')
      .slice(0, 100)
  }
  return ''
}

function rebuildEntries(messages: SessionMessage[]): Entry[] {
  const entries: Entry[] = []
  const toolIndex = new Map<string, number>()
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
        entries.push({ kind: 'tool', id: block.id, name: block.name, argsSummary: formatArgs(block.input), status: 'running' })
        toolIndex.set(block.id, idx)
      } else if (block.type === 'tool_result') {
        const idx = toolIndex.get(block.tool_use_id)
        if (idx !== undefined) {
          const e = entries[idx]
          if (e.kind === 'tool') {
            e.status = block.is_error ? 'error' : 'done'
            // 文字子块拼结果文本；图片子块先标注路径（缩略图渲染后续）
            e.result = block.content
              .map((sub) => {
                if (sub.type === 'text') return sub.text
                if (sub.type === 'image') return `[image] ${sub.path}`
                return ''
              })
              .filter(Boolean)
              .join('\n')
          }
        }
      }
    }
  }
  return entries
}

// ─── 主组件 ───

export function AgentPanel() {
  const [entries, setEntries] = useState<Entry[]>([])
  const [input, setInput] = useState('')
  const [sessions, setSessions] = useState<ChatRoomSummary[]>([])
  const [sessionId, setSessionId] = useState<string | null>(null)
  const [streaming, setStreaming] = useState(false)
  const [pendingApproval, setPendingApproval] = useState<PendingApproval | null>(null)
  const [models, setModels] = useState<string[]>([])
  const [currentModel, setCurrentModel] = useState('')
  const scrollRef = useRef<HTMLDivElement>(null)
  const textareaRef = useRef<HTMLTextAreaElement>(null)
  const projectDir = useProjectStore((s) => s.dir)

  // 拉取可用模型列表
  useEffect(() => {
    listModels().then(setModels).catch(() => {})
  }, [])

  useEffect(() => {
    let cancelled = false
    wsClient.connect().then(async () => {
      if (cancelled) return
      try {
        const list = await listChatRoomSummaries()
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
    return () => { cancelled = true }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const newSession = useCallback(async (cancelled?: boolean) => {
    try {
      const dir = useProjectStore.getState().dir
      const { sessionId: id } = await createSession({ workingDir: dir ?? undefined, model: currentModel || undefined })
      if (cancelled) return
      setSessionId(id)
      setEntries([])
      const list = await listChatRoomSummaries()
      if (!cancelled) setSessions(list)
    } catch (e) {
      console.error('[agent] new session', e)
    }
  }, [currentModel])

  const handleModelChange = useCallback(async (model: string) => {
    setCurrentModel(model)
    if (sessionId) {
      try {
        await setSessionModel(sessionId, model)
      } catch (e) {
        console.error('[agent] set model', e)
      }
    }
  }, [sessionId])

  const handleAbort = useCallback(async () => {
    if (!sessionId) return
    try {
      await abortSession(sessionId)
      setStreaming(false)
    } catch (e) {
      console.error('[agent] abort', e)
    }
  }, [sessionId])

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

  useEffect(() => {
    if (!sessionId) return
    const off = wsClient.onNotification('agent.event', (raw) => {
      const ev = raw as AgentEvent
      switch (ev.type) {
        case 'text_delta':
          setEntries((prev) => {
            const last = prev[prev.length - 1]
            if (last?.kind === 'assistant') return [...prev.slice(0, -1), { ...last, content: last.content + ev.text }]
            return [...prev, { kind: 'assistant', content: ev.text }]
          })
          break
        case 'thinking':
          setEntries((prev) => {
            const last = prev[prev.length - 1]
            if (last?.kind === 'assistant') return [...prev.slice(0, -1), { ...last, thinking: (last.thinking ?? '') + ev.text }]
            return [...prev, { kind: 'assistant', content: '', thinking: ev.text }]
          })
          break
        case 'tool_call_begin':
          setEntries((prev) => [...prev, { kind: 'tool', id: ev.id, name: ev.name, argsSummary: formatArgs(ev.args), status: 'running' }])
          break
        case 'tool_call_end':
          setEntries((prev) =>
            prev.map((e) =>
              e.kind === 'tool' && e.id === ev.id
                ? { ...e, status: ev.result_summary.startsWith('Error:') ? ('error' as const) : ('done' as const), result: ev.result_summary }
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

  // 自动滚动：只在新增条目或流式输出时滚到底，toggle 展开/折叠不触发
  const prevLenRef = useRef(0)
  useEffect(() => {
    const grew = entries.length > prevLenRef.current
    prevLenRef.current = entries.length
    if (!grew && !streaming) return
    scrollRef.current?.scrollTo({ top: scrollRef.current.scrollHeight, behavior: 'smooth' })
  }, [entries, streaming])

  // textarea auto-grow
  useEffect(() => {
    const el = textareaRef.current
    if (!el) return
    el.style.height = 'auto'
    el.style.height = `${Math.min(el.scrollHeight, 160)}px`
  }, [input])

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

  const handleApproval = useCallback(async (decision: ApprovalDecision) => {
    if (!sessionId) return
    setPendingApproval(null)
    try {
      await wsClient.rpc('agent.resolve_permission', { session_id: sessionId, decision })
    } catch (e) {
      console.error('[agent] resolvePermission', e)
    }
  }, [sessionId])

  const toggleEntry = useCallback((idx: number) => {
    setEntries((prev) =>
      prev.map((e, i) => {
        if (i !== idx) return e
        if (e.kind === 'assistant' && e.thinking) return { ...e, thinkingOpen: !e.thinkingOpen }
        if (e.kind === 'tool') return { ...e, open: !e.open }
        return e
      }),
    )
  }, [])

  return (
    <div className="flex flex-col h-full bg-background">
      {/* 会话栏 */}
      <div className="shrink-0 flex items-center gap-1.5 px-2 py-1.5 border-b border-border">
        <select
          value={sessionId ?? ''}
          onChange={(e) => switchSession(e.target.value)}
          className="flex-1 bg-transparent text-sm outline-none px-2 py-1 rounded-md hover:bg-accent/40 cursor-pointer truncate"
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
          className="shrink-0 w-7 h-7 flex items-center justify-center rounded-md text-muted-foreground hover:bg-accent hover:text-foreground transition-colors cursor-pointer"
        >
          <Plus className="h-4 w-4" />
        </button>
      </div>

      {/* 消息列表 */}
      <div ref={scrollRef} className="flex-1 overflow-y-auto px-3 py-4 min-h-0">
        {entries.length === 0 && !streaming && (
          <div className="flex flex-col items-center justify-center h-full text-center gap-3">
            <div className="w-12 h-12 rounded-xl bg-primary/10 flex items-center justify-center">
              <Bot className="h-6 w-6 text-primary" />
            </div>
            <div>
              <p className="text-sm font-medium text-foreground">开始对话</p>
              <p className="text-xs text-muted-foreground mt-1 max-w-[240px]">
                可以读写文件、编辑知识库文档、执行命令
              </p>
            </div>
          </div>
        )}
        <div className="space-y-4">
          {entries.map((entry, i) => (
            <EntryView key={i} entry={entry} onToggle={() => toggleEntry(i)} />
          ))}
          {streaming && (
            <div className="flex items-center gap-2 text-xs text-muted-foreground">
              <Loader2 className="h-3 w-3 animate-spin" />
              <span>思考中…</span>
            </div>
          )}
        </div>
      </div>

      {/* 审批弹窗 */}
      {pendingApproval && (
        <div className="shrink-0 border-t border-border p-3 bg-muted/30">
          <div className="flex items-center gap-2 mb-1">
            <Wrench className="h-4 w-4 text-primary shrink-0" />
            <span className="text-sm font-medium">{pendingApproval.toolName}</span>
          </div>
          <p className="text-xs text-muted-foreground mb-2 ml-6">{pendingApproval.message}</p>
          <div className="flex gap-2 ml-6">
            <button
              onClick={() => handleApproval({ action: 'allow_once' })}
              className="flex items-center gap-1 px-3 py-1 rounded-md bg-primary text-primary-foreground text-xs cursor-pointer hover:opacity-90 transition-opacity"
            >
              <Check className="h-3 w-3" /> 允许
            </button>
            <button
              onClick={() => handleApproval({ action: 'deny' })}
              className="flex items-center gap-1 px-3 py-1 rounded-md bg-destructive/10 text-destructive text-xs cursor-pointer hover:bg-destructive/20 transition-colors"
            >
              <X className="h-3 w-3" /> 拒绝
            </button>
          </div>
        </div>
      )}

      {/* 输入区 */}
      <div className="shrink-0 p-2.5 border-t border-border space-y-1.5">
        {/* 工具栏：模型 + 工作空间 */}
        <div className="flex items-center gap-1.5 px-1">
          {models.length > 0 && (
            <select
              value={currentModel}
              onChange={(e) => handleModelChange(e.target.value)}
              className="text-[11px] bg-muted/40 rounded-md px-1.5 py-0.5 outline-none cursor-pointer hover:bg-muted/60 transition-colors max-w-[140px] truncate"
              title="切换模型"
            >
              {models.map((m) => (
                <option key={m} value={m}>{m}</option>
              ))}
            </select>
          )}
          {projectDir && (
            <span className="flex items-center gap-1 text-[11px] text-muted-foreground/60 truncate max-w-[120px]" title={projectDir}>
              <Folder className="h-3 w-3 shrink-0" />
              <span className="truncate">{projectDir.split(/[\\/]/).pop()}</span>
            </span>
          )}
        </div>

        {/* 输入框 + 发送/停止 */}
        <div className="flex items-end gap-2 rounded-xl border border-border bg-muted/20 focus-within:border-primary/40 focus-within:bg-background transition-colors px-3 py-2">
          <textarea
            ref={textareaRef}
            value={input}
            onChange={(e) => setInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && !e.shiftKey) {
                e.preventDefault()
                handleSend()
              }
            }}
            placeholder="发送消息…"
            rows={1}
            className="flex-1 bg-transparent text-sm outline-none resize-none placeholder:text-muted-foreground/60 max-h-40"
          />
          {streaming ? (
            <button
              onClick={handleAbort}
              title="停止"
              className="shrink-0 w-7 h-7 flex items-center justify-center rounded-lg bg-destructive/10 text-destructive cursor-pointer hover:bg-destructive/20 transition-colors"
            >
              <Square className="h-3 w-3 fill-current" />
            </button>
          ) : (
            <button
              onClick={handleSend}
              disabled={!input.trim()}
              className="shrink-0 w-7 h-7 flex items-center justify-center rounded-lg bg-primary text-primary-foreground disabled:opacity-30 cursor-pointer hover:opacity-90 transition-opacity"
            >
              <Send className="h-3.5 w-3.5" />
            </button>
          )}
        </div>
      </div>
    </div>
  )
}

// ─── 消息渲染 ───

function EntryView({ entry, onToggle }: { entry: Entry; onToggle: () => void }) {
  switch (entry.kind) {
    case 'user':
      return (
        <div className="flex justify-end">
          <div className="max-w-[85%] rounded-xl rounded-tr-sm px-3 py-2 text-sm bg-primary/10 text-foreground whitespace-pre-wrap leading-relaxed">
            {entry.content}
          </div>
        </div>
      )
    case 'assistant':
      return (
        <div className="flex gap-2.5">
          <div className="shrink-0 w-6 h-6 rounded-md bg-primary/10 flex items-center justify-center mt-0.5">
            <Bot className="h-3.5 w-3.5 text-primary" />
          </div>
          <div className="flex-1 min-w-0 pt-0.5">
            {entry.thinking && (
              <button
                onClick={onToggle}
                className="flex items-center gap-1 text-xs text-muted-foreground hover:text-foreground cursor-pointer mb-1.5"
              >
                {entry.thinkingOpen ? <ChevronDown className="h-3 w-3" /> : <ChevronRight className="h-3 w-3" />}
                <span className="italic">{thinkingSummary(entry.thinking)}</span>
              </button>
            )}
            {entry.thinkingOpen && entry.thinking && (
              <div className="text-xs text-muted-foreground italic border-l-2 border-border pl-2.5 mb-2 whitespace-pre-wrap leading-relaxed">
                {entry.thinking}
              </div>
            )}
            {entry.content && (
              <div className="text-sm text-foreground leading-relaxed">
                <div className="prose prose-sm dark:prose-invert max-w-none [&>*:first-child]:mt-0 [&>*:last-child]:mb-0 prose-pre:bg-muted prose-pre:rounded-md prose-code:text-xs">
                  <ReactMarkdown remarkPlugins={[remarkGfm]}>{entry.content}</ReactMarkdown>
                </div>
              </div>
            )}
          </div>
        </div>
      )
    case 'tool':
      return (
        <div className="ml-8.5">
          <button onClick={onToggle} className="flex items-center gap-2 text-xs cursor-pointer w-full text-left py-1 px-2 rounded-md hover:bg-accent/40 transition-colors">
            {entry.open ? <ChevronDown className="h-3 w-3 shrink-0 text-muted-foreground" /> : <ChevronRight className="h-3 w-3 shrink-0 text-muted-foreground" />}
            {entry.status === 'running' ? (
              <Loader2 className="h-3 w-3 shrink-0 animate-spin text-yellow-500" />
            ) : (
              <span className={`h-1.5 w-1.5 rounded-full shrink-0 ${entry.status === 'done' ? 'bg-green-500' : 'bg-red-500'}`} />
            )}
            <span className="font-medium text-foreground/90">{entry.name}</span>
            {entry.argsSummary && <span className="text-muted-foreground text-[11px] truncate font-mono">{entry.argsSummary}</span>}
          </button>
          {entry.open && entry.result && (
            <div className="mt-0.5 ml-5 text-[11px] font-mono text-muted-foreground whitespace-pre-wrap max-h-48 overflow-y-auto bg-muted/30 rounded-md p-2 border border-border/50">
              {entry.result}
            </div>
          )}
        </div>
      )
    case 'error':
      return (
        <div className="ml-8.5 rounded-md px-3 py-2 text-xs bg-destructive/10 text-destructive border border-destructive/20">
          {entry.message}
        </div>
      )
  }
}

function thinkingSummary(thinking: string): string {
  const parts = thinking.split('\n').map((l) => l.trim()).filter(Boolean)
  const joined = parts.join(' ')
  return joined.length > 60 ? joined.slice(0, 60) + '…' : joined
}
