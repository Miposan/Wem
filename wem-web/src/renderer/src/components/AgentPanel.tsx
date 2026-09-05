/**
 * AgentPanel — Agent 对话面板（纯渲染层）
 *
 * 状态全部在 stores/agentStore（面板卸载/切 tab 不丢）；发送/审批/切换都走
 * store action → api/agent（W1：修复原组件直连 agent.chat / agent.resolve_permission
 * 两个 daemon 不存在的 method 导致的发送/审批断链）。
 *
 * 交互对标 ZCode：
 * - 消息流：markdown + 代码高亮、工具卡折叠（diff 着色）、流式光标 ▍、hover 复制
 * - 会话栏：Popover 列表（时间/消息数/删除/当前高亮）
 * - 输入区：斜杠命令补全浮层（↑↓/Tab/Enter）
 * - 审批卡：allow / deny（daemon 权限引擎下发）
 */

import { useState, useEffect, useCallback, useRef, useMemo } from 'react'
import {
  Send, ChevronRight, ChevronDown, Check, X, Plus, Bot, Loader2, Wrench,
  Square, Copy, Trash2, History, Mic, MicOff,
} from 'lucide-react'
import ReactMarkdown from 'react-markdown'
import { useVoiceInput } from '@/hooks/useVoiceInput'
import remarkGfm from 'remark-gfm'
import rehypeHighlight from 'rehype-highlight'
import 'highlight.js/styles/github-dark.css'
import { useAgentStore, type Entry } from '@/stores/agentStore'
import { useProjectStore } from '@/stores/projectStore'
import type { ApprovalDecision } from '@/api/types'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'

// ─── 主组件 ───

export function AgentPanel() {
  const [input, setInput] = useState('')
  const [modelOpen, setModelOpen] = useState(false)
  const [sessionOpen, setSessionOpen] = useState(false)
  const [scopeAll, setScopeAll] = useState(false)
  // 实时语音输入：边说边按句追加进输入框（可编辑，不自动发送）。
  // 拼接时中英文边界补空格，避免英文单词粘连
  const appendVoiceText = useCallback((text: string) => {
    setInput((prev) => {
      if (!prev) return text
      const last = prev[prev.length - 1]
      const first = text[0]
      const boundary = /[\w]/.test(last) && /[\w]/.test(first)
      return prev + (boundary ? ' ' : '') + text
    })
  }, [])
  const voice = useVoiceInput(appendVoiceText)
  const store = useAgentStore()
  const {
    sessionId, entries, streaming, pendingApproval,
    sessions, models, currentModel, lastNotice,
  } = store
  const scrollRef = useRef<HTMLDivElement>(null)
  const textareaRef = useRef<HTMLTextAreaElement>(null)

  useEffect(() => {
    // store.init 有单例守卫：重复挂载只补一次订阅语义，事件不会被重复消费
    void store.init()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  // 自动滚动：只在新增条目或流式输出时滚到底，toggle 展开/折叠不触发
  const prevLenRef = useRef(0)
  useEffect(() => {
    const grew = entries.length > prevLenRef.current
    const streamed =
      entries.length === prevLenRef.current && streaming && entries[entries.length - 1]?.kind === 'assistant'
    prevLenRef.current = entries.length
    if (!grew && !streamed) return
    scrollRef.current?.scrollTo({ top: scrollRef.current.scrollHeight, behavior: 'smooth' })
  }, [entries, streaming])

  // textarea auto-grow
  useEffect(() => {
    const el = textareaRef.current
    if (!el) return
    el.style.height = 'auto'
    el.style.height = `${Math.min(el.scrollHeight, 160)}px`
  }, [input])

  // ── 斜杠命令（W5）──
  const cmdCandidates = useMemo(() => {
    if (!input.startsWith('/') || input.includes(' ')) return []
    return COMMANDS.filter((c) => c.name.startsWith(input))
  }, [input])
  const [cmdSelected, setCmdSelected] = useState(0)
  useEffect(() => setCmdSelected(0), [cmdCandidates.length])

  const runCommand = useCallback(
    (name: string) => {
      setInput('')
      switch (name) {
        case '/new': void store.newSession(); break
        case '/model': setModelOpen(true); break
        case '/compact': void store.compact(); break
        case '/permissions': void store.showPermissions(); break
        case '/clear': store.clearEntries(); break
      }
    },
    [store],
  )

  const handleSend = useCallback(async () => {
    const text = input.trim()
    if (!text || streaming) return
    if (text.startsWith('/')) {
      // 已识别的命令（完整名 / 前缀选中项）直接执行；
      // 识别不了的 / 开头文本不当命令——落穿当普通消息发给 agent
      const known = COMMANDS.some((c) => c.name === text)
      if (known) {
        runCommand(text)
        return
      }
      if (cmdCandidates.length > 0) {
        runCommand(cmdCandidates[Math.min(cmdSelected, cmdCandidates.length - 1)].name)
        return
      }
    }
    setInput('')
    await store.send(text)
  }, [input, streaming, cmdCandidates, cmdSelected, runCommand, store])

  const handleApproval = useCallback(
    (decision: ApprovalDecision) => void store.approve(decision),
    [store],
  )

  const onKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
      if (e.key !== 'Enter' || e.shiftKey) return
      e.preventDefault()
      // 命令浮层激活时：↑↓ 已被下面 onKeyDown 拦截处理，Enter 执行选中项
      void handleSend()
    },
    [handleSend],
  )

  const onTextareaKey = useCallback(
    (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
      if (!cmdCandidates.length) return
      if (e.key === 'ArrowUp') {
        e.preventDefault()
        setCmdSelected((i) => Math.max(0, i - 1))
      } else if (e.key === 'ArrowDown') {
        e.preventDefault()
        setCmdSelected((i) => Math.min(cmdCandidates.length - 1, i + 1))
      } else if (e.key === 'Tab') {
        e.preventDefault()
        setInput(cmdCandidates[Math.min(cmdSelected, cmdCandidates.length - 1)].name + ' ')
      }
    },
    [cmdCandidates, cmdSelected],
  )

  const currentSession = sessions.find((s) => s.id === sessionId)

  return (
    <div className="flex flex-col h-full bg-background">
      {/* 会话栏（W8：Popover 列表） */}
      <div className="shrink-0 flex items-center gap-1.5 px-2 py-1.5 border-b border-border">
        <Popover open={sessionOpen} onOpenChange={setSessionOpen}>
          <PopoverTrigger
            render={
              <button
                className="flex-1 flex items-center gap-1.5 text-sm px-2 py-1 rounded-md hover:bg-accent/40 cursor-pointer text-left min-w-0"
                title={sessionId ?? ''}
              />
            }
          >
            <History className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
            <span className="truncate">
              {currentSession?.title || sessionId?.slice(0, 8) || '新会话'}
            </span>
            {currentSession && (
              <span className="text-[11px] text-muted-foreground shrink-0">（{currentSession.message_count}）</span>
            )}
          </PopoverTrigger>
          <PopoverContent align="start" className="p-0">
            <SessionList
              sessions={sessions}
              currentId={sessionId}
              scopeAll={scopeAll}
              onPick={async (id) => { setSessionOpen(false); await store.switchSession(id) }}
              onDelete={async (id) => { await store.destroySession(id) }}
              onToggleScope={() => {
                const next = !scopeAll
                setScopeAll(next)
                void store.refreshSessions(next ? 'all' : 'project')
              }}
            />
          </PopoverContent>
        </Popover>
        <button
          onClick={() => void store.newSession()}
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
                可以读写文件、编辑知识库文档、执行命令、搜索网页
              </p>
            </div>
          </div>
        )}
        <div className="space-y-4">
          {entries.map((entry) => (
            <EntryView
              key={entry.id}
              entry={entry}
              streaming={streaming}
              onToggle={() => store.toggleEntry(entry.id)}
            />
          ))}
          {lastNotice && (
            <div className="ml-8.5 text-[11px] text-muted-foreground whitespace-pre-wrap bg-muted/30 rounded-md p-2 border border-border/50">
              {lastNotice}
            </div>
          )}
          {streaming && entries[entries.length - 1]?.kind !== 'assistant' && (
            <div className="flex items-center gap-2 text-xs text-muted-foreground">
              <Loader2 className="h-3 w-3 animate-spin" />
              <span>思考中…</span>
            </div>
          )}
        </div>
      </div>

      {/* 审批卡 */}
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
            <Popover open={modelOpen} onOpenChange={setModelOpen}>
              <PopoverTrigger
                render={
                  <button
                    className="text-[11px] bg-muted/40 rounded-md px-1.5 py-0.5 outline-none cursor-pointer hover:bg-muted/60 transition-colors max-w-[140px] truncate"
                    title="切换模型"
                  />
                }
              >
                {currentModel || '选择模型'}
              </PopoverTrigger>
              <PopoverContent align="start" className="w-56 p-1 max-h-48 overflow-y-auto">
                {models.map((m) => (
                  <button
                    key={m}
                    onClick={() => { setModelOpen(false); void store.setModel(m) }}
                    className={`w-full text-left text-xs px-2 py-1.5 rounded cursor-pointer hover:bg-accent/40 ${m === currentModel ? 'text-primary font-medium' : 'text-foreground'}`}
                  >
                    {m}
                  </button>
                ))}
              </PopoverContent>
            </Popover>
          )}
        </div>

        {/* 命令浮层（W5：贴输入框上方） */}
        {cmdCandidates.length > 0 && (
          <div className="rounded-md border border-border bg-background shadow-lg overflow-hidden">
            {cmdCandidates.map((c, i) => (
              <button
                key={c.name}
                onMouseDown={(e) => { e.preventDefault(); runCommand(c.name) }}
                onMouseEnter={() => setCmdSelected(i)}
                className={`w-full flex items-center gap-3 text-left text-xs px-3 py-1.5 cursor-pointer ${
                  i === cmdSelected ? 'bg-accent text-accent-foreground' : 'hover:bg-accent/40'
                }`}
              >
                <span className="w-24 shrink-0 font-mono">{c.name}</span>
                <span className="text-muted-foreground truncate">{c.desc}</span>
              </button>
            ))}
          </div>
        )}

        {/* 输入框 + 发送/停止 */}
        <div className="relative flex items-end gap-2 rounded-xl border border-border bg-muted/20 focus-within:border-primary/40 focus-within:bg-background transition-colors px-3 py-2">
          <textarea
            ref={textareaRef}
            value={input}
            onChange={(e) => setInput(e.target.value)}
            onKeyDown={(e) => { onTextareaKey(e); onKeyDown(e) }}
            placeholder="发送消息…（/ 命令）"
            rows={1}
            className="flex-1 bg-transparent text-sm outline-none resize-none placeholder:text-muted-foreground/60 max-h-40"
          />
          {/* 实时语音输入：说话停顿即出一句，点击结束 */}
          <button
            onClick={() => {
              if (voice.recording) void voice.stop()
              else void voice.start()
            }}
            disabled={streaming}
            title={
              voice.recording ? (voice.busy ? '识别中…点击结束' : '点击结束')
              : voice.error ?? '语音输入'
            }
            className={`
              shrink-0 w-7 h-7 flex items-center justify-center rounded-lg cursor-pointer
              transition-colors disabled:opacity-40 disabled:cursor-not-allowed
              ${voice.recording
                ? 'bg-destructive/15 text-destructive animate-pulse'
                : 'text-muted-foreground hover:text-foreground hover:bg-accent'}
            `}
          >
            {voice.recording ? <MicOff className="h-3.5 w-3.5" /> : <Mic className="h-3.5 w-3.5" />}
          </button>
          {streaming ? (
            <button
              onClick={() => void store.abort()}
              title="停止"
              className="shrink-0 w-7 h-7 flex items-center justify-center rounded-lg bg-destructive/10 text-destructive cursor-pointer hover:bg-destructive/20 transition-colors"
            >
              <Square className="h-3 w-3 fill-current" />
            </button>
          ) : (
            <button
              onClick={() => void handleSend()}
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

// ─── Web 端命令清单 ───
// 与 TUI 的 wem-tui/src/commands.rs COMMANDS 保持同源同名（改一边记得同步
// 另一边；后续应由协议下发命令表消除双份）

const COMMANDS: Array<{ name: string; desc: string }> = [
  { name: '/new', desc: '新建会话' },
  { name: '/model', desc: '切换模型' },
  { name: '/compact', desc: '压缩上下文' },
  { name: '/permissions', desc: '查看权限规则' },
  { name: '/clear', desc: '清空当前对话' },
]

// ─── 会话列表浮层（W8） ───

/** 会话列表内容（shadcn Popover 内渲染；头部过滤状态 + 列表 + 范围切换） */
function SessionList({
  sessions, currentId, onPick, onDelete, onToggleScope, scopeAll,
}: {
  sessions: ReturnType<typeof useAgentStore.getState>['sessions']
  currentId: string | null
  onPick: (id: string) => void
  onDelete: (id: string) => void
  onToggleScope: () => void
  scopeAll: boolean
}) {
  const dir = useProjectStore((s) => s.dir)
  const sep = /[\\/]/
  const projectName = dir ? dir.split(sep).filter(Boolean).pop() ?? dir : null

  // 按 updated_at 倒序（最近活跃在前）
  const sorted = [...sessions].sort((a, b) => b.updated_at.localeCompare(a.updated_at))

  return (
    <div className="w-80 p-1">
      <div className="flex items-center justify-between px-2 pt-1 pb-1.5">
        <p className="text-[11px] font-medium text-muted-foreground">
          {scopeAll ? '全部项目的会话' : `项目：${projectName ?? '—'}（${sorted.length}）`}
        </p>
        <button
          onClick={onToggleScope}
          className="text-[11px] text-muted-foreground hover:text-foreground cursor-pointer"
        >
          {scopeAll ? '只看本项目' : '显示全部项目'}
        </button>
      </div>
      <div className="max-h-72 overflow-y-auto">
        {sorted.length === 0 && (
          <p className="text-xs text-muted-foreground px-2 py-3 text-center">没有会话</p>
        )}
        {sorted.map((s) => (
          <div
            key={s.id}
            className={`group flex items-center gap-2 rounded px-2 py-1.5 cursor-pointer ${
              s.id === currentId ? 'bg-accent/60' : 'hover:bg-accent/40'
            }`}
            onClick={() => onPick(s.id)}
          >
            <div className="flex-1 min-w-0">
              <p className="text-xs truncate text-foreground">{s.title || s.id.slice(0, 12)}</p>
              <p className="text-[10px] text-muted-foreground truncate">
                {scopeAll && s.workspace ? `${s.workspace.split(sep).pop()} · ` : ''}
                {s.message_count} 条 · {s.updated_at.slice(5, 16).replace('T', ' ')}
              </p>
            </div>
            <button
              onClick={(e) => { e.stopPropagation(); onDelete(s.id) }}
              title="删除会话"
              className="opacity-0 group-hover:opacity-100 shrink-0 w-6 h-6 flex items-center justify-center rounded text-muted-foreground hover:text-destructive transition-all cursor-pointer"
            >
              <Trash2 className="h-3.5 w-3.5" />
            </button>
          </div>
        ))}
      </div>
    </div>
  )
}

// ─── 消息渲染 ───

function EntryView({
  entry, streaming, onToggle,
}: {
  entry: Entry
  streaming: boolean
  onToggle: () => void
}) {
  switch (entry.kind) {
    case 'user':
      return (
        <MessageShell>
          <div className="flex justify-end group">
            <div className="max-w-[85%] rounded-xl rounded-tr-sm px-3 py-2 text-sm bg-primary/10 text-foreground whitespace-pre-wrap leading-relaxed">
              {entry.content}
            </div>
            <CopyButton text={entry.content} />
          </div>
        </MessageShell>
      )
    case 'assistant':
      return (
        <MessageShell>
          <div className="flex gap-2.5 group">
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
                    <ReactMarkdown remarkPlugins={[remarkGfm]} rehypePlugins={[rehypeHighlight]}>
                      {entry.content}
                    </ReactMarkdown>
                  </div>
                  {streaming && <span className="inline-block w-2 h-4 -mb-0.5 bg-primary animate-pulse rounded-sm" />}
                </div>
              )}
            </div>
            {entry.content && <CopyButton text={entry.content} />}
          </div>
        </MessageShell>
      )
    case 'tool':
      return (
        <MessageShell>
          <div className="ml-8.5">
            <button
              onClick={onToggle}
              className="flex items-center gap-2 text-xs cursor-pointer w-full text-left py-1 px-2 rounded-md hover:bg-accent/40 transition-colors"
            >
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
              <ToolResult result={entry.result} name={entry.name} />
            )}
          </div>
        </MessageShell>
      )
    case 'notice':
      return (
        <MessageShell>
          <div className="ml-8.5 text-[11px] text-muted-foreground whitespace-pre-wrap bg-muted/30 rounded-md p-2 border border-border/50">
            {entry.text}
          </div>
        </MessageShell>
      )
    case 'error':
      return (
        <MessageShell>
          <div className="ml-8.5 rounded-md px-3 py-2 text-xs bg-destructive/10 text-destructive border border-destructive/20">
            {entry.message}
          </div>
        </MessageShell>
      )
  }
}

/** 消息区右缘对齐容器（复制按钮的定位锚） */
function MessageShell({ children }: { children: React.ReactNode }) {
  return <div className="relative">{children}</div>
}

/** W7：hover 复制按钮（右上角，绝对定位贴消息区右缘） */
function CopyButton({ text }: { text: string }) {
  const [copied, setCopied] = useState(false)
  const onCopy = useCallback(async () => {
    await navigator.clipboard.writeText(text).catch(() => {})
    setCopied(true)
    setTimeout(() => setCopied(false), 1200)
  }, [text])
  return (
    <button
      onClick={onCopy}
      title="复制"
      className="self-start mt-0.5 opacity-0 group-hover:opacity-100 shrink-0 w-6 h-6 flex items-center justify-center rounded text-muted-foreground hover:text-foreground transition-all cursor-pointer"
    >
      {copied ? <Check className="h-3 w-3 text-green-500" /> : <Copy className="h-3 w-3" />}
    </button>
  )
}

/** W6：工具结果渲染——编辑类工具的 unified diff 行级着色，其他等宽块 */
function ToolResult({ result, name }: { result: string; name: string }) {
  const isDiff = name === 'file_edit' || name === 'apply_patch'
  if (!isDiff) {
    return (
      <div className="mt-0.5 ml-5 text-[11px] font-mono text-muted-foreground whitespace-pre-wrap max-h-48 overflow-y-auto bg-muted/30 rounded-md p-2 border border-border/50">
        {result}
      </div>
    )
  }
  const lines = result.split('\n').slice(0, 200)
  return (
    <div className="mt-0.5 ml-5 text-[11px] font-mono max-h-64 overflow-y-auto bg-muted/30 rounded-md p-2 border border-border/50">
      {lines.map((line, i) => {
        let cls = 'text-muted-foreground'
        if (line.startsWith('@@')) cls = 'text-sky-500'
        else if (line.startsWith('+')) cls = 'text-green-600 bg-green-500/10'
        else if (line.startsWith('-')) cls = 'text-red-500 bg-red-500/10'
        else if (line.startsWith('---') || line.startsWith('+++')) cls = 'text-foreground/80'
        return (
          <div key={i} className={`whitespace-pre-wrap ${cls}`}>
            {line || ' '}
          </div>
        )
      })}
      {result.split('\n').length > 200 && (
        <div className="text-muted-foreground/60 pt-1">…（截断，完整结果见对话记录）</div>
      )}
    </div>
  )
}

function thinkingSummary(thinking: string): string {
  const parts = thinking.split('\n').map((l) => l.trim()).filter(Boolean)
  const joined = parts.join(' ')
  return joined.length > 60 ? joined.slice(0, 60) + '…' : joined
}
