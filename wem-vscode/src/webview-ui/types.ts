export type AgentEvent =
  | { type: 'text_delta'; text: string }
  | { type: 'input_queued'; id: string; text: string }
  | { type: 'input_claimed'; id: string }
  | { type: 'thinking_delta'; text: string }
  | { type: 'tool_call_begin'; id: string; name: string; args: unknown }
  | { type: 'tool_call_end'; id: string; result_summary: string }
  | {
      type: 'permission_required'
      approval_id: string
      tool_name: string
      args: unknown
      message: string
      suggestions: unknown[]
    }
  | { type: 'step_progress'; step: number; max_steps: number }
  | { type: 'phase_changed'; phase: string }
  | {
      type: 'usage'
      input_tokens: number
      output_tokens: number
      context_used: number
      context_max: number
    }
  | { type: 'system_notice'; text: string }
  | { type: 'loop_end' }
  | { type: 'run_settled' }
  | { type: 'error'; message: string }
  | {
      type: 'user_question_required'
      questions: UserQuestion[]
      auto_resolution_ms?: number
    }

export interface UserQuestion {
  id: string
  header: string
  question: string
  detail?: string
  options: Array<{ label: string; description?: string }>
  multi_select?: boolean
}

export interface QuestionAnswer {
  id: string
  selected: number[]
  custom?: string
}

export interface AgentEventNotification {
  session_id: string
  agent_id: string | null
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

export type ContentBlock =
  | { type: 'text'; text: string }
  | { type: 'tool_use'; id: string; name: string; input: unknown }
  | {
      type: 'tool_result'
      tool_use_id: string
      content: ContentBlock[]
      is_error: boolean
    }
  | { type: 'image'; path: string }

export interface SessionMessage {
  role: 'system' | 'user' | 'assistant'
  content: ContentBlock[]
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
