/**
 * chat-kit — 对话领域纯函数与类型（助手 / 文件夹对话共享内核）
 *
 * 助手会话与文件夹会话在 store 层完全解耦（各自生命周期、互不引用），
 * 但渲染单元与事件语义是同一套：条目模型、事件归约（applyEvent）、
 * 历史重建（rebuildEntries）全部收在这里——零 zustand、零 API 依赖，
 * 两个 store + ChatView 共用，改一处两端同步。
 */

import type {
  AgentErrorNotification,
  AgentEvent,
  ContentBlock,
  MessageRole,
  UserQuestion,
} from '@/api/types'
import type { Message as ProtocolMessage } from '@/api/generated/Message'
import type { AgentHistoryPage } from '@/api/generated/AgentHistoryPage'

// ─── 条目模型（渲染单元；稳定 id 作 React key） ─────────────────

export type Entry =
  | { kind: 'user'; id: string; content: string }
  | { kind: 'assistant'; id: string; content: string; thinking?: string; thinkingOpen?: boolean; thinkingMs?: number }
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
  approvalId: string
  toolName: string
  message: string
  suggestions: unknown[]
}

/** 单个对话上下文的完整状态（一个会话一份；助手/文件夹各持一份） */
export interface SessionContext {
  sessionId: string | null
  entries: Entry[]
  streaming: boolean
  pendingApproval: PendingApproval | null
  pendingQuestions: UserQuestion[]
  /** 系统提示条（后台任务通知、/compact 结果等；最新一条即可，不进消息流） */
  lastNotice: string | null
  /** 进行时状态行文案（「正在执行 shell_exec…」；null = 空闲） */
  activity: string | null
  /** 上下文用量（每次模型调用后 Usage 事件刷新；null = 尚无数据） */
  usage: { used: number; max: number } | null
  /** 思考开始时刻（内部计时；结算进 thinkingMs 后清空。null = 不在思考） */
  thinkingStartedAt: number | null
}

export function emptyContext(): SessionContext {
  return {
    sessionId: null,
    entries: [],
    streaming: false,
    pendingApproval: null,
    pendingQuestions: [],
    lastNotice: null,
    activity: null,
    usage: null,
    thinkingStartedAt: null,
  }
}

// ─── 思考档位（会话级单旋钮；协议映射在后端 RequestOptions::from_thinking） ───

/** 'default' = 跟随端点配置（不发覆盖） */
export type ThinkingLevel = 'default' | 'off' | 'low' | 'medium' | 'high'

export const THINKING_OPTIONS: Array<{ value: ThinkingLevel; label: string }> = [
  { value: 'default', label: '默认' },
  { value: 'off', label: '关闭' },
  { value: 'low', label: '低' },
  { value: 'medium', label: '中' },
  { value: 'high', label: '高' },
]

/** 档位 → RPC thinking 字段（'default' → null = 恢复端点默认） */
export function thinkingToRpc(t: ThinkingLevel): string | null {
  return t === 'default' ? null : t
}

// ─── 条目 id 与工具参数摘要 ────────────────────────────────────

/** 条目 id 发生器（会话切换重置；同流内单调） */
let entrySeq = 0
export function nextId(prefix: string): string {
  entrySeq += 1
  return `${prefix}-${entrySeq}`
}
export function resetEntrySeq(): void {
  entrySeq = 0
}

export function protocolMessagesToSessionMessages(
  messages: ProtocolMessage[],
): RebuildMessage[] {
  return messages.map((message) => ({
    role:
      message.kind === 'assistant'
        ? 'assistant'
        : message.sender === 'system'
          ? 'system'
          : 'user',
    content: message.content,
  }))
}

export interface RebuildMessage {
  role: MessageRole
  content: ContentBlock[]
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

/** 一页历史里显示出来的消息，重建成界面上的条目。从快照重建会话时用 */
export function entriesOf(history: AgentHistoryPage): Entry[] {
  resetEntrySeq()
  return rebuildEntries(
    protocolMessagesToSessionMessages(
      history.entries.flatMap((entry) => (entry.type === 'message' ? [entry.message] : [])),
    ),
  )
}

// ─── 历史重建（会话恢复） ──────────────────────────────────────

/** 历史消息 → 渲染条目（工具配对回填；摘要消息落 notice） */
export function rebuildEntries(messages: RebuildMessage[]): Entry[] {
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
            const result = block.content
              .map((sub) => {
                if (sub.type === 'text') return sub.text
                if (sub.type === 'image') return `[image] ${sub.path}`
                return ''
              })
              .filter(Boolean)
              .join('\n')
            e.result = block.artifact
              ? [result, `[full output saved to: ${block.artifact.path} (${block.artifact.original_bytes} bytes)]`]
                  .filter(Boolean)
                  .join('\n')
              : result
          }
        }
      }
    }
  }
  return entries
}

// ─── 事件归约（纯函数：ctx + event → 新 ctx） ───────────────────

/** 思考结算：最后一条 assistant 带思考且未计时 → 写入思考时长 */
function settleThinking(
  entries: Entry[],
  startedAt: number | null,
): { entries: Entry[]; thinkingMs: number | null } {
  const last = entries[entries.length - 1]
  if (startedAt !== null && last?.kind === 'assistant' && last.thinking && last.thinkingMs === undefined) {
    const ms = Date.now() - startedAt
    return { entries: [...entries.slice(0, -1), { ...last, thinkingMs: ms }], thinkingMs: ms }
  }
  return { entries, thinkingMs: null }
}

export function applyEvent(ctx: SessionContext, ev: AgentEvent): SessionContext {
  switch (ev.type) {
    case 'text_delta': {
      const last = ctx.entries[ctx.entries.length - 1]
      // 思考结束转正文：顺手把思考时长结算进条目
      const settled = settleThinking(ctx.entries, ctx.thinkingStartedAt)
      const thinkingMs = settled.thinkingMs
      if (last?.kind === 'assistant') {
        return {
          ...ctx,
          activity: null,
          thinkingStartedAt: null,
          entries: [
            ...ctx.entries.slice(0, -1),
            { ...last, content: last.content + ev.text, ...(thinkingMs !== null ? { thinkingMs } : {}) },
          ],
        }
      }
      return {
        ...ctx,
        activity: null,
        thinkingStartedAt: null,
        entries: [...ctx.entries, { kind: 'assistant', id: nextId('a'), content: ev.text }],
      }
    }
    case 'thinking_delta': {
      const last = ctx.entries[ctx.entries.length - 1]
      const startedAt = ctx.thinkingStartedAt ?? Date.now()
      if (last?.kind === 'assistant') {
        return {
          ...ctx,
          activity: '思考中…',
          thinkingStartedAt: startedAt,
          entries: [...ctx.entries.slice(0, -1), { ...last, thinking: (last.thinking ?? '') + ev.text }],
        }
      }
      return {
        ...ctx,
        activity: '思考中…',
        thinkingStartedAt: startedAt,
        entries: [...ctx.entries, { kind: 'assistant', id: nextId('a'), content: '', thinking: ev.text }],
      }
    }
    case 'tool_call_begin': {
      const settled = settleThinking(ctx.entries, ctx.thinkingStartedAt)
      return {
        ...ctx,
        activity: `正在执行 ${ev.name}…`,
        thinkingStartedAt: null,
        entries: [
          ...settled.entries,
          { kind: 'tool', id: ev.id, name: ev.name, argsSummary: formatArgs(ev.args), status: 'running' as const },
        ],
      }
    }
    case 'tool_call_end':
      return {
        ...ctx,
        entries: ctx.entries.map((e) =>
          e.kind === 'tool' && e.id === ev.id
            ? {
                ...e,
                status: ev.result_summary.startsWith('Error:') ? ('error' as const) : ('done' as const),
                result: ev.result_summary,
              }
            : e,
        ),
      }
    case 'permission_required':
      return {
        ...ctx,
        pendingApproval: {
          approvalId: ev.approval_id,
          toolName: ev.tool_name,
          message: ev.message,
          suggestions: ev.suggestions,
        },
      }
    case 'user_question_required':
      return { ...ctx, pendingQuestions: ev.questions }
    case 'system_notice':
      return { ...ctx, lastNotice: `ℹ ${ev.text}` }
    case 'usage':
      return { ...ctx, usage: { used: ev.context_used, max: ev.context_max } }
    case 'loop_end':
      return ctx
    case 'run_settled':
      return {
        ...ctx,
        streaming: false,
        activity: null,
        thinkingStartedAt: null,
        pendingApproval: null,
        pendingQuestions: [],
      }
    case 'error':
      return {
        ...ctx,
        streaming: false,
        activity: null,
        thinkingStartedAt: null,
        entries: [...ctx.entries, { kind: 'error', id: nextId('e'), message: ev.message }],
      }
    default:
      // step_progress / phase_changed：暂不展示
      return ctx
  }
}

// ─── 通知体判别（两个 store 的订阅入口共用） ───────────────────

export type { AgentErrorNotification }

/** agent.error 通知 → 归约事件（send 的 rpc 已返回 ok、turn 启动失败的异步通知） */
export function errorToEvent(n: AgentErrorNotification): AgentEvent {
  return { type: 'error', message: n.error }
}
