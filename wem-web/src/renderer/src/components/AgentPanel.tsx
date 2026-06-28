/**
 * AgentPanel — Agent 对话面板（Codex 式 command center 核心）
 *
 * 连 wsClient JSON-RPC：agent.sessions.create（创建会话）→ agent.chat（发送消息）
 * → onAgentEvent 流式渲染（TextDelta 累加 agent 回复 + Done/Error 状态）。
 *
 * 最小版：输入框 + 消息列表（用户/agent + markdown 渲染）+ 流式。
 */
import { useState, useEffect, useCallback, useRef } from 'react'
import { Send } from 'lucide-react'
import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import { wsClient } from '@/api/ws'

interface Message {
  role: 'user' | 'assistant'
  content: string
}

// AgentEvent（后端 serde 外部标记序列化，前端按需 narrow）
type AgentEvent = {
  TextDelta?: { text: string }
  Thinking?: { text: string }
  ToolCallBegin?: { id: string; name: string; args: unknown }
  ToolCallEnd?: { id: string; result_summary: string }
  Done?: null
  Error?: { message: string }
  [key: string]: unknown
}

export function AgentPanel() {
  const [messages, setMessages] = useState<Message[]>([])
  const [input, setInput] = useState('')
  const [sessionId, setSessionId] = useState<string | null>(null)
  const [streaming, setStreaming] = useState(false)
  const scrollRef = useRef<HTMLDivElement>(null)

  // 创建 session
  useEffect(() => {
    let cancelled = false
    wsClient.connect().then(async () => {
      if (cancelled) return
      try {
        const res = await wsClient.rpc<{ session_id: string }>('agent.sessions.create', {})
        if (!cancelled) setSessionId(res.session_id)
      } catch (e) {
        console.error('[agent] create session', e)
      }
    })
    return () => {
      cancelled = true
    }
  }, [])

  // 订阅 agent 流式事件
  useEffect(() => {
    if (!sessionId) return
    const off = wsClient.onAgentEvent((event, method) => {
      if (method !== 'agent.event') return
      const ev = event as AgentEvent
      if (ev.TextDelta) {
        setMessages((prev) => {
          const last = prev[prev.length - 1]
          if (last?.role === 'assistant') {
            return [...prev.slice(0, -1), { role: 'assistant', content: last.content + ev.TextDelta!.text }]
          }
          return [...prev, { role: 'assistant', content: ev.TextDelta!.text }]
        })
      } else if (ev.Done) {
        setStreaming(false)
      } else if (ev.Error) {
        setStreaming(false)
        console.error('[agent] error', ev.Error!.message)
      }
    })
    return off
  }, [sessionId])

  const handleSend = useCallback(async () => {
    if (!input.trim() || !sessionId || streaming) return
    const msg = input.trim()
    setInput('')
    setMessages((prev) => [...prev, { role: 'user', content: msg }])
    setStreaming(true)
    try {
      await wsClient.rpc('agent.chat', { session_id: sessionId, message: msg })
    } catch (e) {
      setStreaming(false)
      console.error('[agent] chat', e)
    }
  }, [input, sessionId, streaming])

  useEffect(() => {
    scrollRef.current?.scrollTo({ top: scrollRef.current.scrollHeight, behavior: 'smooth' })
  }, [messages])

  return (
    <div className="flex flex-col h-full">
      {/* 消息列表 */}
      <div ref={scrollRef} className="flex-1 overflow-y-auto p-4 space-y-3 min-h-0">
        {messages.length === 0 && (
          <p className="text-sm text-muted-foreground text-center mt-8">输入消息开始对话…</p>
        )}
        {messages.map((msg, i) => (
          <div key={i} className={msg.role === 'user' ? 'text-right' : ''}>
            <div
              className={`inline-block max-w-[85%] rounded-lg px-3 py-2 text-sm ${
                msg.role === 'user'
                  ? 'bg-primary/10 text-foreground'
                  : 'bg-muted/40 text-foreground'
              }`}
            >
              {msg.role === 'assistant' ? (
                <div className="prose prose-sm dark:prose-invert max-w-none [&>*:first-child]:mt-0 [&>*:last-child]:mb-0">
                  <ReactMarkdown remarkPlugins={[remarkGfm]}>{msg.content}</ReactMarkdown>
                </div>
              ) : (
                <span className="whitespace-pre-wrap">{msg.content}</span>
              )}
            </div>
          </div>
        ))}
        {streaming && (
          <div className="bg-muted/40 rounded-lg px-3 py-2 text-sm text-muted-foreground inline-block">
            <span className="animate-pulse">●●●</span>
          </div>
        )}
      </div>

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
          placeholder="输入消息…"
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
