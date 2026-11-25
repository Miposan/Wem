import type { CompactStatus } from './generated/CompactStatus'
import type { UserQuestion } from './generated/UserQuestion'

/**
 * 结构化提问的答案：按问题 id 回填，selected 是选项下标（-1 = 自填答案）。
 * 协议里只有提问方向（UserQuestion）生成了 TS，回答方向由客户端决定形状。
 */
export interface QuestionAnswer {
  id: string
  selected: number[]
  custom?: string
}

export type ApprovalDecision =
  | { action: 'allow_once' }
  | { action: 'deny' }

/** 会话列表项：sessions.list 的响应形状，后端未生成对应 TS 类型。 */
export interface SessionSummary {
  id: string
  folder: string | null
  title: string
  updated_at: string
  message_count: number
}

/** agent.error 通知（宿主侧观测到的运行失败），后端未生成对应 TS 类型。 */
export interface AgentErrorNotification {
  session_id: string
  error: string
}

/** 时间线条目：对话面板的渲染单位，由历史与事件流共同产生。 */
export type Entry =
  | { kind: 'user'; id: string; content: string }
  | {
      kind: 'assistant'
      id: string
      content: string
      thinking?: string
    }
  | {
      kind: 'tool'
      id: string
      name: string
      argsSummary: string
      status: 'running' | 'done' | 'error'
      result?: string
    }
  | { kind: 'notice'; id: string; text: string }
  | {
      kind: 'boundary'
      id: string
      /** 分隔线上的说明，如「上下文已压缩」 */
      text: string
      /** 补充原因（回退原因等），悬停可见 */
      detail?: string
    }
  | { kind: 'error'; id: string; message: string }

export interface PendingApproval {
  approvalId: string
  toolName: string
  message: string
}

/**
 * usage 事件落到界面的形态：上下文占用、provider 缓存明细与后台压缩状态。
 * 只留界面要显示的部分，事件里的 by_kind 分账由上下文面板按需另取快照。
 */
export interface ChatUsage {
  used: number
  max: number
  /** 服务商最近一次回报的用量；还没有回报过就是 null，不显示成 0 */
  request: {
    input: number
    output: number
    cached: number
    cacheCreation: number
  } | null
  /** 后台压缩状态：只有 usage 事件携带；订阅快照回填时为未知 */
  compact?: CompactStatus
}

export interface ChatState {
  sessionId: string | null
  entries: Entry[]
  streaming: boolean
  pendingApproval: PendingApproval | null
  notice: string | null
  activity: string | null
  usage: ChatUsage | null
  queuedInputs: Array<{ id: string; text: string }>
  pendingQuestions: UserQuestion[]
}
