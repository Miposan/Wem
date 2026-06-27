/**
 * CopilotPanel — AI Agent 聊天面板
 *
 * Claude Code 风格：扁平布局、完整 Markdown 渲染、工具调用 pill 标签、快捷 prompt。
 */

import { useState, useRef, useCallback, useEffect, type KeyboardEvent } from 'react'
import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import { Prism as SyntaxHighlighter } from 'react-syntax-highlighter'
import { vscDarkPlus } from 'react-syntax-highlighter/dist/esm/styles/prism'
import {
  Square, ArrowUp, ChevronRight, Trash2,
  Check, Copy, Loader2, Bot,
  PenLine, BookOpen, Sparkles, HelpCircle,
} from 'lucide-react'
import { useCopilotChat } from '@/hooks/useCopilotChat'
import { useUserContext } from '@/hooks/useUserContext'
import { useTabStore } from '@/stores/tabStore'
import type {
  ApprovalDecision,
  ChatMessage,
  PermissionMode,
  RuleUpdate,
  RuleValue,
  ToolCallInfo,
} from '@/api/agent'

// ─── Constants ───

const QUICK_PROMPTS = [
  { icon: PenLine, label: '写一段大纲', prompt: '帮我写一段大纲' },
  { icon: BookOpen, label: '总结文档', prompt: '总结当前文档的内容' },
  { icon: Sparkles, label: '优化文字', prompt: '帮我优化这段文字的表达' },
  { icon: HelpCircle, label: '解释概念', prompt: '请解释一下这个概念' },
]

const INPUT_MAX_HEIGHT = 160
const SCROLL_THRESHOLD = 80

// ─── Copy Button ───

function CopyButton({ text }: { text: string }) {
  const [copied, setCopied] = useState(false)

  const handleCopy = useCallback(() => {
    navigator.clipboard.writeText(text).then(() => {
      setCopied(true)
      setTimeout(() => setCopied(false), 2000)
    })
  }, [text])

  return (
    <button
      type="button"
      onClick={handleCopy}
      className="p-0.5 rounded opacity-0 group-hover:opacity-100
        bg-white/10 hover:bg-white/20 text-white/60 hover:text-white
        transition-all duration-150 cursor-pointer"
      title="复制"
    >
      {copied ? <Check className="h-3 w-3" /> : <Copy className="h-3 w-3" />}
    </button>
  )
}

// ─── Code Block (with syntax highlighting) ───

function HighlightedCodeBlock({ language, content }: { language: string; content: string }) {
  return (
    <div className="group my-2 rounded-lg overflow-hidden bg-[#1e1e1e]">
      <div className="flex items-center justify-between px-3 py-1 bg-white/5">
        <span className="text-[10px] text-white/40 font-mono select-none">{language}</span>
        <CopyButton text={content} />
      </div>
      <SyntaxHighlighter
        style={vscDarkPlus}
        language={language}
        PreTag="div"
        customStyle={{ margin: 0, padding: '0.75rem', background: 'transparent', fontSize: '0.8125rem' }}
      >
        {content}
      </SyntaxHighlighter>
    </div>
  )
}

// ─── Plain Code Block (no language) ───

function PlainCodeBlock({ content }: { content: string }) {
  return (
    <pre className="my-2 rounded-lg bg-muted/80 px-3 py-2 text-sm font-mono overflow-x-auto">
      <code>{content}</code>
    </pre>
  )
}

// ─── Markdown Components (module-level, stable across renders) ───

function MdPre({ children }: { children?: React.ReactNode }) {
  return <>{children}</>
}

function MdCode({ className, children }: { className?: string; children?: React.ReactNode }) {
  const match = /language-(\w+)/.exec(className || '')
  const content = String(children).replace(/\n$/, '')

  if (match) return <HighlightedCodeBlock language={match[1]} content={content} />
  if (content.includes('\n')) return <PlainCodeBlock content={content} />
  return (
    <code className="rounded bg-muted px-1 py-0.5 text-[0.8125rem] font-mono text-foreground/90">
      {children}
    </code>
  )
}

const markdownComponents = {
  pre: MdPre,
  code: MdCode,
  p({ children }: { children?: React.ReactNode }) {
    return <p className="mb-2 last:mb-0">{children}</p>
  },
  ul({ children }: { children?: React.ReactNode }) {
    return <ul className="mb-2 pl-4 list-disc space-y-0.5">{children}</ul>
  },
  ol({ children }: { children?: React.ReactNode }) {
    return <ol className="mb-2 pl-4 list-decimal space-y-0.5">{children}</ol>
  },
  li({ children }: { children?: React.ReactNode }) {
    return <li className="text-sm">{children}</li>
  },
  blockquote({ children }: { children?: React.ReactNode }) {
    return <blockquote className="border-l-2 border-primary/30 pl-3 my-2 text-muted-foreground">{children}</blockquote>
  },
  h1({ children }: { children?: React.ReactNode }) {
    return <h1 className="text-lg font-semibold mb-2 mt-3 first:mt-0">{children}</h1>
  },
  h2({ children }: { children?: React.ReactNode }) {
    return <h2 className="text-base font-semibold mb-1.5 mt-3 first:mt-0">{children}</h2>
  },
  h3({ children }: { children?: React.ReactNode }) {
    return <h3 className="text-sm font-semibold mb-1 mt-2 first:mt-0">{children}</h3>
  },
  a({ href, children }: { href?: string; children?: React.ReactNode }) {
    return <a href={href} className="text-primary underline underline-offset-2 hover:text-primary/80" target="_blank" rel="noopener noreferrer">{children}</a>
  },
  table({ children }: { children?: React.ReactNode }) {
    return (
      <div className="my-2 overflow-x-auto rounded border border-border/50">
        <table className="w-full text-xs">{children}</table>
      </div>
    )
  },
  th({ children }: { children?: React.ReactNode }) {
    return <th className="px-2 py-1 text-left font-medium bg-muted/50 border-b border-border/30">{children}</th>
  },
  td({ children }: { children?: React.ReactNode }) {
    return <td className="px-2 py-1 border-b border-border/20">{children}</td>
  },
}

function ChatMarkdown({ text }: { text: string }) {
  return (
    <div className="text-sm leading-relaxed">
      <ReactMarkdown remarkPlugins={[remarkGfm]} components={markdownComponents}>
        {text}
      </ReactMarkdown>
    </div>
  )
}

// ─── Tool Call Tag ───

function ToolCallTag({ toolCall }: { toolCall: ToolCallInfo }) {
  const [expanded, setExpanded] = useState(false)

  return (
    <div className="mt-1.5">
      <button
        type="button"
        onClick={() => setExpanded(!expanded)}
        className="inline-flex items-center gap-1.5 px-2 py-0.5 rounded-md
          bg-muted/60 text-xs text-muted-foreground hover:bg-accent/50
          transition-colors cursor-pointer"
      >
        <ChevronRight className={`h-3 w-3 transition-transform ${expanded ? 'rotate-90' : ''}`} />
        <span className="font-mono">{toolCall.name}</span>
        {toolCall.status === 'running' && <Loader2 className="h-3 w-3 animate-spin" />}
        {toolCall.status === 'done' && <Check className="h-3 w-3 text-primary" />}
      </button>
      {expanded && (
        <div className="mt-1 ml-4 space-y-1 text-xs text-muted-foreground">
          {toolCall.args != null && (
            <pre className="rounded bg-muted/50 px-2 py-1.5 overflow-x-auto whitespace-pre-wrap break-all text-[10px] font-mono">
              {typeof toolCall.args === 'string' ? toolCall.args : JSON.stringify(toolCall.args, null, 2)}
            </pre>
          )}
          {toolCall.result != null && (
            <div className="rounded bg-muted/30 px-2 py-1.5 text-[10px] whitespace-pre-wrap break-words border-t border-border/20">
              {toolCall.result}
            </div>
          )}
        </div>
      )}
    </div>
  )
}

// ─── Permission Banner ───

/** 从建议中提取"始终允许"的规则（首个 add_rules + allow） */
function extractAllowRule(suggestions: RuleUpdate[]): RuleValue | null {
  for (const s of suggestions) {
    if (s.type === 'add_rules' && s.behavior === 'allow' && s.rules.length > 0) {
      return s.rules[0]
    }
  }
  return null
}

/** 规则可读化：shell_exec(npm run:*) 或 file_read */
function formatRule(rule: RuleValue): string {
  return rule.rule_content ? `${rule.tool_name}(${rule.rule_content})` : rule.tool_name
}

function PermissionBanner({
  toolName,
  message,
  suggestions,
  onDecision,
}: {
  toolName: string
  message: string
  suggestions: RuleUpdate[]
  onDecision: (decision: ApprovalDecision) => void
}) {
  // 200ms 防误触：banner 渲染后短暂禁用按钮，避免 SSE 事件 + 连点竞态
  const [armed, setArmed] = useState(false)
  useEffect(() => {
    const t = setTimeout(() => setArmed(true), 200)
    return () => clearTimeout(t)
  }, [])

  const allowRule = extractAllowRule(suggestions)

  return (
    <div className="rounded-lg border border-amber-500/40 bg-amber-500/10 px-3 py-2 text-sm">
      <p className="mb-0.5 text-foreground text-xs">
        AI 请求使用工具：
        <code className="rounded bg-muted px-1.5 py-0.5 ml-1 font-mono text-[11px]">{toolName}</code>
      </p>
      <p className="mb-2 text-[11px] text-muted-foreground">{message}</p>
      <div className="flex flex-wrap gap-2">
        <button
          type="button"
          disabled={!armed}
          className="px-3 py-1 rounded-md bg-primary text-primary-foreground text-xs font-medium
            hover:opacity-90 transition-opacity cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
          onClick={() => onDecision({ action: 'allow_once' })}
        >
          允许本次
        </button>
        {allowRule && (
          <button
            type="button"
            disabled={!armed}
            className="px-3 py-1 rounded-md border border-border text-xs hover:bg-accent/30
              transition-colors cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
            title={`始终允许 ${formatRule(allowRule)}`}
            onClick={() => onDecision({ action: 'allow_always', rule: allowRule })}
          >
            始终允许 <span className="text-muted-foreground">{formatRule(allowRule)}</span>
          </button>
        )}
        <button
          type="button"
          disabled={!armed}
          className="px-3 py-1 rounded-md border border-border text-xs hover:bg-destructive/10
            hover:text-destructive transition-colors cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
          onClick={() => onDecision({ action: 'deny' })}
        >
          拒绝
        </button>
      </div>
    </div>
  )
}

// ─── User Message ───

function UserMessage({ message }: { message: ChatMessage }) {
  return (
    <div className="flex justify-end">
      <div className="max-w-[85%] rounded-2xl rounded-br-sm bg-primary/10 px-3.5 py-2 text-sm">
        {message.content}
      </div>
    </div>
  )
}

// ─── Assistant Message ───

function AssistantMessage({ message }: { message: ChatMessage }) {
  return (
    <div className="flex gap-2.5">
      <div className="shrink-0 w-5 h-5 mt-0.5 rounded-full bg-primary/10 flex items-center justify-center">
        <Bot className="h-3 w-3 text-primary" />
      </div>
      <div className="flex-1 min-w-0">
        {message.status === 'pending' && (
          <div className="flex items-center gap-1.5 text-muted-foreground">
            <Loader2 className="h-3 w-3 animate-spin" />
            <span className="text-xs">思考中…</span>
          </div>
        )}
        {message.content && <ChatMarkdown text={message.content} />}
        {message.status === 'streaming' && (
          <span className="inline-block w-1.5 h-4 ml-0.5 bg-foreground/50 animate-pulse rounded-sm" />
        )}
        {message.toolCalls.length > 0 && (
          <div className="space-y-0.5">
            {message.toolCalls.map(tc => (
              <ToolCallTag key={tc.id} toolCall={tc} />
            ))}
          </div>
        )}
        {message.status === 'error' && message.error && (
          <div className="mt-1 text-xs text-destructive">{message.error}</div>
        )}
      </div>
    </div>
  )
}

// ─── Empty State ───

function EmptyState({ onSend }: { onSend: (text: string) => void }) {
  return (
    <div className="h-full flex flex-col items-center justify-center px-6 py-8">
      <div className="w-10 h-10 rounded-full bg-primary/10 flex items-center justify-center mb-3">
        <Bot className="h-5 w-5 text-primary" />
      </div>
      <h3 className="text-sm font-medium mb-1">有什么可以帮你？</h3>
      <p className="text-xs text-muted-foreground mb-5 text-center leading-relaxed">
        AI 助手可以帮你写作、编辑和回答问题
      </p>
      <div className="grid grid-cols-2 gap-2 w-full max-w-[280px]">
        {QUICK_PROMPTS.map(p => (
          <button
            key={p.label}
            type="button"
            onClick={() => onSend(p.prompt)}
            className="flex items-center gap-2 px-3 py-2 rounded-lg border border-border/50
              text-xs text-muted-foreground hover:bg-accent/50 hover:text-foreground
              transition-colors text-left cursor-pointer"
          >
            <p.icon className="h-3.5 w-3.5 shrink-0" />
            <span>{p.label}</span>
          </button>
        ))}
      </div>
    </div>
  )
}

// ─── Chat Input ───

function ChatInput({
  onSend,
  disabled,
  permissionMode,
  onCycleMode,
}: {
  onSend: (text: string) => void
  disabled: boolean
  permissionMode: PermissionMode
  onCycleMode: () => void
}) {
  const [input, setInput] = useState('')
  const [focused, setFocused] = useState(false)
  const textareaRef = useRef<HTMLTextAreaElement>(null)

  const adjustHeight = useCallback(() => {
    const el = textareaRef.current
    if (!el) return
    el.style.height = 'auto'
    el.style.height = Math.min(el.scrollHeight, INPUT_MAX_HEIGHT) + 'px'
  }, [])

  const handleSend = useCallback(() => {
    const text = input.trim()
    if (!text || disabled) return
    onSend(text)
    setInput('')
    if (textareaRef.current) textareaRef.current.style.height = 'auto'
  }, [input, disabled, onSend])

  const handleKeyDown = useCallback((e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault()
      handleSend()
    } else if (e.key === 'Tab' && e.shiftKey) {
      e.preventDefault()
      onCycleMode()
    }
  }, [handleSend, onCycleMode])

  return (
    <div className="shrink-0 border-t border-border/30 p-3">
      {permissionMode !== 'default' && (
        <div className="mb-1.5 flex items-center gap-1.5 text-[10px] select-none">
          <span className={permissionMode === 'bypass' ? 'text-red-500 font-medium' : 'text-yellow-500 font-medium'}>
            {permissionMode === 'bypass' ? '⏵⏵⏵ bypass permissions' : '⏵⏵ auto-accept edits'}
          </span>
          <span className="text-muted-foreground/40">Shift+Tab 切换</span>
        </div>
      )}
      <div className="flex items-end rounded-xl border border-border bg-background
        px-3 py-2 focus-within:ring-1 focus-within:ring-ring transition-shadow">
        <textarea
          ref={textareaRef}
          value={input}
          onChange={(e) => { setInput(e.target.value); adjustHeight() }}
          onFocus={() => setFocused(true)}
          onBlur={() => setFocused(false)}
          onKeyDown={handleKeyDown}
          placeholder="输入消息…"
          rows={1}
          disabled={disabled}
          className="flex-1 resize-none bg-transparent text-sm leading-relaxed
            placeholder:text-muted-foreground/40 focus:outline-none
            disabled:opacity-50 disabled:cursor-not-allowed"
          style={{ maxHeight: INPUT_MAX_HEIGHT }}
        />
        <button
          type="button"
          disabled={disabled || !input.trim()}
          onClick={handleSend}
          className="shrink-0 p-1 rounded-lg bg-primary text-primary-foreground
            disabled:opacity-20 disabled:cursor-not-allowed hover:opacity-90
            transition-opacity cursor-pointer"
          title="发送 (Enter)"
        >
          <ArrowUp className="h-3.5 w-3.5" />
        </button>
      </div>
      {focused && (
        <p className="mt-1.5 text-[10px] text-muted-foreground/30 text-center select-none">
          Enter 发送 · Shift+Enter 换行
        </p>
      )}
    </div>
  )
}

// ─── Main Panel ───

export function CopilotPanel() {
  const {
    messages,
    isLoading,
    pendingPermission,
    permissionMode,
    sendMessage,
    abort,
    resolvePermission,
    cyclePermissionMode,
    updateContext,
    clearMessages,
  } = useCopilotChat()

  const activeTabId = useTabStore(s => s.activeTabId)
  const tabs = useTabStore(s => s.tabs)
  const activeTab = tabs.find(t => t.id === activeTabId)

  useUserContext(activeTabId, activeTab?.title, updateContext)

  const messagesEndRef = useRef<HTMLDivElement>(null)
  const scrollContainerRef = useRef<HTMLDivElement>(null)
  const isNearBottomRef = useRef(true)

  const handleScroll = useCallback(() => {
    const el = scrollContainerRef.current
    if (!el) return
    isNearBottomRef.current = el.scrollHeight - el.scrollTop - el.clientHeight < SCROLL_THRESHOLD
  }, [])

  useEffect(() => {
    if (!isNearBottomRef.current) return
    messagesEndRef.current?.scrollIntoView({ behavior: 'smooth' })
  }, [messages])

  const hasContent = messages.length > 0 || isLoading

  return (
    <div className="flex flex-col h-full">
      {/* Toolbar — always rendered, avoids layout shift */}
      <div className={`flex items-center justify-end gap-1 px-3 shrink-0 overflow-hidden transition-[height,padding] duration-150
        ${hasContent ? 'h-9 py-1.5 border-b border-border/30' : 'h-0 py-0'}`}>
        {isLoading && (
          <button type="button" className="inline-flex items-center justify-center border-none bg-transparent cursor-pointer outline-none transition-colors rounded-md p-1.5 text-muted-foreground hover:bg-destructive/10 hover:text-destructive"
            onClick={abort} title="停止生成">
            <Square className="h-3.5 w-3.5" fill="currentColor" />
          </button>
        )}
        {messages.length > 0 && !isLoading && (
          <button type="button" className="inline-flex items-center justify-center border-none bg-transparent cursor-pointer outline-none transition-colors rounded-md p-1.5 text-muted-foreground hover:bg-accent/30 hover:text-foreground"
            onClick={clearMessages} title="清空对话">
            <Trash2 className="h-3.5 w-3.5" />
          </button>
        )}
      </div>

      {/* Message area */}
      <div ref={scrollContainerRef} className="flex-1 min-h-0 overflow-y-auto" onScroll={handleScroll}>
        {messages.length === 0 ? (
          <EmptyState onSend={sendMessage} />
        ) : (
          <div className="px-4 py-3 space-y-3">
            {messages.map(msg => (
              msg.role === 'user'
                ? <UserMessage key={msg.id} message={msg} />
                : <AssistantMessage key={msg.id} message={msg} />
            ))}
            {pendingPermission && (
              <PermissionBanner
                toolName={pendingPermission.toolName}
                message={pendingPermission.message}
                suggestions={pendingPermission.suggestions}
                onDecision={resolvePermission}
              />
            )}
            <div ref={messagesEndRef} />
          </div>
        )}
      </div>

      {/* Input */}
      <ChatInput
        onSend={sendMessage}
        disabled={isLoading}
        permissionMode={permissionMode}
        onCycleMode={cyclePermissionMode}
      />
    </div>
  )
}
