/**
 * ChatView — 对话共享渲染层（纯展示，props 驱动）
 *
 * 助手面板与文件夹面板的对话 UI 是同一套：消息流（D1 密度层次）、进行时
 * 状态行（D3）、一体输入卡（@ 引用 / ↑ 历史 / 命令浮层 + 底栏的模型、
 * 思考档位选择器与上下文用量）。会话生命周期的差异（单会话 vs 多会话）
 * 由容器组件（AssistantPanel / FolderChatPanel）通过 header 与回调注入。
 *
 * 状态全部在容器侧的 store（卸载/切 tab 不丢）；本组件只持输入态。
 */
import { useState, useEffect, useCallback, useRef, useMemo } from 'react'
import type { ReactNode } from 'react'
import {
  ChevronRight, ChevronDown, Check, X, Loader2, Wrench,
  Square, Copy, FileText, AtSign, Brain, Gauge, Sparkles, History,
  Plus, ShieldCheck, ArrowUp,
} from 'lucide-react'
import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import rehypeHighlight from 'rehype-highlight'
import 'highlight.js/styles/github-dark.css'
import {
  type SessionContext,
  type Entry,
  type ThinkingLevel,
  THINKING_OPTIONS,
} from '@/stores/chat-kit'
import type { ApprovalDecision, QuestionAnswer, UserQuestion } from '@/api/types'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { useFolderStore } from '@/stores/folderStore'
import { useWorkspaceStore } from '@/stores/workspaceStore'
import { listDocuments } from '@/api/knowledge'
import { readDir, showOpenDialog, isElectron } from '@/api/fs'
import type { DocumentSummary } from '@/types/knowledge'

// ─── Props ─────────────────────────────────────────────────────

export interface ChatCommand {
  name: string
  desc: string
}

export interface ChatViewProps {
  ctx: SessionContext
  /** 空态图标与用户消息配色按形态微调（助手 ✦ / 文件夹 ●） */
  variant: 'assistant' | 'folder'
  /** 头部（会话切换器等；由容器注入） */
  header: ReactNode
  /** / 命令清单（助手无 /new；ChatView 自处理 /model） */
  commands: ChatCommand[]
  models: string[]
  model: string
  thinking: ThinkingLevel
  placeholder: string
  emptyTitle: string
  emptyHint: string
  onSend(text: string): void
  onAbort(): void
  onApprove(decision: ApprovalDecision): void
  onAnswerQuestions(answers: QuestionAnswer[] | null): void
  onToggleEntry(id: string): void
  /** 除 /model 外的命令分发（/new /compact /permissions /clear） */
  onCommand(name: string): void
  onSetModel(model: string): void
  onSetThinking(level: ThinkingLevel): void
}

// ─── 主组件 ────────────────────────────────────────────────────

export function ChatView(props: ChatViewProps) {
  const { ctx, variant, header, commands, models, model, thinking } = props
  const { entries, streaming, pendingApproval, pendingQuestions, activity, lastNotice, usage } = ctx
  const [input, setInput] = useState('')
  const [modelOpen, setModelOpen] = useState(false)
  const [thinkingOpen, setThinkingOpen] = useState(false)
  const dir = useFolderStore((s) => s.dir)
  const workspace = useWorkspaceStore((s) => s.current)
  const scrollRef = useRef<HTMLDivElement>(null)
  const textareaRef = useRef<HTMLTextAreaElement>(null)

  // 自动滚动：新增条目或流式追加时贴底；折叠 toggle 不触发
  const prevLenRef = useRef(0)
  useEffect(() => {
    const grew = entries.length > prevLenRef.current
    const streamed =
      entries.length === prevLenRef.current &&
      streaming &&
      entries[entries.length - 1]?.kind === 'assistant'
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

  // ── 输入历史：↑ 在光标首行翻；localStorage 持久 ──
  const historyRef = useRef<string[]>(
    (() => { try { return JSON.parse(localStorage.getItem('wem-input-history') ?? '[]') } catch { return [] } })(),
  )
  const [historyIdx, setHistoryIdx] = useState(-1)
  const pushHistory = useCallback((text: string) => {
    const h = historyRef.current.filter((t) => t !== text)
    h.push(text)
    if (h.length > 50) h.shift()
    historyRef.current = h
    localStorage.setItem('wem-input-history', JSON.stringify(h))
  }, [])

  // ── 命令浮层（/ 前缀）──
  const cmdCandidates = useMemo(() => {
    if (!input.startsWith('/') || input.includes(' ')) return []
    return commands.filter((c) => c.name.startsWith(input))
  }, [input, commands])
  const [cmdSelected, setCmdSelected] = useState(0)
  useEffect(() => setCmdSelected(0), [cmdCandidates.length])

  // ── @ 引用浮层：检测光标前 @token；候选 = 知识库文档 + 文件夹文件 ──
  const [mentionQuery, setMentionQuery] = useState<string | null>(null)
  const [mentionSelected, setMentionSelected] = useState(0)
  const [docCandidates, setDocCandidates] = useState<{ workspace: string | null; docs: DocumentSummary[] } | null>(null)
  const [fileCandidates, setFileCandidates] = useState<string[]>([])
  useEffect(() => setMentionSelected(0), [mentionQuery])

  // 这份候选不是当前工作空间的就当还没有，等着拉
  const workspaceDocs = useMemo(
    () => (docCandidates?.workspace === workspace ? docCandidates.docs : []),
    [docCandidates, workspace],
  )

  // 候选惰性加载（首次 @ 触发）：当前工作空间的文档拉一次；文件按当前文件夹拉
  useEffect(() => {
    if (mentionQuery === null || docCandidates?.workspace === workspace) return
    if (workspace !== null) {
      listDocuments(workspace)
        .then((docs) => setDocCandidates({ workspace, docs }))
        .catch(() => setDocCandidates({ workspace, docs: [] }))
    }
    const d = useFolderStore.getState().dir
    if (d && isElectron()) {
      readDir(d).then((ents) =>
        setFileCandidates(
          ents.filter((e) => e.isFile).map((e) => e.name).slice(0, 50),
        ),
      ).catch(() => setFileCandidates([]))
    }
  }, [mentionQuery, docCandidates, workspace])

  const mentionItems = useMemo(() => {
    if (mentionQuery === null) return []
    const q = mentionQuery.toLowerCase()
    const docs = workspaceDocs
      .filter((d) => !q || d.title.toLowerCase().includes(q))
      .slice(0, 6)
      .map((d) => ({ kind: 'doc' as const, label: d.title, insert: `@${d.title} ` }))
    const files = fileCandidates
      .filter((f) => !q || f.toLowerCase().includes(q))
      .slice(0, 6)
      .map((f) => ({ kind: 'file' as const, label: f, insert: `@${f} ` }))
    return [...docs, ...files]
  }, [mentionQuery, workspaceDocs, fileCandidates])

  /** 光标前检测 @token：返回 token 起始索引（无则 null），并驱动浮层状态 */
  const detectMention = useCallback((text: string, caret: number) => {
    const before = text.slice(0, caret)
    const m = before.match(/(^|\s)@([^\s@]*)$/)
    if (m) {
      setMentionQuery(m[2])
      return caret - m[2].length - 1
    }
    setMentionQuery(null)
    return null
  }, [])

  const pickMention = useCallback((insert: string, tokenStart: number) => {
    const el = textareaRef.current
    const caret = el?.selectionStart ?? input.length
    const next = input.slice(0, tokenStart) + insert + input.slice(caret)
    setInput(next)
    setMentionQuery(null)
    // 光标落在插入后
    requestAnimationFrame(() => {
      const pos = tokenStart + insert.length
      el?.focus()
      el?.setSelectionRange(pos, pos)
    })
  }, [input])

  const runCommand = useCallback(
    (name: string) => {
      setInput('')
      if (name === '/model') {
        setModelOpen(true)
        return
      }
      props.onCommand(name)
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [],
  )

  const handleSend = useCallback(async () => {
    const text = input.trim()
    if (!text || streaming) return
    if (text.startsWith('/')) {
      const known = commands.some((c) => c.name === text)
      if (known) {
        runCommand(text)
      } else if (cmdCandidates.length > 0) {
        runCommand(cmdCandidates[Math.min(cmdSelected, cmdCandidates.length - 1)].name)
      }
      return
    }
    if (mentionQuery !== null && mentionItems.length > 0) {
      // @ 浮层开着：Enter 是选引用而非发送
      const item = mentionItems[Math.min(mentionSelected, mentionItems.length - 1)]
      const caret = textareaRef.current?.selectionStart ?? input.length
      const start = detectMention(input, caret) ?? Math.max(0, caret - mentionQuery.length - 1)
      pickMention(item.insert, start)
      return
    }
    setInput('')
    setHistoryIdx(-1)
    pushHistory(text)
    props.onSend(text)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [input, streaming, commands, cmdCandidates, cmdSelected, runCommand,
    mentionQuery, mentionItems, mentionSelected, detectMention, pickMention, pushHistory])

  const onTextareaKey = useCallback(
    (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
      const el = e.currentTarget
      const caret = el.selectionStart
      const atFirstLine = !input.slice(0, caret).includes('\n')

      // @ 引用浮层激活：↑↓ 选择、Enter/Tab 确认、Esc 关闭
      if (mentionQuery !== null && mentionItems.length > 0) {
        if (e.key === 'ArrowUp') { e.preventDefault(); setMentionSelected((i) => Math.max(0, i - 1)); return }
        if (e.key === 'ArrowDown') { e.preventDefault(); setMentionSelected((i) => Math.min(mentionItems.length - 1, i + 1)); return }
        if (e.key === 'Escape') { e.preventDefault(); setMentionQuery(null); return }
      }

      // 命令浮层激活：↑↓ 选择、Tab 补全
      if (cmdCandidates.length > 0) {
        if (e.key === 'ArrowUp') { e.preventDefault(); setCmdSelected((i) => Math.max(0, i - 1)); return }
        if (e.key === 'ArrowDown') { e.preventDefault(); setCmdSelected((i) => Math.min(cmdCandidates.length - 1, i + 1)); return }
        if (e.key === 'Tab') {
          e.preventDefault()
          setInput(cmdCandidates[Math.min(cmdSelected, cmdCandidates.length - 1)].name + ' ')
          return
        }
      }

      // 输入历史：光标在首行时 ↑↓ 翻
      if (e.key === 'ArrowUp' && atFirstLine && historyRef.current.length > 0) {
        e.preventDefault()
        const next = Math.min(historyIdx + 1, historyRef.current.length - 1)
        setHistoryIdx(next)
        setInput(historyRef.current[historyRef.current.length - 1 - next] ?? '')
        return
      }
      if (e.key === 'ArrowDown' && historyIdx >= 0) {
        e.preventDefault()
        const next = historyIdx - 1
        setHistoryIdx(next)
        setInput(next < 0 ? '' : historyRef.current[historyRef.current.length - 1 - next] ?? '')
      }
    },
    [input, cmdCandidates, cmdSelected, mentionQuery, mentionItems, historyIdx],
  )

  const onTextareaChange = useCallback(
    (e: React.ChangeEvent<HTMLTextAreaElement>) => {
      setInput(e.target.value)
      detectMention(e.target.value, e.target.selectionStart)
    },
    [detectMention],
  )

  /** 「+」引用文件/目录：系统对话框选路径，光标处插入 @引用 */
  const pickFileToMention = useCallback(async () => {
    if (!isElectron()) return
    let picked: string | null = null
    try {
      picked = await showOpenDialog()
    } catch {
      return
    }
    if (!picked) return
    const el = textareaRef.current
    const caret = el?.selectionStart ?? input.length
    const token = `@${picked} `
    setInput(input.slice(0, caret) + token + input.slice(caret))
    setMentionQuery(null)
    requestAnimationFrame(() => {
      el?.focus()
      el?.setSelectionRange(caret + token.length, caret + token.length)
    })
  }, [input])

  return (
    <div className="flex flex-col h-full bg-background">
      {/* 头部（容器注入：文件夹 = 会话切换器；助手 = 标识） */}
      <div className="shrink-0 flex items-center px-2 py-1.5 border-b border-border">
        {header}
      </div>

      {/* 消息流 */}
      <div ref={scrollRef} className="flex-1 overflow-y-auto px-4 py-3 min-h-0">
        {entries.length === 0 && !streaming && (
          <div className="flex flex-col items-center justify-center h-full text-center gap-3">
            <div className="w-12 h-12 rounded-xl bg-primary/10 flex items-center justify-center">
              {variant === 'assistant'
                ? <Sparkles className="h-6 w-6 text-primary" />
                : <History className="h-6 w-6 text-primary" />}
            </div>
            <div>
              <p className="text-sm font-medium text-foreground">{props.emptyTitle}</p>
              <p className="text-xs text-muted-foreground mt-1 max-w-[260px]">{props.emptyHint}</p>
            </div>
          </div>
        )}
        <div className="space-y-2.5">
          {entries.map((entry) => (
            <EntryView
              key={entry.id}
              entry={entry}
              streaming={streaming}
              onToggle={() => props.onToggleEntry(entry.id)}
            />
          ))}
          {lastNotice && (
            <div className="ml-6 text-[11px] text-muted-foreground whitespace-pre-wrap bg-muted/30 rounded-md p-2 border border-border/50">
              {lastNotice}
            </div>
          )}
          {/* 进行时状态行（当前动作；纯文本流式段只留光标） */}
          {streaming && (activity || entries[entries.length - 1]?.kind !== 'assistant') && (
            <div className="flex items-center gap-2 text-xs text-muted-foreground py-0.5">
              <Loader2 className="h-3 w-3 animate-spin" />
              <span>{activity ?? '思考中…'}</span>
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
              onClick={() => props.onApprove({ action: 'allow_once' })}
              className="flex items-center gap-1 px-3 py-1 rounded-md bg-primary text-primary-foreground text-xs cursor-pointer hover:opacity-90 transition-opacity"
            >
              <Check className="h-3 w-3" /> 允许
            </button>
            <button
              onClick={() => props.onApprove({ action: 'deny' })}
              className="flex items-center gap-1 px-3 py-1 rounded-md bg-destructive/10 text-destructive text-xs cursor-pointer hover:bg-destructive/20 transition-colors"
            >
              <X className="h-3 w-3" /> 拒绝
            </button>
          </div>
        </div>
      )}

      {pendingQuestions.length > 0 && (
        <QuestionPanel
          // 换了一组问题就整个重来：上一组勾的、填的不带过来
          key={pendingQuestions.map((question) => question.id).join(',')}
          questions={pendingQuestions}
          onAnswer={props.onAnswerQuestions}
        />
      )}

      {/* 输入区 */}
      <div className="shrink-0 p-2.5 space-y-1">
        {/* @ 引用浮层（贴输入框上方） */}
        {mentionQuery !== null && mentionItems.length > 0 && (
          <div className="rounded-md border border-border bg-background shadow-lg overflow-hidden">
            {mentionItems.map((item, i) => (
              <button
                key={`${item.kind}-${item.label}`}
                onMouseDown={(e) => {
                  e.preventDefault()
                  const caret = textareaRef.current?.selectionStart ?? input.length
                  const start = detectMention(input, caret)
                    ?? Math.max(0, caret - mentionQuery.length - 1)
                  pickMention(item.insert, start)
                }}
                onMouseEnter={() => setMentionSelected(i)}
                className={`w-full flex items-center gap-2 text-left text-xs px-3 py-1.5 cursor-pointer ${
                  i === mentionSelected ? 'bg-accent text-accent-foreground' : 'hover:bg-accent/40'
                }`}
              >
                {item.kind === 'doc'
                  ? <FileText className="h-3 w-3 shrink-0 text-muted-foreground" />
                  : <AtSign className="h-3 w-3 shrink-0 text-muted-foreground" />}
                <span className="truncate">{item.label}</span>
                <span className="ml-auto text-[10px] text-muted-foreground shrink-0">
                  {item.kind === 'doc' ? '文档' : '文件'}
                </span>
              </button>
            ))}
          </div>
        )}

        {/* 命令浮层 */}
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

        {/* 一体输入卡：textarea + 底栏（ZCode 式：+ 引用 / 完全访问 · 模型 / 思考 / 用量 / ↑ 发送） */}
        <div className="rounded-2xl border border-border bg-muted/20 focus-within:border-primary/40 focus-within:bg-background transition-colors px-3 pt-2.5 pb-2">
          <div className="flex items-end gap-2">
            <textarea
              ref={textareaRef}
              value={input}
              onChange={onTextareaChange}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !e.shiftKey) {
                  e.preventDefault()
                  void handleSend()
                  return
                }
                onTextareaKey(e)
              }}
              placeholder={props.placeholder}
              rows={1}
              className="flex-1 bg-transparent text-sm outline-none resize-none placeholder:text-muted-foreground/60 max-h-40"
            />
          </div>

          {/* 底栏：左 = 引用与权限态；右 = 用量 + 模型/思考 + 发送 */}
          <div className="flex items-center gap-1.5 pt-2 mt-1.5 border-t border-border/60">
            {isElectron() && (
              <button
                onClick={() => void pickFileToMention()}
                title="引用文件或目录"
                className="shrink-0 w-7 h-7 flex items-center justify-center rounded-lg text-muted-foreground hover:bg-accent hover:text-foreground transition-colors cursor-pointer"
              >
                <Plus className="h-4 w-4" />
              </button>
            )}
            <span
              className="flex items-center gap-1 text-[11px] text-amber-500/90 bg-amber-500/10 rounded-md px-1.5 py-1 shrink-0"
              title="Bypass 模式：工具默认放行，仅危险路径拦截"
            >
              <ShieldCheck className="h-3 w-3" />
              完全访问
            </span>

            <div className="ml-auto flex items-center gap-1.5 min-w-0">
              {usage && usage.max > 0 && <ContextMeter used={usage.used} max={usage.max} />}
              {models.length > 0 && (
                <Popover open={modelOpen} onOpenChange={setModelOpen}>
                  <PopoverTrigger
                    render={
                      <button
                        className="flex items-center gap-1 text-[11px] bg-muted/40 rounded-md px-1.5 py-1 outline-none cursor-pointer hover:bg-muted/60 transition-colors max-w-[150px] truncate"
                        title="切换模型"
                      />
                    }
                  >
                    {model || '选择模型'}
                  </PopoverTrigger>
                  <PopoverContent align="end" className="w-56 p-1 max-h-48 overflow-y-auto">
                    {models.map((m) => (
                      <button
                        key={m}
                        onClick={() => { setModelOpen(false); props.onSetModel(m) }}
                        className={`w-full text-left text-xs px-2 py-1.5 rounded cursor-pointer hover:bg-accent/40 ${m === model ? 'text-primary font-medium' : 'text-foreground'}`}
                      >
                        {m}
                      </button>
                    ))}
                  </PopoverContent>
                </Popover>
              )}

              <Popover open={thinkingOpen} onOpenChange={setThinkingOpen}>
                <PopoverTrigger
                  render={
                    <button
                      className="flex items-center gap-1 text-[11px] bg-muted/40 rounded-md px-1.5 py-1 outline-none cursor-pointer hover:bg-muted/60 transition-colors shrink-0"
                      title="思考强度"
                    />
                  }
                >
                  <Brain className="h-3 w-3 text-muted-foreground" />
                  {THINKING_OPTIONS.find((o) => o.value === thinking)?.label ?? '默认'}
                </PopoverTrigger>
                <PopoverContent align="end" className="w-32 p-1">
                  {THINKING_OPTIONS.map((o) => (
                    <button
                      key={o.value}
                      onClick={() => { setThinkingOpen(false); props.onSetThinking(o.value) }}
                      className={`w-full text-left text-xs px-2 py-1.5 rounded cursor-pointer hover:bg-accent/40 flex items-center justify-between ${o.value === thinking ? 'text-primary font-medium' : 'text-foreground'}`}
                    >
                      {o.label}
                      {o.value === thinking && <Check className="h-3 w-3" />}
                    </button>
                  ))}
                </PopoverContent>
              </Popover>

              {/* 圆形发送/停止（ZCode 式 ↑） */}
              {streaming ? (
                <button
                  onClick={props.onAbort}
                  title="停止"
                  className="shrink-0 w-8 h-8 rounded-full bg-destructive/15 text-destructive flex items-center justify-center cursor-pointer hover:bg-destructive/25 transition-colors"
                >
                  <Square className="h-3 w-3 fill-current" />
                </button>
              ) : (
                <button
                  onClick={() => void handleSend()}
                  disabled={!input.trim()}
                  title="发送"
                  className="shrink-0 w-8 h-8 rounded-full bg-primary text-primary-foreground disabled:opacity-25 flex items-center justify-center cursor-pointer hover:opacity-90 transition-all"
                >
                  <ArrowUp className="h-4 w-4" />
                </button>
              )}
            </div>
          </div>
        </div>

        {/* 快捷键提示行 */}
        <div className="flex items-center gap-2 px-1 text-[10px] text-muted-foreground/70">
          <span>Enter 发送</span>
          <span>·</span>
          <span>Shift+Enter 换行</span>
          <span>·</span>
          <span>↑ 历史</span>
          <span>·</span>
          <span>@ 引用{dir ? '文档/文件' : '文档'}</span>
          <span>·</span>
          <span>/ 命令</span>
        </div>
      </div>
    </div>
  )
}

// ─── 上下文用量（每次模型调用后 Usage 事件刷新） ─────────────────

function ContextMeter({ used, max }: { used: number; max: number }) {
  const pct = Math.min(100, Math.round((used / max) * 100))
  const fmt = (n: number) => n.toLocaleString()
  // 阈值对齐自动压缩策略的节奏：临近压缩变黄，超过即红
  const barColor = pct >= 90 ? 'bg-red-500' : pct >= 70 ? 'bg-amber-500' : 'bg-emerald-500'
  return (
    <div
      className="ml-auto flex items-center gap-1.5"
      title={`上下文 ${fmt(used)} / ${fmt(max)} tokens（自动压缩阈值内）`}
    >
      <Gauge className="h-3 w-3 text-muted-foreground" />
      <span className="text-[10px] text-muted-foreground tabular-nums">{pct}%</span>
      <div className="w-12 h-1 rounded-full bg-muted overflow-hidden">
        <div className={`h-full rounded-full transition-all ${barColor}`} style={{ width: `${pct}%` }} />
      </div>
    </div>
  )
}

// ─── 消息渲染（缩进块用户消息 / 全宽 assistant / 折叠 thinking） ──

function QuestionPanel({
  questions,
  onAnswer,
}: {
  questions: UserQuestion[]
  onAnswer(answers: QuestionAnswer[] | null): void
}) {
  const [selected, setSelected] = useState<Record<string, number[]>>({})
  const [custom, setCustom] = useState<Record<string, string>>({})

  const choose = (question: UserQuestion, index: number) => {
    setSelected((current) => ({
      ...current,
      [question.id]: question.multi_select
        ? current[question.id]?.includes(index)
          ? current[question.id].filter((item) => item !== index)
          : [...(current[question.id] ?? []), index].sort((a, b) => a - b)
        : [index],
    }))
  }

  const complete = questions.every((question) => {
    const picked = selected[question.id]?.length ?? 0
    return picked > 0 || (custom[question.id]?.trim().length ?? 0) > 0
  })

  const submit = () => {
    onAnswer(
      questions.map((question) => ({
        id: question.id,
        selected: selected[question.id] ?? [],
        custom: custom[question.id]?.trim() || undefined,
      })),
    )
  }

  return (
    <div className="shrink-0 border-t border-border p-3 bg-muted/30 space-y-3">
      {questions.map((question) => (
        <div key={question.id} className="space-y-2">
          <div className="flex items-center gap-2">
            <Brain className="h-4 w-4 text-primary shrink-0" />
            <span className="text-sm font-medium">{question.header}</span>
            <span className="text-xs text-muted-foreground">{question.question}</span>
          </div>
          {question.detail && (
            <p className="text-xs text-muted-foreground ml-6">{question.detail}</p>
          )}
          <div className="ml-6 flex flex-col gap-1.5">
            {question.options.map((option, index) => {
              const active = selected[question.id]?.includes(index) ?? false
              return (
                <button
                  key={`${question.id}-${index}`}
                  onClick={() => choose(question, index)}
                  className={`text-left px-2.5 py-1.5 rounded-md border text-xs transition-colors cursor-pointer ${
                    active
                      ? 'border-primary/60 bg-primary/10 text-foreground'
                      : 'border-border bg-background text-muted-foreground hover:bg-accent/40'
                  }`}
                >
                  <span className="font-medium">{option.label}</span>
                  {option.description && (
                    <span className="block text-[11px] text-muted-foreground">{option.description}</span>
                  )}
                </button>
              )
            })}
            <input
              value={custom[question.id] ?? ''}
              onChange={(event) =>
                setCustom((current) => ({ ...current, [question.id]: event.target.value }))
              }
              placeholder="其它答案（可选）"
              className="px-2.5 py-1.5 rounded-md border border-border bg-background text-xs outline-none focus:border-primary/60"
            />
          </div>
        </div>
      ))}
      <div className="flex justify-end gap-2">
        <button
          onClick={() => onAnswer(null)}
          className="px-3 py-1 rounded-md text-xs text-muted-foreground hover:bg-accent cursor-pointer"
        >
          跳过
        </button>
        <button
          disabled={!complete}
          onClick={submit}
          className="flex items-center gap-1 px-3 py-1 rounded-md bg-primary text-primary-foreground text-xs cursor-pointer hover:opacity-90 disabled:opacity-40 disabled:cursor-not-allowed"
        >
          <Check className="h-3 w-3" /> 提交
        </button>
      </div>
    </div>
  )
}

function EntryView({
  entry, streaming, onToggle,
}: {
  entry: Entry
  streaming: boolean
  onToggle: () => void
}) {
  switch (entry.kind) {
    case 'user':
      // ZCode 桌面式：右对齐圆角气泡，hover 出复制
      return (
        <div className="group flex items-start justify-end gap-1.5">
          <div className="max-w-[78%] rounded-2xl rounded-br-md border border-primary/15 bg-primary/10 px-3.5 py-2">
            <p className="text-sm text-foreground/90 whitespace-pre-wrap leading-relaxed">
              {entry.content}
            </p>
          </div>
          <CopyButton text={entry.content} />
        </div>
      )
    case 'assistant':
      return (
        <div className="group flex gap-2.5">
          <div className="flex-1 min-w-0 pt-0.5">
            {entry.thinking && (
              <button
                onClick={onToggle}
                className="flex items-center gap-1.5 text-xs text-muted-foreground/80 hover:text-foreground cursor-pointer mb-1"
              >
                {entry.thinkingOpen ? <ChevronDown className="h-3 w-3" /> : <ChevronRight className="h-3 w-3" />}
                <Brain className="h-3 w-3" />
                <span>思考{entry.thinkingMs ? ` · ${thinkingDuration(entry.thinkingMs)}` : ''}</span>
              </button>
            )}
            {entry.thinkingOpen && entry.thinking && (
              <div className="text-xs text-muted-foreground italic border-l-2 border-border pl-2.5 mb-1.5 whitespace-pre-wrap leading-relaxed">
                {entry.thinking}
              </div>
            )}
            {entry.content && (
              <div className="text-sm text-foreground leading-relaxed">
                <div className="prose prose-sm dark:prose-invert max-w-none [&>*:first-child]:mt-0 [&>*:last-child]:mb-0 prose-pre:bg-muted prose-pre:rounded-md prose-code:text-xs prose-p:my-1.5">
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
      )
    case 'tool':
      return (
        <div className="ml-6 group">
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
      )
    case 'notice':
      return (
        <div className="ml-6 text-[11px] text-muted-foreground whitespace-pre-wrap bg-muted/30 rounded-md p-2 border border-border/50">
          {entry.text}
        </div>
      )
    case 'error':
      return (
        <div className="ml-6 rounded-md px-3 py-2 text-xs bg-destructive/10 text-destructive border border-destructive/20">
          {entry.message}
        </div>
      )
  }
}

/** hover 复制按钮（消息右缘） */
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
      className="self-start mt-1 opacity-0 group-hover:opacity-100 shrink-0 w-6 h-6 flex items-center justify-center rounded text-muted-foreground hover:text-foreground transition-all cursor-pointer"
    >
      {copied ? <Check className="h-3 w-3 text-green-500" /> : <Copy className="h-3 w-3" />}
    </button>
  )
}

/** 工具结果：编辑类工具的 unified diff 行级着色，其他等宽块 */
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

/** 思考时长（ZCode 式「持续了几秒」） */
function thinkingDuration(ms: number): string {
  const s = Math.max(1, Math.round(ms / 1000))
  if (s < 60) return `${s} 秒`
  return `${Math.floor(s / 60)} 分 ${s % 60} 秒`
}
