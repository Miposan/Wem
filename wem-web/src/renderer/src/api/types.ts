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
  | 'preparing_step'
  | 'streaming_model'
  | 'executing_tools'
  | 'completed'
  | 'cancelled'
  | 'failed'

export type AgentEvent =
  | { type: 'text_delta'; text: string }
  | { type: 'thinking_delta'; text: string }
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
      /** 后台压缩状态：idle | running（后台摘要中）| pending（待应用） */
      compact?: 'idle' | 'running' | 'pending'
      /** 按来源分账（降序）：[来源, token] */
      by_source?: [string, number][]
    }
  /** 系统提示（后台任务完成通知等；客户端按提示条渲染，未适配端忽略） */
  | { type: 'system_notice'; text: string }
  | { type: 'loop_end' }
  | { type: 'run_settled' }
  | { type: 'error'; message: string }

/** agent.event notification 的通知体（WS 推送层 = 会话 + 事件）。
 *  daemon 广播所有会话的事件，客户端按自己当前观察的会话过滤。
 *  对应后端 wem_protocol::event::AgentEventNotification */
export interface AgentEventNotification {
  session_id: string
  event: AgentEvent
}

/** agent.error notification 的通知体（session.send 启动失败的异步回执；
 *  rpc 本身已返回 ok，不消费会永久停在 streaming 态） */
export interface AgentErrorNotification {
  session_id: string
  error: string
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

// ─── 用户上下文（后端 session.rs UserContext） ─────────────────

/** 注入到 system prompt 的用户当前状态（正在看的文档/选中块） */
export interface UserContextPayload {
  open_document_id?: string
  open_document_title?: string
  selected_blocks?: Array<{ id: string }>
}

// ─── 会话（后端 wem-protocol session.rs SessionSummary） ─

/** 会话摘要（sessions.list 返回；workspace = 归属项目目录，null = 全局会话） */
export interface SessionSummary {
  id: string
  workspace: string | null
  title: string
  updated_at: string
  message_count: number
}

// ─── 项目聚合（后端 wem-protocol/src/project.rs ChatRoom）───

/** projects.list 返回：按 workspace 分组的会话统计（最近活跃倒序） */
export interface ChatRoom {
  workspace: string
  session_count: number
  last_active: string
}

/** 消息角色（后端 provider/mod.rs Role，lowercase 序列化） */
export type MessageRole = 'system' | 'user' | 'assistant'

/** 内容块（后端 wem-protocol message.rs ContentBlock，tag="type" 内部标记） */
export type ContentBlock =
  | { type: 'text'; text: string }
  | { type: 'thinking_delta'; text: string }
  | { type: 'tool_use'; id: string; name: string; input: unknown }
  /** 合法子块：text / image（与 Anthropic tool_result.content 同构） */
  | { type: 'tool_result'; tool_use_id: string; content: ContentBlock[]; is_error: boolean }
  /** 图片输入（本地路径，daemon 同机可直接渲染） */
  | { type: 'image'; path: string }

/** 会话消息（sessions.get 返回） */
export interface SessionMessage {
  role: MessageRole
  content: ContentBlock[]
}
