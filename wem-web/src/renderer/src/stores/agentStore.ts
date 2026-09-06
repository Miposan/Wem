/**
 * agentStore — Agent 会话状态（会话列表 / 消息流 / 审批 / 模型）
 *
 * 从 AgentPanel 组件内抽取（原状态全局部在组件，面板卸载即丢）：
 * - zustand 全局单例，面板卸载/切 tab 状态不丢
 * - agent.event 统一在此消费（常驻订阅；send 不再重复订阅——修复 W1 断链的
 *   根因之一就是两处订阅与直连 rpc 混用）
 * - 条目带稳定 id（修复 key={index} 在流式更新下折叠状态错乱）
 */
import { create } from 'zustand'
import { wsClient } from '@/api/ws'
import {
  createSession,
  destroySession,
  listSessionSummaries,
  getSession,
  listModels,
  setSessionModel,
  sendMessage,
  abortSession,
  compactSession,
  listPermissions,
  resolvePermission,
} from '@/api/agent'
import { useProjectStore } from '@/stores/projectStore'
import type {
  AgentErrorNotification,
  AgentEvent,
  AgentEventNotification,
  ApprovalDecision,
  SessionSummary,
  SessionMessage,
} from '@/api/types'

// ─── 条目模型（渲染单元；稳定 id 作 React key） ─────────────────

export type Entry =
  | { kind: 'user'; id: string; content: string }
  | { kind: 'assistant'; id: string; content: string; thinking?: string; thinkingOpen?: boolean }
  | {
      kind: 'tool'
      id: string
      name: string
      argsSummary: string
      status: 'running' | 'done' | 'error'
      result?: string
      open?: boolean
    }
  | { kind: 'notice'; id: string; text: string }
  | { kind: 'error'; id: string; message: string }

export interface PendingApproval {
  toolName: string
  message: string
  suggestions: unknown[]
}

/** 条目 id 发生器（会话切换重置；同流内单调）
 *  seq 是 store 外的独立计数器——模块级变量随单例 store 生命周期，无需持久 */
let entrySeq = 0
function nextId(prefix: string): string {
  entrySeq += 1
  return `${prefix}-${entrySeq}`
}

/** init 单例守卫：AgentPanel 每次挂载都会调 store.init()，事件订阅与
 *  初始会话选择只能做一次——重复订阅会让每个事件被处理 N 遍 */
let initialized = false

function formatArgs(args: unknown): string {
  if (args && typeof args === 'object' && !Array.isArray(args)) {
    return Object.entries(args as Record<string, unknown>)
      .map(([k, v]) => `${k}: ${typeof v === 'string' ? v : JSON.stringify(v)}`)
      .join(', ')
      .slice(0, 100)
  }
  return ''
}

/** 历史消息 → 渲染条目（工具配对回填；摘要消息落 notice） */
function rebuildEntries(messages: SessionMessage[]): Entry[] {
  const entries: Entry[] = []
  const toolIndex = new Map<string, number>()
  for (const msg of messages) {
    for (const block of msg.content) {
      if (block.type === 'text') {
        if (!block.text) continue
        if (msg.role === 'user') {
          if (block.text.startsWith('[Summary of earlier conversation')) {
            entries.push({ kind: 'notice', id: nextId('n'), text: '␡ ' + block.text })
          } else {
            entries.push({ kind: 'user', id: nextId('u'), content: block.text })
          }
        } else if (msg.role === 'assistant') {
          entries.push({ kind: 'assistant', id: nextId('a'), content: block.text })
        }
      } else if (block.type === 'tool_use') {
        const id = nextId('t')
        toolIndex.set(block.id, entries.length)
        entries.push({
          kind: 'tool',
          id,
          name: block.name,
          argsSummary: formatArgs(block.input),
          status: 'running',
        })
      } else if (block.type === 'tool_result') {
        const idx = toolIndex.get(block.tool_use_id)
        if (idx !== undefined) {
          const e = entries[idx]
          if (e.kind === 'tool') {
            e.status = block.is_error ? 'error' : 'done'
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

// ─── Store ─────────────────────────────────────────────────────

interface AgentStore {
  sessions: SessionSummary[]
  sessionId: string | null
  entries: Entry[]
  streaming: boolean
  pendingApproval: PendingApproval | null
  models: string[]
  currentModel: string
  /** 系统提示条（后台任务通知、/compact 结果、权限规则等；最新一条即可，
   *  不进消息流——流式回复进行中插条目会把回复切成两段） */
  lastNotice: string | null

  init(): Promise<void>
  newSession(workingDir?: string | null): Promise<void>
  openGlobalSession(): Promise<void>
  openProjectSession(): Promise<void>
  refreshSessions(scope?: 'project' | 'all'): Promise<void>
  switchProject(dir: string | null | undefined, opts?: { force?: boolean }): Promise<void>
  switchSession(id: string): Promise<void>
  destroySession(id: string): Promise<void>
  send(text: string): Promise<void>
  abort(): Promise<void>
  approve(decision: ApprovalDecision): Promise<void>
  setModel(model: string): Promise<void>
  compact(): Promise<void>
  showPermissions(): Promise<void>
  toggleEntry(id: string): void
  clearEntries(): void
}

export const useAgentStore = create<AgentStore>((set, get) => ({
  sessions: [],
  sessionId: null,
  entries: [],
  streaming: false,
  pendingApproval: null,
  models: [],
  currentModel: '',
  lastNotice: null,

  async init() {
    if (initialized) return
    initialized = true
    wsClient.onNotification('agent.event', (raw) => {
      const n = raw as AgentEventNotification
      // daemon 广播所有会话的事件，只处理当前观察的会话
      if (n.session_id !== get().sessionId) return
      handleAgentEvent(n.event, set, get)
    })
    // agent.error：send 的 rpc 已返回 ok、turn 启动失败的异步通知
    // （busy/重复请求等）——不消费会永久停在 streaming 态
    wsClient.onNotification('agent.error', (raw) => {
      const n = raw as AgentErrorNotification
      if (n.session_id !== get().sessionId) return
      handleAgentEvent({ type: 'error', message: n.error }, set, get)
    })
    const models = await listModels().catch(() => [])
    set({ models, currentModel: models[0] ?? '' })
    await get().switchProject(projectDir(), { force: true })
  },

  /** 新建会话。workingDir 缺省 = 当前项目；null = 全局（不绑项目） */
  async newSession(workingDir?: string | null) {
    const { sessionId } = await createSession({
      workingDir: workingDir === undefined ? projectDir() : workingDir ?? undefined,
      model: get().currentModel || undefined,
    })
    entrySeq = 0
    set({ sessionId, entries: [], streaming: false, pendingApproval: null })
    await get().refreshSessions()
  },

  /** 打开全局对话（ActivityBar 的 AI 入口）：恢复最近的全局会话
   *  （workspace 为空 = 不绑项目），没有则新建 */
  async openGlobalSession() {
    const all = await listSessionSummaries().catch(() => [])
    const global = all.find((s) => !s.workspace)
    if (global) {
      await get().switchSession(global.id)
    } else {
      await get().newSession(null)
    }
  },

  /** 打开项目对话（文件面板的入口）：恢复该项目最近的会话，没有则
   *  新建。与全局入口对称——两个入口共用对话 tab，各自确保内容正确 */
  async openProjectSession() {
    const dir = projectDir()
    const mine = await listSessionSummaries(dir).catch(() => [])
    const latest = mine.find((s) => s.workspace === dir)
    if (latest) {
      await get().switchSession(latest.id)
    } else {
      await get().newSession()
    }
  },

  /** 重拉会话列表（scope：project = 当前项目过滤；all = 全部；dir 空 = 全部） */
  async refreshSessions(scope: 'project' | 'all' = 'project') {
    const ws = scope === 'all' ? undefined : projectDir()
    const sessions = await listSessionSummaries(ws).catch(() => get().sessions)
    set({ sessions })
  },

  /**
   * 切换项目（目录）：setDir + 按新目录过滤会话 + 接续该项目最近会话
   * （无则新建绑定新目录）。force 用于 init（目录未变也要走一遍恢复）。
   */
  async switchProject(dir: string | null | undefined, opts?: { force?: boolean }) {
    const prev = projectDir()
    useProjectStore.getState().setDir(dir ?? null)
    if (!opts?.force && prev === dir) return
    const sessions = await listSessionSummaries(dir ?? undefined).catch(() => [])
    set({ sessions })
    if (sessions.length > 0) {
      await get().switchSession(sessions[0].id)
    } else {
      await get().newSession()
    }
  },

  async switchSession(id) {
    const { messages } = await getSession(id)
    entrySeq = 0
    set({
      sessionId: id,
      entries: rebuildEntries(messages),
      streaming: false,
      pendingApproval: null,
    })
  },

  async destroySession(id) {
    await destroySession(id).catch(() => {})
    const sessions = get().sessions.filter((s) => s.id !== id)
    set({ sessions })
    // 删的是当前会话：切到列表第一个（无则新建）
    if (get().sessionId === id) {
      if (sessions.length > 0) {
        await get().switchSession(sessions[0].id)
      } else {
        await get().newSession()
      }
    }
  },

  async send(text) {
    const { sessionId, streaming } = get()
    if (!sessionId || streaming || !text.trim()) return
    set((s) => ({
      entries: [...s.entries, { kind: 'user', id: nextId('u'), content: text.trim() }],
      streaming: true,
    }))
    try {
      await sendMessage(sessionId, text.trim())
    } catch (e) {
      console.error('[agent] send', e)
      set({ streaming: false })
      set((s) => ({ entries: [...s.entries, { kind: 'error', id: nextId('e'), message: String(e) }] }))
    }
  },

  async abort() {
    const { sessionId } = get()
    if (!sessionId) return
    await abortSession(sessionId).catch(() => {})
    set({ streaming: false })
  },

  async approve(decision) {
    const { sessionId, pendingApproval } = get()
    if (!sessionId || !pendingApproval) return
    set({ pendingApproval: null })
    await resolvePermission(sessionId, decision).catch((e) =>
      console.error('[agent] resolvePermission', e),
    )
  },

  async setModel(model) {
    set({ currentModel: model })
    const { sessionId } = get()
    if (sessionId) {
      await setSessionModel(sessionId, model).catch((e) => console.error('[agent] set model', e))
    }
  },

  async compact() {
    const { sessionId } = get()
    if (!sessionId) return
    try {
      await compactSession(sessionId)
      set({ lastNotice: '✓ 上下文已压缩' })
    } catch (e) {
      set({ lastNotice: `compact 失败: ${e}` })
    }
  },

  async showPermissions() {
    const { sessionId } = get()
    if (!sessionId) return
    try {
      const rules = await listPermissions(sessionId)
      const text = rules.length
        ? rules
            .map((r) => `${r.behavior} ${r.source} ${r.value.tool_name}${r.value.rule_content ? `(${r.value.rule_content})` : ''}`)
            .join('\n')
        : '（无 deny/ask 规则 — bypass 默认放行 + 危险路径拦截）'
      set({ lastNotice: `Permission rules:\n${text}` })
    } catch (e) {
      set({ lastNotice: `permissions 失败: ${e}` })
    }
  },

  toggleEntry(id) {
    set((s) => ({
      entries: s.entries.map((e) => {
        if (e.id !== id) return e
        if (e.kind === 'assistant' && e.thinking) return { ...e, thinkingOpen: !e.thinkingOpen }
        if (e.kind === 'tool') return { ...e, open: !e.open }
        return e
      }),
    }))
  },

  clearEntries() {
    set({ entries: [] })
  },
}))

/** projectStore 的目录（新建会话时绑定工作空间；惰性读快照） */
function projectDir(): string | undefined {
  return useProjectStore.getState().dir ?? undefined
}

// ─── 事件消费（常驻订阅的唯一分发点）─────────────────────────

type SetFn = (partial: Partial<AgentStore> | ((s: AgentStore) => Partial<AgentStore>)) => void
type GetFn = () => AgentStore

function handleAgentEvent(ev: AgentEvent, set: SetFn, get: GetFn) {
  switch (ev.type) {
    case 'text_delta':
      set((s) => {
        const last = s.entries[s.entries.length - 1]
        if (last?.kind === 'assistant') {
          return { entries: [...s.entries.slice(0, -1), { ...last, content: last.content + ev.text }] }
        }
        return { entries: [...s.entries, { kind: 'assistant', id: nextId('a'), content: ev.text }] }
      })
      break
    case 'thinking':
      set((s) => {
        const last = s.entries[s.entries.length - 1]
        if (last?.kind === 'assistant') {
          return { entries: [...s.entries.slice(0, -1), { ...last, thinking: (last.thinking ?? '') + ev.text }] }
        }
        return { entries: [...s.entries, { kind: 'assistant', id: nextId('a'), content: '', thinking: ev.text }] }
      })
      break
    case 'tool_call_begin':
      set((s) => ({
        entries: [
          ...s.entries,
          { kind: 'tool', id: ev.id, name: ev.name, argsSummary: formatArgs(ev.args), status: 'running' as const },
        ],
      }))
      break
    case 'tool_call_end':
      set((s) => ({
        entries: s.entries.map((e) =>
          e.kind === 'tool' && e.id === ev.id
            ? {
                ...e,
                status: ev.result_summary.startsWith('Error:') ? ('error' as const) : ('done' as const),
                result: ev.result_summary,
              }
            : e,
        ),
      }))
      break
    case 'permission_required':
      set({
        pendingApproval: {
          toolName: ev.tool_name,
          message: ev.message,
          suggestions: ev.suggestions,
        },
      })
      break
    case 'system_notice':
      // 后台任务完成等提示：走提示条而非消息流（见 lastNotice 字段注释）
      set({ lastNotice: `ℹ ${ev.text}` })
      break
    case 'turn_end':
      break // turn 边界（hook 用；UI 无动作）
    case 'run_settled':
      set({ streaming: false })
      break
    case 'error':
      set((s) => ({
        streaming: false,
        entries: [...s.entries, { kind: 'error', id: nextId('e'), message: ev.message }],
      }))
      break
    default:
      // usage / step_progress / phase_changed：暂不展示（W4 未选）
      void get
      break
  }
}
