/**
 * Agent API — AI Agent 客户端（统一走 WebSocket + JSON-RPC）
 *
 * 所有 agent 操作（session / chat / 审批 / abort / config / context）都通过
 * wsClient.rpc 走 WS 的 JSON-RPC method，不再用 HTTP/SSE 双路径。
 * 流式事件通过 `wsClient.onNotification('agent.event', handler)` 订阅。
 *
 * 协议类型（AgentEvent / 权限）在 api/types.ts，与后端 wem-core 一一对应。
 */

import { wsClient } from './ws'
import type {
  AgentEvent,
  ApprovalDecision,
  PermissionMode,
  SessionMessage,
  SessionSummary,
  UserContextPayload,
} from './types'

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

// ─── Config / Model API ───

export interface AgentConfigInfo {
  provider: string
  model: string
  max_tokens: number
  max_context_tokens: number
}

export async function getAgentConfig(): Promise<AgentConfigInfo> {
  return wsClient.rpc<AgentConfigInfo>('agent.config.get')
}

export async function listModels(): Promise<string[]> {
  const r = await wsClient.rpc<{ models: string[] }>('agent.model.list')
  return r.models ?? []
}

export async function setSessionModel(sessionId: string, model: string): Promise<void> {
  await wsClient.rpc('agent.sessions.set_model', { session_id: sessionId, model })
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

export async function createSession(
  opts?: CreateSessionOpts,
): Promise<{ sessionId: string; mode: PermissionMode }> {
  const r = await wsClient.rpc<{ session_id: string; mode?: PermissionMode }>(
    'agent.sessions.create',
    {
      model: opts?.model,
      temperature: opts?.temperature,
      max_steps: opts?.maxSteps,
      max_context_tokens: opts?.maxContextTokens,
      system_prompt: opts?.systemPrompt,
      working_dir: opts?.workingDir,
      allowed_tools: opts?.allowedTools,
    },
  )
  return { sessionId: r.session_id, mode: r.mode ?? 'bypass' }
}

export async function destroySession(id: string): Promise<void> {
  await wsClient.rpc('agent.sessions.destroy', { session_id: id })
}

export async function listSessionSummaries(): Promise<SessionSummary[]> {
  const r = await wsClient.rpc<{ sessions: SessionSummary[] }>('agent.sessions.list')
  return r.sessions ?? []
}

/** 取 session 历史（messages + mode），供切换会话时重建对话 */
export async function getSession(
  id: string,
): Promise<{ messages: SessionMessage[]; mode: PermissionMode }> {
  return wsClient.rpc<{ messages: SessionMessage[]; mode: PermissionMode }>('agent.sessions.get', {
    session_id: id,
  })
}

// ─── Chat 流式 ───

/**
 * 发送消息并订阅流式事件。
 *
 * 返回 AbortController：调用方 abort() 时取消订阅并发 agent.abort。
 * onEvent 收 AgentEvent（内部标记 `{"type":"..."}`），done/error 时自动停止。
 */
export function chatStream(
  sessionId: string,
  message: string,
  requestId: string,
  onEvent: (event: AgentEvent) => void,
  onError: (error: Error) => void,
  onDone: () => void,
): AbortController {
  const controller = new AbortController()
  const off = wsClient.onNotification('agent.event', (raw) => {
    const event = raw as AgentEvent
    onEvent(event)
    if (event.type === 'done') {
      off()
      onDone()
    } else if (event.type === 'error') {
      off()
      onError(new Error(event.message))
    }
  })
  wsClient
    .rpc('agent.chat', { session_id: sessionId, message, request_id: requestId })
    .catch((e) => {
      off()
      onError(e)
    })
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
  await wsClient.rpc('agent.resolve_permission', { session_id: sessionId, decision })
}

// ─── 用户上下文 ───

export async function updateUserContext(
  sessionId: string,
  context: UserContextPayload,
): Promise<void> {
  await wsClient.rpc('agent.update_context', { session_id: sessionId, context })
}
