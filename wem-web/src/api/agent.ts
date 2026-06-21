/**
 * Agent API — AI Agent 客户端
 *
 * Session 模式：每个 Copilot 面板拥有独立 session，消息后端持久化。
 * SSE 流式接口通过 fetch API 直接调用（axios 不支持 streaming）。
 * Agent 端点返回原始 JSON（不经过 ApiResponse 包装），使用独立 axios 实例。
 */

import { createApiClient } from './base'
import { wsClient } from './ws'

// ─── Axios 实例 ───

const agentApi = createApiClient({ timeout: 30_000 })

// ─── SSE 事件类型（与后端 AgentEvent 一一对应） ───

interface TextDeltaEvent {
  type: 'text_delta'
  text: string
}

interface ToolCallBeginEvent {
  type: 'tool_call_begin'
  id: string
  name: string
  args: unknown
}

interface ToolCallEndEvent {
  type: 'tool_call_end'
  id: string
  result_summary: string
}

// ─── 权限系统类型（与后端 permission/model.rs 一一对应）───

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

interface PermissionRequiredEvent {
  type: 'permission_required'
  tool_name: string
  args: unknown
  message: string
  reason: DecisionReason
  suggestions: RuleUpdate[]
}

interface StepProgressEvent {
  type: 'step_progress'
  step: number
  max_steps: number
}

interface PhaseChangedEvent {
  type: 'phase_changed'
  phase: AgentPhase
}

interface UsageEvent {
  type: 'usage'
  input_tokens: number
  output_tokens: number
  context_used: number
  context_max: number
}

interface DoneEvent {
  type: 'done'
}

interface ErrorEvent {
  type: 'error'
  message: string
}

export type AgentEvent =
  | TextDeltaEvent
  | ToolCallBeginEvent
  | ToolCallEndEvent
  | PermissionRequiredEvent
  | StepProgressEvent
  | PhaseChangedEvent
  | UsageEvent
  | DoneEvent
  | ErrorEvent

export type AgentPhase =
  | 'initializing'
  | 'preparing_turn'
  | 'streaming_model'
  | 'executing_tools'
  | 'completed'
  | 'cancelled'
  | 'failed'

// ─── 聊天消息（本地 UI 状态） ───

export interface ChatMessage {
  id: string
  role: 'user' | 'assistant'
  content: string
  toolCalls: ToolCallInfo[]
  status: 'pending' | 'streaming' | 'done' | 'error'
  error?: string
}

export interface ToolCallInfo {
  id: string
  name: string
  args: unknown
  result?: string
  status: 'running' | 'done'
}

// ─── SSE 流式解析 ───

function sseStream(
  url: string,
  body: unknown,
  onEvent: (event: AgentEvent) => void,
  onError: (error: Error) => void,
  onDone: () => void,
): AbortController {
  const controller = new AbortController()

  const fullUrl = url.startsWith('http') ? url : `${agentApi.defaults.baseURL}${url}`

  fetch(fullUrl, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
    signal: controller.signal,
  })
    .then(async (response) => {
      if (!response.ok) {
        const text = await response.text()
        throw new Error(`Agent request failed: ${response.status} ${text}`)
      }

      const reader = response.body?.getReader()
      if (!reader) throw new Error('No response body')

      const decoder = new TextDecoder()
      let buffer = ''

      while (true) {
        const { done, value } = await reader.read()
        if (done) break

        buffer += decoder.decode(value, { stream: true })

        const parts = buffer.split('\n\n')
        buffer = parts.pop() ?? ''

        for (const part of parts) {
          const lines = part.split('\n')
          for (const line of lines) {
            if (!line.startsWith('data:')) continue
            const jsonStr = line.slice(5).trim()
            if (!jsonStr) continue

            try {
              const event = JSON.parse(jsonStr) as AgentEvent
              onEvent(event)
              if (event.type === 'done') {
                onDone()
                return
              }
              if (event.type === 'error') {
                onError(new Error(event.message))
                return
              }
            } catch {
              // JSON 解析失败，跳过
            }
          }
        }
      }

      onDone()
    })
    .catch((err) => {
      if (err.name === 'AbortError') return
      onError(err)
    })

  return controller
}

// ─── Config API ───

export interface AgentConfigInfo {
  provider: string
  model: string
  max_tokens: number
  max_context_tokens: number
}

export async function getAgentConfig(): Promise<AgentConfigInfo> {
  const res = await agentApi.get('/agent/config')
  return res.data as AgentConfigInfo
}

// ─── Session API ───

export interface CreateSessionOpts {
  model?: string
  temperature?: number
  maxSteps?: number
  maxContextTokens?: number
  systemPrompt?: string
  workingDir?: string
  allowedTools?: string[]
}

export async function createSession(opts?: CreateSessionOpts): Promise<{ sessionId: string; mode: PermissionMode }> {
  const r = await wsClient.rpc<{ session_id: string; mode?: PermissionMode }>('agent.sessions.create', {
    model: opts?.model,
    temperature: opts?.temperature,
    max_steps: opts?.maxSteps,
    max_context_tokens: opts?.maxContextTokens,
    system_prompt: opts?.systemPrompt,
    working_dir: opts?.workingDir,
    allowed_tools: opts?.allowedTools,
  })
  return { sessionId: r.session_id, mode: r.mode ?? 'default' }
}

export async function destroySession(id: string): Promise<void> {
  await agentApi.post(`/agent/sessions/${id}`)
}

export function chatStream(
  sessionId: string,
  message: string,
  requestId: string,
  onEvent: (event: AgentEvent) => void,
  onError: (error: Error) => void,
  onDone: () => void,
): AbortController {
  const controller = new AbortController()
  const off = wsClient.onAgentEvent((raw) => {
    const event = raw as unknown as AgentEvent
    onEvent(event)
    if (event.type === 'done') { off(); onDone() }
    else if (event.type === 'error') { off(); onError(new Error(event.message)) }
  })
  wsClient
    .rpc('agent.chat', { session_id: sessionId, message, request_id: requestId })
    .catch((e) => { off(); onError(e) })
  controller.signal.addEventListener('abort', () => {
    off()
    wsClient.rpc('agent.abort', { session_id: sessionId }).catch(() => {})
  })
  return controller
}

export async function abortSession(sessionId: string): Promise<void> {
  await wsClient.rpc('agent.abort', { session_id: sessionId })
}

export async function resolvePermission(
  sessionId: string,
  decision: ApprovalDecision,
): Promise<void> {
  await wsClient.rpc('agent.resolvePermission', { session_id: sessionId, decision })
}

export async function setPermissionMode(
  sessionId: string,
  mode: PermissionMode,
): Promise<void> {
  await agentApi.put(`/agent/sessions/${sessionId}/permission-mode`, { mode })
}

export interface UserContextPayload {
  open_document_id?: string
  open_document_title?: string
  selected_blocks?: Array<{ id: string }>
  selected_text?: string
  open_file_path?: string
}

export async function updateUserContext(
  sessionId: string,
  context: UserContextPayload,
): Promise<void> {
  await agentApi.post(`/agent/sessions/${sessionId}/context`, context)
}
