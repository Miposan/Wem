import type { ChatState, ChatUsage, Entry } from './types'
import type { AgentEvent } from './generated/AgentEvent'
import type { AgentHistoryEntry } from './generated/AgentHistoryEntry'
import type { AgentUsageSnapshot } from './generated/AgentUsageSnapshot'
import type { Message as ProtocolMessage } from './generated/Message'

let entrySequence = 0

function nextId(prefix: string): string {
  entrySequence += 1
  return `${prefix}-${entrySequence}`
}

export function resetChatIds(): void {
  entrySequence = 0
}

export function emptyChatState(sessionId: string | null = null): ChatState {
  return {
    sessionId,
    entries: [],
    streaming: false,
    pendingApproval: null,
    notice: null,
    activity: null,
    usage: null,
    queuedInputs: [],
    pendingQuestions: [],
  }
}

/** 订阅快照里的上一轮占用：打开会话即可显示百分比，不必等下一条 usage 事件。 */
export function usageFromSnapshot(usage: AgentUsageSnapshot): ChatUsage {
  const reported = usage.input_tokens > 0 || usage.output_tokens > 0
  return {
    used: usage.context_used,
    max: usage.context_max,
    request: reported
      ? {
          input: usage.input_tokens,
          output: usage.output_tokens,
          cached: usage.cached_input_tokens,
          cacheCreation: usage.cache_creation_input_tokens,
        }
      : null,
  }
}

function formatArgs(args: unknown): string {
  if (!args || typeof args !== 'object' || Array.isArray(args)) return ''
  return Object.entries(args)
    .map(([key, value]) => {
      const rendered =
        typeof value === 'string' ? value : JSON.stringify(value)
      return `${key}: ${rendered}`
    })
    .join(', ')
    .slice(0, 120)
}

function appendAssistantText(
  state: ChatState,
  patch: { content?: string; thinking?: string },
): ChatState {
  const last = state.entries[state.entries.length - 1]
  if (last?.kind === 'assistant') {
    const content = patch.content
      ? last.content + patch.content
      : last.content
    const thinking = patch.thinking
      ? (last.thinking ?? '') + patch.thinking
      : last.thinking
    return {
      ...state,
      activity: null,
      entries: [
        ...state.entries.slice(0, -1),
        {
          ...last,
          content,
          thinking,
        },
      ],
    }
  }

  return {
    ...state,
    activity: null,
    entries: [
      ...state.entries,
      {
        kind: 'assistant',
        id: nextId('assistant'),
        content: patch.content ?? '',
        thinking: patch.thinking,
      },
    ],
  }
}

/** 历史边界在时间线上落成分隔行：这三类事实不能被丢弃，否则对话会「凭空跳变」。 */
const BOUNDARY_LABELS = {
  compact_boundary: '上下文已压缩',
  cleared: '已清空',
  rewound: '已回退',
} as const

/**
 * 把历史条目投影成时间线：压缩/清空/回退边界落成一行分隔，
 * 其余按消息内容块展开成用户、助手与工具条目。
 */
export function historyToEntries(history: AgentHistoryEntry[]): Entry[] {
  const entries: Entry[] = []
  const toolIndexes = new Map<string, number>()

  for (const item of history) {
    if (item.type === 'message') {
      pushMessageEntries(entries, toolIndexes, item.message)
    } else if (item.type === 'run_ended') {
      // 运行终态由底部状态与历史页脚表达，时间线不插行
      continue
    } else {
      entries.push({
        kind: 'boundary',
        id: `boundary-${item.type}-${item.seq}`,
        text: BOUNDARY_LABELS[item.type],
        detail: item.type === 'rewound' ? item.reason : undefined,
      })
    }
  }

  return entries
}

function pushMessageEntries(
  entries: Entry[],
  toolIndexes: Map<string, number>,
  message: ProtocolMessage,
): void {
  // 角色由消息语义类别决定：助手回复归 Wem，system 发送者归系统，其余归用户
  const role =
    message.kind === 'assistant'
      ? 'assistant'
      : message.sender === 'system'
        ? 'system'
        : 'user'

  for (const block of message.content) {
    if (block.type === 'text') {
      if (!block.text) continue
      if (role === 'user') {
        entries.push({
          kind: 'user',
          id: nextId('user'),
          content: block.text,
        })
      } else if (role === 'assistant') {
        entries.push({
          kind: 'assistant',
          id: nextId('assistant'),
          content: block.text,
        })
      }
    } else if (block.type === 'tool_use') {
      toolIndexes.set(block.id, entries.length)
      entries.push({
        kind: 'tool',
        id: block.id,
        name: block.name,
        argsSummary: formatArgs(block.input),
        status: 'running',
      })
    } else if (block.type === 'tool_result') {
      const index = toolIndexes.get(block.tool_use_id)
      const entry = index === undefined ? undefined : entries[index]
      if (entry?.kind === 'tool') {
        entry.status = block.is_error ? 'error' : 'done'
        const result = block.content
          .map((item) => {
            if (item.type === 'text') return item.text
            if (item.type === 'image') return `[image] ${item.path}`
            return ''
          })
          .filter(Boolean)
          .join('\n')
        entry.result = block.artifact
          ? [
              result,
              `[full output saved to: ${block.artifact.path} (${block.artifact.original_bytes} bytes)]`,
            ]
              .filter(Boolean)
              .join('\n')
          : result
      }
    }
  }
}

export function applyChatEvent(
  state: ChatState,
  event: AgentEvent,
): ChatState {
  switch (event.type) {
    case 'thinking_delta':
      return {
        ...appendAssistantText(state, { thinking: event.text }),
        activity: '思考中',
      }
    case 'text_delta':
      return appendAssistantText(state, { content: event.text })
    case 'input_queued':
      return {
        ...state,
        queuedInputs: [...state.queuedInputs, { id: event.id, text: event.text }],
      }
    case 'input_claimed': {
      const index = state.queuedInputs.findIndex((input) => input.id === event.id)
      if (index < 0) return state
      const input = state.queuedInputs[index]
      return {
        ...state,
        queuedInputs: [
          ...state.queuedInputs.slice(0, index),
          ...state.queuedInputs.slice(index + 1),
        ],
        entries: [...state.entries, { kind: 'user', id: input.id, content: input.text }],
      }
    }
    case 'tool_call_begin':
      return {
        ...state,
        activity: `${event.name}`,
        entries: [
          ...state.entries,
          {
            kind: 'tool',
            id: event.id,
            name: event.name,
            argsSummary: formatArgs(event.args),
            status: 'running',
          },
        ],
      }
    case 'tool_call_end':
      return {
        ...state,
        entries: state.entries.map((entry) =>
          entry.kind === 'tool' && entry.id === event.id
            ? {
                ...entry,
                status: event.result_summary.startsWith('Error:')
                  ? 'error'
                  : 'done',
                result: event.result_summary,
              }
            : entry,
        ),
      }
    case 'permission_required':
      return {
        ...state,
        pendingApproval: {
          approvalId: event.approval_id,
          toolName: event.tool_name,
          message: event.message,
        },
      }
    case 'user_question_required':
      return { ...state, pendingQuestions: event.questions }
    case 'system_notice':
      return { ...state, notice: event.text }
    case 'usage':
      return {
        ...state,
        usage: {
          used: event.context_used,
          max: event.context_max,
          // 请求发出前的那条只带占用：沿用上一次的回报，不拿「没有」冲成 0
          request: event.request
            ? {
                input: event.request.input_tokens,
                output: event.request.output_tokens,
                cached: event.request.cached_input_tokens,
                cacheCreation: event.request.cache_creation_input_tokens,
              }
            : (state.usage?.request ?? null),
          compact: event.compact,
        },
      }
    case 'run_settled':
      return { ...state, streaming: false, activity: null }
    case 'error':
      return {
        ...state,
        streaming: false,
        activity: null,
        entries: [
          ...state.entries,
          { kind: 'error', id: nextId('error'), message: event.message },
        ],
      }
    default:
      return state
  }
}
