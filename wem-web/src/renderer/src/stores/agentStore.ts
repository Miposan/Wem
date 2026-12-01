/**
 * agentStore — 文件夹对话（● tab）的会话状态
 *
 * 与全局助手（assistantStore）完全解耦：本店只管绑定文件夹的文件夹
 * 会话——多会话列表 / 切换 / 新建 / 删除；助手会话（folder NULL）
 * 不在本店视野内（列表过滤掉）。共享的纯领域内核在 chat-kit。
 *
 * 模型与思考档位是当前会话的设置（sessions.set_model 运行时覆盖）。
 */
import { create } from 'zustand'
import { wsClient } from '@/api/ws'
import { rememberEvent } from '@/api/resume'
import {
  createSession,
  destroySession,
  listSessionSummaries,
  subscribeAgent,
  subscribeSession,
  unsubscribeAgent,
  unsubscribeSession,
  sendMessage,
  sendSubAgentMessage,
  abortSession,
  cancelAgent,
  compactSession,
  listPermissions,
  resolvePermission,
  resolveQuestions,
  setSessionModel,
} from '@/api/agent'
import { useFolderStore } from '@/stores/folderStore'
import { useModelStore } from '@/stores/modelStore'
import {
  type SessionContext,
  type ThinkingLevel,
  applyEvent,
  emptyContext,
  nextId,
  entriesOf,
  resetEntrySeq,
  thinkingToRpc,
  errorToEvent,
  type Entry,
} from '@/stores/chat-kit'
import type { AgentErrorNotification, ApprovalDecision, SessionSummary } from '@/api/types'
import type { AgentStreamEvent } from '@/api/generated/AgentStreamEvent'
import type { AgentSnapshot } from '@/api/generated/AgentSnapshot'
import type { SessionSnapshot } from '@/api/generated/SessionSnapshot'
import type { RosterEntry } from '@/api/generated/RosterEntry'
import type { SessionMetadataNotification } from '@/api/generated/SessionMetadataNotification'
import { rpcNotifications } from '@/api/generated/rpcMethods'

/** folderStore 的目录（文件夹会话绑定文件夹；惰性读快照） */
function currentFolder(): string | undefined {
  return useFolderStore.getState().dir ?? undefined
}

type SetState = (partial: Partial<AgentStore>) => void

/** 按会话快照重建当前会话。切换会话、断线后补不上时都走这里 */
function showSession(
  set: SetState,
  id: string,
  snapshot: SessionSnapshot,
  fallbackModel: string,
) {
  set({
    ctx: { ...emptyContext(), sessionId: id, entries: entriesOf(snapshot.main_agent.history) },
    model: snapshot.main_agent.config.model || fallbackModel,
    agents: [snapshot.roster.main_agent, ...snapshot.roster.sub_agents],
    selectedAgent: 'main',
  })
}

/** 按一个成员的快照重建当前视图。选中成员、断线后补不上时都走这里 */
function showAgent(
  set: SetState,
  sessionId: string,
  agentId: string,
  snapshot: AgentSnapshot,
) {
  set({
    ctx: {
      ...emptyContext(),
      sessionId,
      entries: entriesOf(snapshot.history),
      pendingApproval: snapshot.pending_approval
        ? {
            approvalId: snapshot.pending_approval.approval_id,
            toolName: snapshot.pending_approval.tool_name,
            message: snapshot.pending_approval.message,
            suggestions: snapshot.pending_approval.suggestions,
          }
        : null,
      pendingQuestions: snapshot.pending_question?.questions ?? [],
    },
    selectedAgent: agentId,
  })
}

/** 离开一个会话视图：停掉 daemon 侧为这条连接转发的它的流（订阅归连接、不随视图
 *  释放）。选中成员不是主 agent 时它另有一条事件流，一并退 */
async function releaseSession(sessionId: string, selectedAgent: string): Promise<void> {
  if (selectedAgent !== 'main') await unsubscribeAgent(sessionId, selectedAgent).catch(() => {})
  await unsubscribeSession(sessionId).catch(() => {})
}

interface AgentStore {
  ctx: SessionContext
  /** 文件夹会话列表（当前过滤视图；不含助手会话） */
  sessions: SessionSummary[]
  model: string
  thinking: ThinkingLevel
  agents: RosterEntry[]
  selectedAgent: string

  /** 面板挂载入口：订阅事件 + 拉模型 + 恢复文件夹会话（幂等） */
  init(): Promise<void>
  /** 文件夹 tab 打开 / 切目录时幂等恢复：该文件夹最近会话或新建 */
  ensureFolder(): Promise<void>
  newSession(): Promise<void>
  refreshSessions(scope?: 'folder' | 'all'): Promise<void>
  openFolder(dir: string | null | undefined, opts?: { force?: boolean }): Promise<void>
  switchSession(id: string): Promise<void>
  selectAgent(id: string): Promise<void>
  /** 断线重连后重新订阅当前会话 */
  resubscribe(): Promise<void>
  destroySession(id: string): Promise<void>
  send(text: string): Promise<void>
  abort(): Promise<void>
  approve(decision: ApprovalDecision): Promise<void>
  answerQuestions(answers: import('@/api/types').QuestionAnswer[] | null): Promise<void>
  setModel(model: string): Promise<void>
  setThinking(level: ThinkingLevel): Promise<void>
  compact(): Promise<void>
  showPermissions(): Promise<void>
  toggleEntry(id: string): void
  clearEntries(): void
}

/** init 单例守卫：面板每次挂载都调 init()，重复订阅会让事件被处理 N 遍 */
let initialized = false

export const useAgentStore = create<AgentStore>((set, get) => ({
  ctx: emptyContext(),
  sessions: [],
  model: '',
  thinking: 'default',
  agents: [],
  selectedAgent: 'main',

  async init() {
    if (initialized) return
    initialized = true
    // rpc 在 WS 未 OPEN 时立即拒绝：先等建连（main.tsx 的 connect 不等待）
    await wsClient.connect().catch(() => {})
    // daemon 广播所有会话的事件：只认自己的 session_id（助手事件归 assistantStore）
    wsClient.onNotification(rpcNotifications.agent_event, (raw) => {
      const n = raw as AgentStreamEvent
      rememberEvent(n)
      const { ctx, selectedAgent } = get()
      if (n.session_id === ctx.sessionId && n.agent_id === selectedAgent) {
        set({ ctx: applyEvent(ctx, n.event) })
      }
    })
    wsClient.onNotification(rpcNotifications.session_metadata, (raw) => {
      const n = raw as SessionMetadataNotification
      if (n.session_id !== get().ctx.sessionId) return
      set({ agents: [n.roster.main_agent, ...n.roster.sub_agents] })
    })
    wsClient.onNotification(rpcNotifications.agent_error, (raw) => {
      const n = raw as AgentErrorNotification
      const { ctx } = get()
      if (n.session_id === ctx.sessionId) {
        set({ ctx: applyEvent(ctx, errorToEvent(n)) })
      }
    })
    // 事件订阅跟着旧连接销毁，连接层重连上了要重新订阅
    wsClient.onReconnect(() => {
      void get().resubscribe()
    })
    await useModelStore.getState().init()
    if (!get().model) set({ model: useModelStore.getState().defaultModel })
    await get().ensureFolder()
  },

  async ensureFolder() {
    if (get().ctx.sessionId) return
    const dir = currentFolder()
    if (!dir) return // 未打开文件夹：文件夹 tab 显示引导（FolderChatPanel 处理）
    const mine = await listSessionSummaries(dir).catch(() => [])
    const latest = mine.find((s) => s.folder === dir)
    if (latest) {
      await get().switchSession(latest.id)
    } else {
      // 没有会话就是一块空地：不替用户建，第一句话发出时才建（见 send）
      set({ ctx: emptyContext(), agents: [], selectedAgent: 'main' })
    }
  },

  async newSession() {
    // 只是界面上的一个空白对话：会话在第一句话发出时才建立（见 send）
    const { ctx, selectedAgent } = get()
    if (ctx.sessionId) void releaseSession(ctx.sessionId, selectedAgent)
    set({ ctx: emptyContext(), agents: [], selectedAgent: 'main' })
  },

  async refreshSessions(scope = 'folder') {
    const ws = scope === 'all' ? undefined : currentFolder()
    const all = await listSessionSummaries(ws).catch(() => get().sessions)
    // 助手会话（folder NULL）归 assistantStore 域，这里一律过滤
    set({ sessions: all.filter((s) => s.folder) })
  },

  async openFolder(dir, opts) {
    const prev = currentFolder()
    useFolderStore.getState().setDir(dir ?? null)
    if (!opts?.force && prev === dir) return
    const sessions = (await listSessionSummaries(dir ?? undefined).catch(() => [])).filter(
      (s) => s.folder,
    )
    set({ sessions })
    // 上下文重接管：最近一个会话；没有就留一块空地，不替用户建
    if (sessions.length > 0) {
      await get().switchSession(sessions[0].id)
    } else {
      const { ctx, selectedAgent } = get()
      if (ctx.sessionId) void releaseSession(ctx.sessionId, selectedAgent)
      set({ ctx: emptyContext(), agents: [], selectedAgent: 'main' })
    }
  },

  async switchSession(id) {
    const { ctx, selectedAgent } = get()
    // 切走就退订上一个；同一个会话重开（断线恢复、滞后重取）不动它的订阅
    if (ctx.sessionId && ctx.sessionId !== id) void releaseSession(ctx.sessionId, selectedAgent)
    showSession(set, id, await subscribeSession(id), get().model)
  },

  async selectAgent(agentId) {
    const { ctx, selectedAgent } = get()
    if (!ctx.sessionId || agentId === selectedAgent) return
    // 上一个选中成员的事件流不再看：退掉，别让它挂到连接关闭
    if (selectedAgent !== 'main') void unsubscribeAgent(ctx.sessionId, selectedAgent).catch(() => {})
    showAgent(set, ctx.sessionId, agentId, await subscribeAgent(ctx.sessionId, agentId))
  },

  async resubscribe() {
    const { ctx, selectedAgent } = get()
    if (!ctx.sessionId) return
    // 订阅时已经带上了「看到第几条了」。续传上了，补发的事件自己会把界面接上；
    // 没续传上，快照才是全部现状，按它重建
    if (selectedAgent === 'main') {
      const snapshot = await subscribeSession(ctx.sessionId)
      if (snapshot.main_agent.resumed_from == null) {
        showSession(set, ctx.sessionId, snapshot, get().model)
      }
    } else {
      const snapshot = await subscribeAgent(ctx.sessionId, selectedAgent)
      if (snapshot.resumed_from == null) showAgent(set, ctx.sessionId, selectedAgent, snapshot)
    }
  },

  async destroySession(id) {
    await destroySession(id).catch(() => {})
    const { ctx, sessions, selectedAgent } = get()
    const rest = sessions.filter((s) => s.id !== id)
    set({ sessions: rest })
    // 删的是当前会话：回到「最近一条或空」
    if (ctx.sessionId === id) {
      void releaseSession(id, selectedAgent)
      if (rest.length > 0) await get().switchSession(rest[0].id)
      else set({ ctx: emptyContext(), agents: [], selectedAgent: 'main' })
    }
  },

  async send(text) {
    const trimmed = text.trim()
    if (get().ctx.streaming || !trimmed) return
    // 空白对话：第一句话在这里把会话建出来，之前它只是界面上的一块空地
    if (!get().ctx.sessionId) {
      const folder = currentFolder()
      if (!folder) return
      try {
        const { sessionId } = await createSession({
          folder,
          model: get().model || undefined,
          thinking: thinkingToRpc(get().thinking) ?? undefined,
        })
        // 先订阅再发：daemon 的事件只投给订阅过的连接
        await subscribeSession(sessionId)
        resetEntrySeq()
        set({ ctx: { ...emptyContext(), sessionId } })
        await get().refreshSessions()
      } catch (e) {
        console.error('[agent] create session', e)
        return
      }
    }
    const ctx = get().ctx
    if (!ctx.sessionId) return
    const user: Entry = { kind: 'user', id: nextId('u'), content: trimmed }
    set({
      ctx: { ...ctx, entries: [...ctx.entries, user], streaming: true, activity: '思考中…' },
    })
    try {
      if (get().selectedAgent === 'main') {
        await sendMessage(ctx.sessionId, trimmed)
      } else {
        await sendSubAgentMessage(ctx.sessionId, get().selectedAgent, trimmed)
      }
    } catch (e) {
      console.error('[agent] send', e)
      const cur = get().ctx
      set({
        ctx: {
          ...cur,
          streaming: false,
          activity: null,
          entries: [...cur.entries, { kind: 'error', id: nextId('e'), message: String(e) }],
        },
      })
    }
  },

  async abort() {
    const { ctx } = get()
    if (!ctx.sessionId) return
    if (get().selectedAgent === 'main') {
      await abortSession(ctx.sessionId).catch(() => {})
    } else {
      await cancelAgent(ctx.sessionId, get().selectedAgent).catch(() => {})
    }
    const cur = get().ctx
    // ZCode 式中止状态行（只在跑动中止时插；空闲点击不留痕）
    set({
      ctx: {
        ...cur,
        streaming: false,
        activity: null,
        thinkingStartedAt: null,
        entries: cur.streaming
          ? [...cur.entries, { kind: 'notice', id: nextId('n'), text: '已停止' }]
          : cur.entries,
      },
    })
  },

  async answerQuestions(answers) {
    const { ctx } = get()
    if (!ctx.sessionId) return
    const questions = ctx.pendingQuestions
    set({ ctx: { ...ctx, pendingQuestions: [] } })
    try {
      await resolveQuestions(ctx.sessionId, answers)
    } catch (e) {
      console.error('[agent] answer questions', e)
      const current = get().ctx
      set({ ctx: { ...current, pendingQuestions: questions } })
    }
  },

  async approve(decision) {
    const { ctx } = get()
    if (!ctx.sessionId || !ctx.pendingApproval) return
    const approvalId = ctx.pendingApproval.approvalId
    set({ ctx: { ...get().ctx, pendingApproval: null } })
    await resolvePermission(ctx.sessionId, approvalId, decision).catch((e) =>
      console.error('[agent] resolvePermission', e),
    )
  },

  async setModel(model) {
    set({ model })
    const { ctx } = get()
    if (ctx.sessionId) {
      await setSessionModel(ctx.sessionId, { model }).catch((e) =>
        console.error('[agent] set model', e),
      )
    }
  },

  async setThinking(level) {
    set({ thinking: level })
    const { ctx } = get()
    if (ctx.sessionId) {
      await setSessionModel(ctx.sessionId, { thinking: thinkingToRpc(level) }).catch((e) =>
        console.error('[agent] set thinking', e),
      )
    }
  },

  async compact() {
    const { ctx } = get()
    if (!ctx.sessionId) return
    try {
      await compactSession(ctx.sessionId)
      set({ ctx: { ...get().ctx, lastNotice: '✓ 上下文已压缩' } })
    } catch (e) {
      set({ ctx: { ...get().ctx, lastNotice: `compact 失败: ${e}` } })
    }
  },

  async showPermissions() {
    const { ctx } = get()
    if (!ctx.sessionId) return
    try {
      const rules = await listPermissions(ctx.sessionId)
      const text = rules.length
        ? rules
            .map((r) => `${r.behavior} ${r.source} ${r.value.tool_name}${r.value.rule_content ? `(${r.value.rule_content})` : ''}`)
            .join('\n')
        : '（无 deny/ask 规则 — bypass 默认放行 + 危险路径拦截）'
      set({ ctx: { ...get().ctx, lastNotice: `Permission rules:\n${text}` } })
    } catch (e) {
      set({ ctx: { ...get().ctx, lastNotice: `permissions 失败: ${e}` } })
    }
  },

  toggleEntry(id) {
    const ctx = get().ctx
    set({
      ctx: {
        ...ctx,
        entries: ctx.entries.map((e) => {
          if (e.id !== id) return e
          if (e.kind === 'assistant' && e.thinking) return { ...e, thinkingOpen: !e.thinkingOpen }
          if (e.kind === 'tool') return { ...e, open: !e.open }
          return e
        }),
      },
    })
  },

  clearEntries() {
    set({ ctx: { ...get().ctx, entries: [] } })
  },
}))
