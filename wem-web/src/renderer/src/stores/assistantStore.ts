/**
 * assistantStore — 全局助手（✦ tab）的独立会话流程
 *
 * 与文件夹对话（agentStore）完全解耦：不共享会话生命周期，只共享
 * chat-kit 的纯领域内核。产品语义：助手是一条连续的长会话——
 * 打开即恢复最近一条全局会话（folder NULL），没有则新建；
 * 不提供切换 / 新建 / 删除（清空用 /clear，重建即删档重聊）。
 *
 * 模型与思考档位是本会话自己的设置（sessions.set_model 运行时覆盖，
 * daemon 重启后回到创建时的快照值——与文件夹会话同语义）。
 */
import { create } from 'zustand'
import { wsClient } from '@/api/ws'
import { rememberEvent } from '@/api/resume'
import {
  createSession,
  subscribeSession,
  listSessionSummaries,
  sendMessage,
  abortSession,
  compactSession,
  listPermissions,
  resolvePermission,
  resolveQuestions,
  setSessionModel,
} from '@/api/agent'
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
import type { AgentErrorNotification } from '@/api/types'
import type { AgentStreamEvent } from '@/api/generated/AgentStreamEvent'
import type { SessionSnapshot } from '@/api/generated/SessionSnapshot'
import { rpcNotifications } from '@/api/generated/rpcMethods'
import type { ApprovalDecision } from '@/api/types'

type SetState = (partial: Partial<AssistantStore>) => void

/** 按会话快照重建当前会话。打开时、断线后补不上时都走这里 */
function showSession(set: SetState, id: string, snapshot: SessionSnapshot) {
  set({
    ctx: { ...emptyContext(), sessionId: id, entries: entriesOf(snapshot.main_agent.history) },
  })
}

interface AssistantStore {
  ctx: SessionContext
  model: string
  thinking: ThinkingLevel
  /** 面板挂载入口：订阅事件 + 拉模型 + 恢复会话（幂等） */
  init(): Promise<void>
  /** 恢复单会话：最近全局会话或新建（幂等；外部入口只管开 tab） */
  resume(): Promise<void>
  /** 断线重连后重新订阅当前会话 */
  resubscribe(): Promise<void>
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

export const useAssistantStore = create<AssistantStore>((set, get) => ({
  ctx: emptyContext(),
  model: '',
  thinking: 'default',

  async init() {
    if (initialized) return
    initialized = true
    // rpc 在 WS 未 OPEN 时立即拒绝：先等建连（main.tsx 的 connect 不等待）
    await wsClient.connect().catch(() => {})
    // daemon 广播所有会话的事件：只认自己的 session_id
    wsClient.onNotification(rpcNotifications.agent_event, (raw) => {
      const n = raw as AgentStreamEvent
      rememberEvent(n)
      const { ctx } = get()
      if (n.session_id === ctx.sessionId && n.agent_id === 'main') {
        set({ ctx: applyEvent(ctx, n.event) })
      }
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
    await get().resume()
  },

  async resume() {
    if (get().ctx.sessionId) return
    const all = await listSessionSummaries().catch(() => [])
    const latest = all.find((s) => !s.folder)
    if (latest) {
      showSession(set, latest.id, await subscribeSession(latest.id))
    } else {
      // 空白对话：会话在第一句话发出时才建立（见 send）
      resetEntrySeq()
      set({ ctx: emptyContext() })
    }
  },

  async resubscribe() {
    const { ctx } = get()
    if (!ctx.sessionId) return
    // 续传上了就不动，等补发的事件；没续传上才按快照重建
    const snapshot = await subscribeSession(ctx.sessionId)
    if (snapshot.main_agent.resumed_from == null) showSession(set, ctx.sessionId, snapshot)
  },

  async send(text) {
    const trimmed = text.trim()
    if (get().ctx.streaming || !trimmed) return
    // 空白对话：第一句话在这里把会话建出来
    if (!get().ctx.sessionId) {
      const { thinking } = get()
      try {
        const { sessionId } = await createSession({
          global: true,
          model: get().model || undefined,
          thinking: thinkingToRpc(thinking) ?? undefined,
        })
        await subscribeSession(sessionId)
        resetEntrySeq()
        set({ ctx: { ...emptyContext(), sessionId } })
      } catch (e) {
        console.error('[assistant] create session', e)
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
      await sendMessage(ctx.sessionId, trimmed)
    } catch (e) {
      console.error('[assistant] send', e)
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
    await abortSession(ctx.sessionId).catch(() => {})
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
      console.error('[assistant] answer questions', e)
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
      console.error('[assistant] resolvePermission', e),
    )
  },

  async setModel(model) {
    set({ model })
    const { ctx } = get()
    if (ctx.sessionId) {
      await setSessionModel(ctx.sessionId, { model }).catch((e) =>
        console.error('[assistant] set model', e),
      )
    }
  },

  async setThinking(level) {
    set({ thinking: level })
    const { ctx } = get()
    if (ctx.sessionId) {
      await setSessionModel(ctx.sessionId, { thinking: thinkingToRpc(level) }).catch((e) =>
        console.error('[assistant] set thinking', e),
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
