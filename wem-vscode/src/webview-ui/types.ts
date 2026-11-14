import type { AgentEvent as ProtocolAgentEvent } from './generated/AgentEvent'
import type { ContentBlock as ProtocolContentBlock } from './generated/ContentBlock'

export type AgentEvent = ProtocolAgentEvent

export interface UserQuestion {
  id: string
  header: string
  question: string
  detail?: string | null
  options: Array<{ label: string; description?: string }>
  multi_select?: boolean
}

export interface QuestionAnswer {
  id: string
  selected: number[]
  custom?: string
}

export interface AgentStreamEvent {
  session_id: string
  agent_id: string
  epoch: string
  seq: number
  event: AgentEvent
}

export interface AgentErrorNotification {
  session_id: string
  error: string
}

export type ApprovalDecision =
  | { action: 'allow_once' }
  | { action: 'deny' }

export interface SessionSummary {
  id: string
  workspace: string | null
  title: string
  updated_at: string
  message_count: number
}

export type ContentBlock = ProtocolContentBlock

export interface SessionMessage {
  role: 'system' | 'user' | 'assistant'
  content: ContentBlock[]
}

export type AgentHistoryEntry =
  | { type: 'message'; seq: number; message: SessionMessage }
  | {
      type: 'compact_boundary'
      seq: number
      summary: SessionMessage
      retained_tail: SessionMessage[]
    }
  | { type: 'cleared'; seq: number }
  | { type: 'rewound'; seq: number; target_seq: number; reason: string }
  | {
      type: 'run_ended'
      seq: number
      run: { outcome: 'completed' | 'cancelled' | 'failed'; error?: string; at: string }
    }

export interface AgentHistoryPage {
  entries: AgentHistoryEntry[]
  next_cursor?: string
}

export interface RosterEntry {
  id: string
  agent_id?: string | null
  name: string
  summary: string
  status: string
}

export interface SessionRoster {
  main_agent: RosterEntry
  sub_agents: RosterEntry[]
  tasks: RosterEntry[]
}

export interface AgentSnapshot {
  session_id: string
  agent_id: string
  kind: 'main' | 'sub'
  parent?: string
  name: string
  summary: string
  lifecycle: 'active' | 'idle' | 'hibernated'
  run_state: 'idle' | 'running' | 'waiting_for_user' | 'settled' | 'cancelled' | 'error'
  config: {
    model: string
    temperature: number
    working_dir: string
    thinking?: string | null
    [key: string]: unknown
  }
  history: AgentHistoryPage
  stream_epoch: string
  last_seq: number
  pending_approval?: {
    approval_id: string
    tool_name: string
    args: unknown
    message: string
    reason: unknown
    suggestions: unknown[]
  }
  pending_question?: {
    questions: UserQuestion[]
    auto_resolution_ms?: number
  }
  usage: {
    input_tokens: number
    output_tokens: number
    context_used: number
    context_max: number
  }
  last_run?: {
    outcome: 'completed' | 'cancelled' | 'failed'
    error?: string
    at: string
  }
}

export interface SessionSnapshot {
  session_id: string
  workspace: string | null
  roster: SessionRoster
  queued_inputs: Array<{ id: string; text: string; timing: string }>
  apps_generation: number
  main_agent: AgentSnapshot
}

export interface SessionMetadataNotification {
  session_id: string
  roster: SessionRoster
  queued_inputs: Array<{ id: string; text: string; timing: string }>
  apps_generation: number
}

export type Entry =
  | { kind: 'user'; id: string; content: string }
  | {
      kind: 'assistant'
      id: string
      content: string
      thinking?: string
      thinkingOpen?: boolean
    }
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
}

export interface ChatState {
  sessionId: string | null
  entries: Entry[]
  streaming: boolean
  pendingApproval: PendingApproval | null
  notice: string | null
  activity: string | null
  usage: { used: number; max: number } | null
  queuedInputs: Array<{ id: string; text: string }>
  pendingQuestions: UserQuestion[]
}
