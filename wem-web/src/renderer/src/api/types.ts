/**
 * Agent 协议类型 —— 单一来源
 *
 * 与后端 `wem-core/src/agent/session.rs` 的 AgentEvent + permission 类型一一对应。
 *
 * 关键：后端 AgentEvent 用 `#[serde(tag = "type", rename_all = "snake_case")]`
 * **内部标记**序列化，如 `{"type":"text_delta","text":"..."}`、`{"type":"done"}`。
 * 不要写成外部标记（`{"TextDelta":{...}}`）——那是对 serde 行为的误判。
 */

// ─── Agent 流式事件（后端 AgentEvent） ─────────────────────────

export type AgentPhase =
  | 'initializing'
  | 'preparing_turn'
  | 'streaming_model'
  | 'executing_tools'
  | 'completed'
  | 'cancelled'
  | 'failed'

export type AgentEvent =
  | { type: 'text_delta'; text: string }
  | { type: 'thinking'; text: string }
  | { type: 'tool_call_begin'; id: string; name: string; args: unknown }
  | { type: 'tool_call_end'; id: string; result_summary: string }
  | {
      type: 'permission_required'
      tool_name: string
      args: unknown
      message: string
      reason: DecisionReason
      suggestions: RuleUpdate[]
    }
  | { type: 'step_progress'; step: number; max_steps: number }
  | { type: 'phase_changed'; phase: AgentPhase }
  | {
      type: 'usage'
      input_tokens: number
      output_tokens: number
      context_used: number
      context_max: number
    }
  | { type: 'done' }
  | { type: 'error'; message: string }

// ─── 权限系统类型（后端 permission/model.rs） ─────────────────

export type PermissionMode = 'default' | 'accept_edits' | 'bypass'
export type Behavior = 'allow' | 'deny' | 'ask'
export type RuleSource = 'global' | 'project' | 'session'

export interface RuleValue {
  tool_name: string
  rule_content?: string
}

export interface PermissionRule {
  source: RuleSource
  behavior: Behavior
  value: RuleValue
}

/** 决策原因 — 后端 #[serde(tag = "type", rename_all = "snake_case")] */
export type DecisionReason =
  | { type: 'rule'; rule: PermissionRule }
  | { type: 'mode'; mode: PermissionMode }
  | { type: 'working_dir'; reason: string }
  | { type: 'safety_check'; reason: string }
  | { type: 'default' }

/** 规则更新 — 后端 #[serde(tag = "type", rename_all = "snake_case")] */
export type RuleUpdate =
  | { type: 'add_rules'; destination: RuleSource; rules: RuleValue[]; behavior: Behavior }
  | { type: 'remove_rules'; destination: RuleSource; rules: RuleValue[]; behavior: Behavior }
  | { type: 'set_mode'; destination: RuleSource; mode: PermissionMode }

/** 用户审批四态 — 后端 #[serde(tag = "action", rename_all = "snake_case")] */
export type ApprovalDecision =
  | { action: 'allow_once' }
  | { action: 'allow_always'; rule: RuleValue }
  | { action: 'deny' }
  | { action: 'deny_always'; rule: RuleValue }

// ─── 用户上下文（后端 session.rs UserContext） ─────────────────

/** 注入到 system prompt 的用户当前状态（正在看的文档/选中块） */
export interface UserContextPayload {
  open_document_id?: string
  open_document_title?: string
  selected_blocks?: Array<{ id: string }>
}

// ─── 会话（后端 session.rs Session / SessionSummary） ──────────

/** 历史会话摘要（agent.sessions.list 返回） */
export interface SessionSummary {
  id: string
  title: string
  updated_at: string
  message_count: number
}

/** 消息角色（后端 provider/mod.rs Role，lowercase 序列化） */
export type MessageRole = 'system' | 'user' | 'assistant'

/** 内容块（后端 provider/mod.rs ContentBlock，tag="type" 内部标记） */
export type ContentBlock =
  | { type: 'text'; text: string }
  | { type: 'tool_use'; id: string; name: string; input: unknown }
  | { type: 'tool_result'; tool_use_id: string; content: string; is_error: boolean }

/** 会话消息（agent.sessions.get 返回） */
export interface SessionMessage {
  role: MessageRole
  content: ContentBlock[]
}
