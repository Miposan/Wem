/**
 * Agent 协议类型 —— 单一来源
 *
 * 与后端 `wem-core/src/agent/session.rs` 的 AgentEvent + permission 类型一一对应。
 *
 * 关键：后端 AgentEvent 用 `#[serde(tag = "type", rename_all = "snake_case")]`
 * **内部标记**序列化，如 `{"type":"text_delta","text":"..."}`、`{"type":"done"}`。
 * 不要写成外部标记（`{"TextDelta":{...}}`）——那是对 serde 行为的误判。
 */

import type { AgentEvent as ProtocolAgentEvent } from './generated/AgentEvent'
import type { ContentBlock as ProtocolContentBlock } from './generated/ContentBlock'

// ─── Agent 流式事件（后端 AgentEvent） ─────────────────────────

export type AgentPhase =
  | 'initializing'
  | 'preparing_step'
  | 'streaming_model'
  | 'executing_tools'
  | 'completed'
  | 'cancelled'
  | 'failed'

export type AgentEvent = ProtocolAgentEvent

/** agent.error notification 的通知体（session.send 启动失败的异步回执；
 *  rpc 本身已返回 ok，不消费会永久停在 streaming 态） */
export interface AgentErrorNotification {
  session_id: string
  error: string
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

export interface QuestionOption {
  label: string
  description?: string
}

export interface UserQuestion {
  id: string
  header: string
  question: string
  detail?: string | null
  options: QuestionOption[]
  multi_select?: boolean
}

export interface QuestionAnswer {
  id: string
  selected: number[]
  custom?: string
}

// ─── 权限系统类型（后端 wem-protocol/src/permission.rs） ────────

/** 权限模式 — 后端枚举当前只有 bypass 单值（全自动；deny/ask 规则与危险路径仍拦截） */
export type PermissionMode = 'bypass'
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
  | { type: 'safety_check'; reason: string }
  | { type: 'default' }

/** 规则更新 — 后端 #[serde(tag = "type", rename_all = "snake_case")] */
export type RuleUpdate =
  | { type: 'add_rules'; destination: RuleSource; rules: RuleValue[]; behavior: Behavior }
  | { type: 'remove_rules'; destination: RuleSource; rules: RuleValue[]; behavior: Behavior }

/** 用户审批四态 — 后端 #[serde(tag = "action", rename_all = "snake_case")] */
export type ApprovalDecision =
  | { action: 'allow_once' }
  | { action: 'allow_always'; rule: RuleValue }
  | { action: 'deny' }
  | { action: 'deny_always'; rule: RuleValue }

// ─── 会话（后端 wem-protocol session.rs SessionSummary） ─

/** 会话摘要（sessions.list 返回；workspace = 归属项目目录，null = 全局会话） */
export interface SessionSummary {
  id: string
  workspace: string | null
  title: string
  updated_at: string
  message_count: number
}

// ─── 项目聚合（后端 wem-protocol/src/project.rs ProjectSummary）───

/** projects.list 返回：按 workspace 分组的会话统计（最近活跃倒序） */
export interface ProjectSummary {
  workspace: string
  session_count: number
  last_active: string
}

/** 消息角色（后端 provider/mod.rs Role，lowercase 序列化） */
export type MessageRole = 'system' | 'user' | 'assistant'

/** 内容块（后端 wem-protocol message.rs ContentBlock，tag="type" 内部标记） */
export type ContentBlock = ProtocolContentBlock

/** UI 渲染用的会话消息（由协议 Message 投影而来） */
export interface SessionMessage {
  role: MessageRole
  content: ContentBlock[]
}

export type RunOutcome = 'completed' | 'cancelled' | 'failed'

export interface RunEnded {
  outcome: RunOutcome
  error?: string
  at: string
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
  | { type: 'run_ended'; seq: number; run: RunEnded }

export interface AgentHistoryPage {
  entries: AgentHistoryEntry[]
  next_cursor?: string
}

export interface PendingApprovalSnapshot {
  approval_id: string
  tool_name: string
  args: unknown
  message: string
  reason: DecisionReason
  suggestions: RuleUpdate[]
}

export interface PendingQuestionSnapshot {
  questions: UserQuestion[]
  auto_resolution_ms?: number
}

export interface AgentUsageSnapshot {
  input_tokens: number
  output_tokens: number
  context_used: number
  context_max: number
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
  pending_approval?: PendingApprovalSnapshot
  pending_question?: PendingQuestionSnapshot
  usage: AgentUsageSnapshot
  last_run?: RunEnded
}

export interface AgentStreamEvent {
  session_id: string
  agent_id: string
  epoch: string
  seq: number
  event: AgentEvent
}

export interface SessionSnapshot {
  session_id: string
  workspace: string | null
  roster: SessionRoster
  queued_inputs: Array<{ id: string; text: string; timing: string }>
  tools_generation: number
  main_agent: AgentSnapshot
}

export interface SessionMetadataNotification {
  session_id: string
  roster: SessionRoster
  queued_inputs: Array<{ id: string; text: string; timing: string }>
  tools_generation: number
}
