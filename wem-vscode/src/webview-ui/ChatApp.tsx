import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import { ContextPanel } from './ContextPanel'
import {
  abortSession,
  compactSession,
  createSession,
  destroySession,
  cancelAgent,
  subscribeAgent,
  subscribeSession,
  unsubscribeAgent,
  unsubscribeSession,
  listModels,
  listSessions,
  resolveApproval,
  resolveQuestions,
  sendMessage,
  sendSubAgentMessage,
  updateIdeContext,
  updateSessionModel,
} from './api'
import {
  applyChatEvent,
  emptyChatState,
  historyToEntries,
  resetChatIds,
  usageFromSnapshot,
} from './chatState'
import {
  connect,
  currentHostState,
  onHostState,
  onIdeContext,
  onNotification,
  onPrefill,
  type HostState,
} from './bridge'
import type {
  AgentErrorNotification,
  ChatState,
  ChatUsage,
  Entry,
  QuestionAnswer,
  SessionSummary,
} from './types'
import type { AgentStreamEvent } from './generated/AgentStreamEvent'
import type { CompactStatus } from './generated/CompactStatus'
import type { RosterEntry } from './generated/RosterEntry'
import type { SessionMetadataNotification } from './generated/SessionMetadataNotification'
import { rpcNotifications } from './generated/rpcMethods'

const THINKING_OPTIONS = [
  { value: 'default', label: '默认' },
  { value: 'off', label: '关闭' },
  { value: 'low', label: '低' },
  { value: 'medium', label: '中' },
  { value: 'high', label: '高' },
] as const

type ThinkingValue = (typeof THINKING_OPTIONS)[number]['value']

function renderIdeContext(context: unknown): string {
  const value = context as {
    activeFile?: {
      label: string
      path: string
      selection?: { start: { line: number; character: number } }
      activeSelectionContent?: string
    }
    openTabs?: Array<{ path: string }>
  }
  const lines: string[] = []
  if (value.activeFile) {
    lines.push(`active_file: ${value.activeFile.label}`)
    if (value.activeFile.activeSelectionContent?.trim()) {
      lines.push('active_selection:')
      lines.push(value.activeFile.activeSelectionContent)
    } else if (value.activeFile.selection) {
      const start = value.activeFile.selection.start
      lines.push(
        `cursor: ${value.activeFile.path} line ${start.line}, column ${start.character}`,
      )
    }
  }
  if (value.openTabs?.length) {
    lines.push('open_tabs:')
    lines.push(...value.openTabs.slice(0, 100).map((tab) => `- ${tab.path}`))
  }
  return lines.length
    ? `<wem_context source="ide">\n${lines.join('\n')}\n</wem_context>`
    : ''
}

export function ChatApp(): React.ReactElement {
  const [host, setHost] = useState<HostState>(currentHostState)
  const [chat, setChat] = useState<ChatState>(() => emptyChatState())
  const [sessions, setSessions] = useState<SessionSummary[]>([])
  const [screen, setScreen] = useState<'home' | 'chat'>('home')
  const [models, setModels] = useState<string[]>([])
  const [model, setModel] = useState('')
  const [thinking, setThinking] = useState<ThinkingValue>('default')
  const [input, setInput] = useState('')
  const [ready, setReady] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [followOutput, setFollowOutput] = useState(true)
  const [agents, setAgents] = useState<RosterEntry[]>([])
  const [selectedAgent, setSelectedAgent] = useState('main')
  const [contextOpen, setContextOpen] = useState(false)

  const chatRef = useRef(chat)
  const selectedAgentRef = useRef('main')
  const messagesRef = useRef<HTMLDivElement>(null)
  const textareaRef = useRef<HTMLTextAreaElement>(null)
  const folderRef = useRef<string | null>(null)
  const modelsRef = useRef<string[]>([])
  const bootRef = useRef(false)
  const settingsSyncRef = useRef<Promise<boolean>>(Promise.resolve(true))
  useEffect(() => {
    chatRef.current = chat
  }, [chat])
  useEffect(() => {
    selectedAgentRef.current = selectedAgent
  }, [selectedAgent])
  useEffect(() => {
    modelsRef.current = models
  }, [models])

  useEffect(() => {
    if (!followOutput) return
    const el = messagesRef.current
    if (el) el.scrollTop = el.scrollHeight
  }, [chat.entries, chat.activity, chat.queuedInputs, followOutput])

  useEffect(() => {
    const el = textareaRef.current
    if (!el) return
    el.style.height = 'auto'
    el.style.height = `${Math.min(el.scrollHeight, 150)}px`
  }, [input])

  useEffect(() => {
    if (ready) textareaRef.current?.focus()
  }, [ready, chat.sessionId])

  const refreshSessions = async (folder: string) => {
    const summaries = await listSessions(folder)
    setSessions(summaries)
    return summaries
  }

  /** 离开当前会话视图（切会话、回列表、新建、删除）：退掉它在 daemon 侧的转发——
   *  订阅归连接、不随视图释放。选中成员不是主 agent 时它另有一条事件流，一并退；
   *  下一个还是同一个会话时只退成员那条，会话本身马上重订 */
  const leaveCurrentView = async (nextSessionId?: string): Promise<void> => {
    const sessionId = chatRef.current.sessionId
    if (!sessionId) return
    if (selectedAgentRef.current !== 'main') {
      await unsubscribeAgent(sessionId, selectedAgentRef.current).catch(() => {})
    }
    if (sessionId !== nextSessionId) await unsubscribeSession(sessionId).catch(() => {})
  }

  const openSession = async (sessionId: string) => {
    await leaveCurrentView(sessionId)
    const snapshot = await subscribeSession(sessionId)
    resetChatIds()
    settingsSyncRef.current = Promise.resolve(true)
    if (snapshot.main_agent.config.model) setModel(snapshot.main_agent.config.model)
    setChat({
      ...emptyChatState(sessionId),
      entries: historyToEntries(snapshot.main_agent.history.entries),
      usage: usageFromSnapshot(snapshot.main_agent.usage),
    })
    setAgents([snapshot.roster.main_agent, ...snapshot.roster.sub_agents])
    setSelectedAgent('main')
    setScreen('chat')
  }

  const switchAgent = async (agentId: string) => {
    const sessionId = chatRef.current.sessionId
    if (!sessionId) return
    // 上一个选中成员的事件流不再看：退掉，别让它挂到连接关闭
    if (selectedAgentRef.current !== 'main') {
      await unsubscribeAgent(sessionId, selectedAgentRef.current).catch(() => {})
    }
    const snapshot = await subscribeAgent(sessionId, agentId)
    resetChatIds()
    setChat({
      ...emptyChatState(sessionId),
      entries: historyToEntries(snapshot.history.entries),
      usage: usageFromSnapshot(snapshot.usage),
      pendingApproval: snapshot.pending_approval
        ? {
            approvalId: snapshot.pending_approval.approval_id,
            toolName: snapshot.pending_approval.tool_name,
            message: snapshot.pending_approval.message,
          }
        : null,
      pendingQuestions: snapshot.pending_question?.questions ?? [],
    })
    setSelectedAgent(agentId)
  }

  const boot = async (folder: string) => {
    const modelList = await listModels()
    setModels(modelList.models)
    setModel((current) => current || modelList.defaultModel)
    await refreshSessions(folder)
    setReady(true)
  }

  useEffect(() => {
    return onHostState((state) => {
      setHost(state)
      folderRef.current = state.folder
      if (state.daemon !== 'connected' || !state.folder || bootRef.current) return
      bootRef.current = true
      void boot(state.folder).catch((cause: unknown) => {
        setError(cause instanceof Error ? cause.message : String(cause))
      })
    })
  }, [])

  useEffect(() => {
    void connect().catch((cause: unknown) => {
      setError(cause instanceof Error ? cause.message : String(cause))
    })
  }, [])

  useEffect(() => {
    return onNotification((params, method) => {
      if (method === rpcNotifications.agent_event) {
        const notification = params as AgentStreamEvent
        if (
          notification.session_id !== chatRef.current.sessionId ||
          notification.agent_id !== selectedAgentRef.current
        ) {
          return
        }
        setChat((current) => applyChatEvent(current, notification.event))
        if (
          notification.event.type === 'run_settled' &&
          folderRef.current
        ) {
          void refreshSessions(folderRef.current).catch(() => {})
        }
        return
      }
      if (method === rpcNotifications.session_metadata) {
        const notification = params as SessionMetadataNotification
        if (notification.session_id !== chatRef.current.sessionId) return
        setAgents([notification.roster.main_agent, ...notification.roster.sub_agents])
        return
      }
      if (method === rpcNotifications.agent_error) {
        const notification = params as AgentErrorNotification
        if (notification.session_id !== chatRef.current.sessionId) return
        setChat((current) =>
          applyChatEvent(current, { type: 'error', message: notification.error }),
        )
      }
    })
  }, [])

  useEffect(() => {
    let last = 0
    return onIdeContext((context) => {
      const sessionId = chatRef.current.sessionId
      const text = renderIdeContext(context)
      if (!sessionId || !text) return
      const now = Date.now()
      if (now - last < 800) return
      last = now
      void updateIdeContext(sessionId, text).catch(() => {})
    })
  }, [])

  useEffect(() => {
    return onPrefill((text) => {
      void send(text)
    })
  }, [])

  async function send(text: string): Promise<void> {
    const value = text.trim()
    const sessionId = chatRef.current.sessionId
    if (!sessionId || !value || chatRef.current.streaming) return
    const settingsSynced = await settingsSyncRef.current
    if (!settingsSynced) return
    setFollowOutput(true)
    setInput('')
    setChat((current) => ({ ...current, streaming: true, activity: '思考中' }))
    try {
      if (selectedAgentRef.current === 'main') {
        await sendMessage(sessionId, value)
      } else {
        await sendSubAgentMessage(sessionId, selectedAgentRef.current, value)
      }
    } catch (cause) {
      setChat((current) =>
        applyChatEvent(current, {
          type: 'error',
          message: cause instanceof Error ? cause.message : String(cause),
        }),
      )
    }
  }

  async function newSession(): Promise<void> {
    const folder = folderRef.current
    if (!folder) return
    await leaveCurrentView()
    const sessionId = await createSession({
      folder,
      model: model || modelsRef.current[0],
      thinking: thinking === 'default' ? null : thinking,
    })
    const snapshot = await subscribeSession(sessionId)
    settingsSyncRef.current = Promise.resolve(true)
    resetChatIds()
    setChat(emptyChatState(sessionId))
    setAgents(snapshot.roster.sub_agents)
    setSelectedAgent('main')
    await refreshSessions(folder)
    setScreen('chat')
  }

  async function removeSession(id: string): Promise<void> {
    if (chatRef.current.sessionId === id) await leaveCurrentView()
    await destroySession(id)
    const folder = folderRef.current
    if (folder) {
      const summaries = await refreshSessions(folder)
      if (chatRef.current.sessionId === id) {
        if (summaries[0]) await openSession(summaries[0].id)
        else {
          setChat(emptyChatState())
          setScreen('home')
        }
      }
    }
  }

  async function changeSession(id: string): Promise<void> {
    await openSession(id)
  }

  async function goHome(): Promise<void> {
    await leaveCurrentView()
    setScreen('home')
    if (folderRef.current) await refreshSessions(folderRef.current)
  }

  async function stopCurrent(): Promise<void> {
    const sessionId = chatRef.current.sessionId
    if (!sessionId) return
    if (selectedAgentRef.current === 'main') {
      await abortSession(sessionId).catch(() => {})
    } else {
      await cancelAgent(sessionId, selectedAgentRef.current).catch(() => {})
    }
  }

  async function changeModel(next: string): Promise<void> {
    const previous = model
    setModel(next)
    const sessionId = chatRef.current.sessionId
    if (!sessionId) return
    const synced = await syncSessionSettings({ sessionId, model: next })
    if (!synced) setModel(previous)
  }

  async function changeThinking(next: ThinkingValue): Promise<void> {
    const previous = thinking
    setThinking(next)
    const sessionId = chatRef.current.sessionId
    if (!sessionId) return
    const synced = await syncSessionSettings({
      sessionId,
      thinking: next === 'default' ? null : next,
    })
    if (!synced) setThinking(previous)
  }

  function syncSessionSettings(input: {
    sessionId: string
    model?: string
    thinking?: string | null
  }): Promise<boolean> {
    const operation = updateSessionModel(input)
      .then(() => true)
      .catch((cause: unknown) => {
        const message = cause instanceof Error ? cause.message : String(cause)
        setChat((current) =>
          applyChatEvent(current, {
            type: 'error',
            message: `模型设置失败：${message}`,
          }),
        )
        return false
      })
    settingsSyncRef.current = operation
    return operation
  }

  async function decideApproval(
    sessionId: string,
    approvalId: string,
    decision: 'allow_once' | 'deny',
  ): Promise<void> {
    try {
      await resolveApproval(sessionId, approvalId, { action: decision })
      setChat((current) =>
        current.pendingApproval?.approvalId === approvalId
          ? { ...current, pendingApproval: null }
          : current,
      )
    } catch (cause) {
      setChat((current) =>
        applyChatEvent(current, {
          type: 'error',
          message: `审批提交失败：${cause instanceof Error ? cause.message : String(cause)}`,
        }),
      )
    }
  }

  const currentSession = chat.sessionId
  const closeContext = useCallback(() => setContextOpen(false), [])
  const currentSessionTitle = useMemo(
    () => sessions.find((item) => item.id === currentSession)?.title ?? '新会话',
    [currentSession, sessions],
  )

  if (error) return <div className="state-page error">初始化失败：{error}</div>
  if (!ready) {
    if (host.daemon !== 'connected') {
      return <div className="state-page">正在连接 Wem daemon…</div>
    }
    if (!host.folder) return <div className="state-page">请先打开一个工作区</div>
    return <div className="state-page">正在准备会话…</div>
  }

  if (screen === 'home') {
    return (
      <SessionLanding
        folder={host.folder}
        daemon={host.daemon}
        sessions={sessions}
        onNew={() => void newSession()}
        onOpen={(id) => void changeSession(id)}
        onDelete={(id) => void removeSession(id)}
      />
    )
  }

  return (
    <div className="app">
      <header className="toolbar">
        <button className="icon-button" onClick={() => void goHome()} title="返回会话列表">
          <span className="codicon codicon-arrow-left" />
        </button>
        <div className="chat-heading">
          <span className="chat-title">{currentSessionTitle}</span>
          <span className="brand-meta">{model || '默认模型'}</span>
        </div>
        <select
          className="agent-switcher"
          value={selectedAgent}
          onChange={(event) => void switchAgent(event.target.value)}
          title="切换主/子 Agent"
        >
          {agents.map((agent) => (
            <option key={agent.id} value={agent.id}>
              {agent.id === 'main'
                ? '主 Agent'
                : agent.name || agent.summary || agent.id.slice(0, 8)}
            </option>
          ))}
        </select>
        <button className="icon-button" onClick={() => void newSession()} title="新建会话">
          <span className="codicon codicon-add" />
        </button>
        <button
          className="icon-button"
          disabled={!currentSession || chat.streaming}
          onClick={() => currentSession && void compactSession(currentSession)}
          title="压缩上下文"
        >
          <span className="codicon codicon-collapse-all" />
        </button>
        <button
          className="icon-button"
          disabled={!currentSession}
          onClick={() => setContextOpen(true)}
          title="上下文：查看 token 构成与条目"
        >
          <span className="codicon codicon-pie-chart" />
        </button>
      </header>

      <main
        className="messages"
        ref={messagesRef}
        onScroll={(event) => {
          const el = event.currentTarget
          const distance = el.scrollHeight - el.scrollTop - el.clientHeight
          setFollowOutput(distance < 48)
        }}
      >
        {chat.entries.length === 0 && !chat.streaming && (
          <div className="empty">
            <span className="codicon codicon-sparkle empty-icon" />
            <strong>让 Wem 接手一段工作</strong>
            <span>描述任务、粘贴代码，或右键发送当前选区。</span>
            <div className="quick-actions">
              <button onClick={() => setInput('解释当前选中的代码')}>
                <span className="codicon codicon-code" /> 解释选区
              </button>
              <button onClick={() => setInput('检查当前文件夹的未提交改动，列出风险')}>
                <span className="codicon codicon-diff" /> 检查改动
              </button>
            </div>
          </div>
        )}
        <div className="timeline">
          {chat.entries.map((entry) => (
            <EntryView key={entry.id} entry={entry} />
          ))}
        </div>
        {chat.streaming && (
          <div className="activity">
            <span className="spinner" />
            {chat.activity ?? '处理中'}
          </div>
        )}
        {!followOutput && (
          <button
            className="scroll-bottom"
            onClick={() => {
              setFollowOutput(true)
              const el = messagesRef.current
              if (el) el.scrollTop = el.scrollHeight
            }}
          >
            <span className="codicon codicon-arrow-down" /> 最新
          </button>
        )}
      </main>

      {chat.pendingApproval && (
        <section className="approval">
          <header>
            <strong>{chat.pendingApproval.toolName}</strong>
            <span>请求批准</span>
          </header>
          <p>{chat.pendingApproval.message}</p>
          <div className="actions">
            <button
              className="primary"
              onClick={() =>
                currentSession &&
                void decideApproval(
                  currentSession,
                  chat.pendingApproval!.approvalId,
                  'allow_once',
                )
              }
            >
              允许
            </button>
            <button
              className="danger"
              onClick={() =>
                currentSession &&
                void decideApproval(
                  currentSession,
                  chat.pendingApproval!.approvalId,
                  'deny',
                )
              }
            >
              拒绝
            </button>
          </div>
        </section>
      )}

      {chat.pendingQuestions.length > 0 && currentSession && (
        <QuestionPanel
          sessionId={currentSession}
          questions={chat.pendingQuestions}
          onResolved={() =>
            setChat((current) => ({ ...current, pendingQuestions: [] }))
          }
        />
      )}

      <footer className="composer">
        {host.daemon !== 'connected' && (
          <div className="composer-alert">daemon 已断开，正在重连…</div>
        )}
        {chat.queuedInputs.map((item) => (
          <div key={item.id} className="queued-input">
            <span className="codicon codicon-clock" />
            {item.text}
          </div>
        ))}
        {chat.notice && <div className="composer-note">{chat.notice}</div>}
        <div className="composer-card">
        <textarea
          ref={textareaRef}
          rows={1}
          value={input}
          placeholder={chat.streaming ? '追加指令，稍后继续执行…' : '给 Wem 下指令…'}
          onChange={(event) => setInput(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === 'Enter' && !event.shiftKey) {
              event.preventDefault()
              void send(input)
            }
            if (event.key === 'Escape' && chat.streaming && currentSession) {
              event.preventDefault()
              void stopCurrent()
            }
          }}
        />
        <div className="composer-bar">
          <div className="composer-settings">
            <select value={model} onChange={(event) => void changeModel(event.target.value)}>
              {models.length === 0 && <option value="">默认模型</option>}
              {models.map((item) => (
                <option key={item} value={item}>
                  {item}
                </option>
              ))}
            </select>
            <select
              value={thinking}
              onChange={(event) => void changeThinking(event.target.value as ThinkingValue)}
            >
              {THINKING_OPTIONS.map((item) => (
                <option key={item.value} value={item.value}>
                  {item.label}
                </option>
              ))}
            </select>
          </div>
          <div className="composer-actions">
            {chat.usage && (
              <span className="usage" title={usageTitle(chat.usage)}>
                {chat.usage.max > 0
                  ? Math.round((chat.usage.used / chat.usage.max) * 100)
                  : 0}
                %
              </span>
            )}
            {compactBadge(chat.usage?.compact ?? 'idle')}
            {chat.streaming ? (
              <button
                className="icon-button danger"
                onClick={() =>
                  currentSession && void stopCurrent()
                }
                title="停止（Esc）"
              >
                <span className="codicon codicon-debug-stop" />
              </button>
            ) : (
              <button
                className="icon-button primary"
                disabled={!input.trim()}
                onClick={() => void send(input)}
                title="发送（Enter）"
              >
                <span className="codicon codicon-send" />
              </button>
            )}
          </div>
        </div>
        </div>
        <div className="composer-hint">Enter 发送 · Shift+Enter 换行 · Esc 停止</div>
      </footer>

      {contextOpen && currentSession && (
        <ContextPanel
          sessionId={currentSession}
          agentId={selectedAgent}
          streaming={chat.streaming}
          onClose={closeContext}
        />
      )}
    </div>
  )
}

function SessionLanding({
  folder,
  daemon,
  sessions,
  onNew,
  onOpen,
  onDelete,
}: {
  folder: string | null
  daemon: HostState['daemon']
  sessions: SessionSummary[]
  onNew(): void
  onOpen(id: string): void
  onDelete(id: string): void
}): React.ReactElement {
  const folderName = folder?.split(/[\\/]/).filter(Boolean).pop() ?? '当前目录'
  return (
    <div className="app landing-app">
      <header className="landing-top">
        <div className="brand-row">
          <span className="codicon codicon-sparkle brand-icon" />
          <span className="brand">Wem</span>
        </div>
        <span className={'connection-pill ' + daemon}>
          {daemon === 'connected' ? '本地模式' : '连接中'}
        </span>
      </header>

      <main className="landing">
        <section className="landing-hero">
          <span className="codicon codicon-sparkle hero-mark" />
          <h1>从一段对话开始</h1>
          <p>{folderName}</p>
          {folder && <code>{folder}</code>}
          <button className="new-session-button" onClick={onNew}>
            <span className="codicon codicon-add" />
            新会话
          </button>
        </section>

        <section className="session-list-section">
          <header>
            <span>当前目录的会话</span>
            <span className="session-count">{sessions.length}</span>
          </header>
          {sessions.length === 0 ? (
            <div className="session-empty">
              <span className="codicon codicon-history" />
              <span>还没有会话。创建一个开始工作。</span>
            </div>
          ) : (
            <div className="session-list">
              {sessions.map((session) => (
                <div className="session-card" key={session.id}>
                  <button className="session-card-main" onClick={() => onOpen(session.id)}>
                    <span className="session-card-title">{session.title || session.id}</span>
                    <span className="session-card-meta">
                      {session.message_count} 条消息 · {formatSessionTime(session.updated_at)}
                    </span>
                  </button>
                  <button
                    className="icon-button session-delete"
                    onClick={() => onDelete(session.id)}
                    title="删除会话"
                  >
                    <span className="codicon codicon-trash" />
                  </button>
                </div>
              ))}
            </div>
          )}
        </section>
      </main>

      <footer className="landing-footer">
        <span className="codicon codicon-folder" />
        <span>{folder ?? '未打开工作区'}</span>
      </footer>
    </div>
  )
}

function formatSessionTime(value: string): string {
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) return value
  const now = new Date()
  if (date.toDateString() === now.toDateString()) {
    return date.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' })
  }
  return date.toLocaleDateString('zh-CN', { month: '2-digit', day: '2-digit' })
}

/** 底栏百分比的悬停说明：上下文占用加 provider 缓存明细。 */
function usageTitle(usage: ChatUsage): string {
  const ratio = usage.max > 0 ? Math.round((usage.used / usage.max) * 100) : 0
  const lines = [`上下文 ${usage.used} / ${usage.max}（${ratio}%）`]
  const report = usage.report
  if (report) {
    lines.push(
      `输入 ${report.input} · 缓存命中 ${report.cached} · 新建缓存 ${report.cacheCreation} · 输出 ${report.output}`,
    )
  }
  return lines.join('\n')
}

/** 后台压缩的轻量标记：只在运行中/待应用时出现，空闲不占位。 */
function compactBadge(compact: CompactStatus): React.ReactElement | null {
  if (compact === 'idle') return null
  return (
    <span className={`compact-badge ${compact}`} title="后台摘要压缩状态">
      {compact === 'running' ? '压缩中' : '待应用'}
    </span>
  )
}

function EntryView({ entry }: { entry: Entry }): React.ReactElement {
  const [open, setOpen] = useState(false)
  if (entry.kind === 'user') {
    return (
      <article className="message user">
        <div className="entry-meta">
          <span>You</span>
        </div>
        <p>{entry.content}</p>
      </article>
    )
  }
  if (entry.kind === 'assistant') {
    return (
      <article className="message assistant">
        <header className="entry-meta">
          <span>Wem</span>
          {entry.thinking && (
            <button className="disclosure" onClick={() => setOpen(!open)}>
              <span className="codicon codicon-lightbulb" />
              {open ? '收起思考' : '思考过程'}
            </button>
          )}
        </header>
        {open && entry.thinking && <pre className="thinking">{entry.thinking}</pre>}
        <div className="markdown">
          <ReactMarkdown remarkPlugins={[remarkGfm]}>{entry.content}</ReactMarkdown>
        </div>
        {entry.content && <CopyButton text={entry.content} />}
      </article>
    )
  }
  if (entry.kind === 'tool') {
    const icon =
      entry.status === 'running'
        ? 'codicon-sync spin'
        : entry.status === 'error'
          ? 'codicon-error'
          : 'codicon-pass'
    return (
      <details className={`tool ${entry.status}`}>
        <summary>
          <span className={`codicon ${icon}`} />
          <span className="tool-name">{entry.name}</span>
          <span className="tool-args">{entry.argsSummary}</span>
          <span className="tool-state">
            {entry.status === 'running' ? '运行中' : entry.status === 'error' ? '失败' : '完成'}
          </span>
        </summary>
        {entry.result && <pre>{entry.result}</pre>}
      </details>
    )
  }
  if (entry.kind === 'notice') return <div className="notice">{entry.text}</div>
  if (entry.kind === 'boundary') {
    return (
      <div className="boundary" title={entry.detail}>
        <span className="boundary-line" />
        <span className="boundary-text">{entry.text}</span>
        <span className="boundary-line" />
      </div>
    )
  }
  return <div className="error">{entry.message}</div>
}

function CopyButton({ text }: { text: string }): React.ReactElement {
  const [copied, setCopied] = useState(false)
  async function copy(): Promise<void> {
    await navigator.clipboard.writeText(text).catch(() => {})
    setCopied(true)
    setTimeout(() => setCopied(false), 1200)
  }
  return (
    <button className="entry-action" onClick={() => void copy()} title="复制">
      <span className={`codicon ${copied ? 'codicon-pass' : 'codicon-copy'}`} />
      {copied ? '已复制' : '复制'}
    </button>
  )
}

function QuestionPanel({
  sessionId,
  questions,
  onResolved,
}: {
  sessionId: string
  questions: ChatState['pendingQuestions']
  onResolved(): void
}): React.ReactElement {
  const [selected, setSelected] = useState<number[][]>(() =>
    questions.map(() => [0]),
  )
  const [custom, setCustom] = useState<string[]>(() => questions.map(() => ''))
  const [error, setError] = useState<string | null>(null)

  async function submit(): Promise<void> {
    try {
      const answers: QuestionAnswer[] = questions.map((question, index) => ({
        id: question.id,
        selected: selected[index],
        custom: custom[index].trim() || undefined,
      }))
      await resolveQuestions(sessionId, answers)
      onResolved()
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    }
  }

  return (
    <section className="questions">
      {questions.map((question, questionIndex) => (
        <div key={question.id} className="question">
          <strong>{question.header}</strong>
          <p>{question.question}</p>
          {question.options.map((option, optionIndex) => {
            const checked = selected[questionIndex].includes(optionIndex)
            const toggle = (): void =>
              setSelected((current) => {
                const next = current.map((values) => [...values])
                if (question.multi_select) {
                  next[questionIndex] = valuesToggle(next[questionIndex], optionIndex)
                } else {
                  next[questionIndex] = [optionIndex]
                }
                return next
              })
            return (
              <label key={option.label}>
                <input
                  type={question.multi_select ? 'checkbox' : 'radio'}
                  checked={checked}
                  onChange={toggle}
                />
                <span>{option.label}</span>
              </label>
            )
          })}
          <label>
            <input
              type={question.multi_select ? 'checkbox' : 'radio'}
              checked={selected[questionIndex].includes(-1)}
              onChange={() =>
                setSelected((current) => {
                  const next = current.map((values) => [...values])
                  next[questionIndex] = question.multi_select
                    ? valuesToggle(next[questionIndex], -1)
                    : [-1]
                  return next
                })
              }
            />
            <span>其它…</span>
          </label>
          <input
            value={custom[questionIndex]}
            placeholder="其它…"
            onChange={(event) => {
              setCustom((current) => {
                const next = [...current]
                next[questionIndex] = event.target.value
                return next
              })
              if (!event.target.value.trim()) return
              setSelected((current) => {
                const next = current.map((values) => [...values])
                if (!next[questionIndex].includes(-1)) next[questionIndex].push(-1)
                return next
              })
            }}
          />
        </div>
      ))}
      {error && <div className="error">{error}</div>}
      <button className="primary" onClick={() => void submit()}>
        提交回答
      </button>
    </section>
  )
}

function valuesToggle(values: number[], value: number): number[] {
  return values.includes(value)
    ? values.filter((item) => item !== value)
    : [...values, value]
}
