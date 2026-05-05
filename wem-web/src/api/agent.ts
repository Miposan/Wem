/**
 * Agent API — AI Agent 客户端
 *
 * 两种对话模式：
 * - Free 模式：全局唯一，无 session 概念，前端直接调用 /chat/free
 * - Focus 模式：绑定 task，session_id = task_id
 *
 * SSE 流式接口通过 fetch API 直接调用（axios 不支持 streaming）。
 * 注意：Agent 端点返回原始 JSON（不经过 ApiResponse { code, msg, data } 包装），
 * 因此使用独立 axios 实例。
 */

import axios from 'axios'
import { API_BASE_URL } from '@/lib/utils'

// ─── Axios 实例 ───

const agentApi = axios.create({
  baseURL: API_BASE_URL,
  headers: { 'Content-Type': 'application/json' },
  timeout: 30_000,
})

// ─── SSE 事件类型（与后端 AgentEvent 一一对应） ───

export interface TextDeltaEvent {
  type: 'text_delta'
  text: string
}

export interface ToolCallBeginEvent {
  type: 'tool_call_begin'
  id: string
  name: string
  args: unknown
}

export interface ToolCallEndEvent {
  type: 'tool_call_end'
  id: string
  result_summary: string
}

export interface PermissionRequiredEvent {
  type: 'permission_required'
  tool_name: string
  args: unknown
}

export interface StepProgressEvent {
  type: 'step_progress'
  step: number
  max_steps: number
}

export interface PhaseChangedEvent {
  type: 'phase_changed'
  phase: AgentPhase
}

export interface DoneEvent {
  type: 'done'
}

export interface ErrorEvent {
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

/**
 * 通用 SSE 流式请求
 *
 * 向指定 URL POST JSON body，解析 SSE data 行并回调。
 * 返回 AbortController 供取消。
 */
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

// ─── Free 模式 API ───

/** 服务端 Agent 配置（只读） */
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

/** Free 模式聊天（SSE 流式） */
export function chatFree(
  message: string,
  onEvent: (event: AgentEvent) => void,
  onError: (error: Error) => void,
  onDone: () => void,
): AbortController {
  return sseStream('/agent/chat/free', { message }, onEvent, onError, onDone)
}

/** Free 模式中止 */
export async function abortFree(): Promise<void> {
  await agentApi.post('/agent/chat/free/abort')
}

/** Free 模式权限审批 */
export async function resolveFreePermission(approved: boolean): Promise<void> {
  await agentApi.post('/agent/chat/free/permission', { approved })
}

export interface BlockPreview {
  id: string
}

export interface UserContextPayload {
  open_document_id?: string
  open_document_title?: string
  selected_blocks?: BlockPreview[]
}

/** Free 模式更新用户上下文 */
export async function updateFreeContext(context: UserContextPayload): Promise<void> {
  await agentApi.post('/agent/chat/free/context', context)
}

// ─── Legacy Session API（Task #13 清理后移除） ───

/** @deprecated 使用 chatFree 替代 */
export async function createSession(_opts?: {
  model?: string
  maxSteps?: number
  maxContextTokens?: number
  temperature?: number
  systemPrompt?: string
}): Promise<string> {
  const res = await agentApi.post('/agent/sessions', {
    model: _opts?.model,
    max_steps: _opts?.maxSteps,
    max_context_tokens: _opts?.maxContextTokens,
    temperature: _opts?.temperature,
    system_prompt: _opts?.systemPrompt,
  })
  return res.data.session_id as string
}

/** @deprecated */
export async function listSessions(): Promise<string[]> {
  const res = await agentApi.post('/agent/sessions/list')
  return res.data.sessions as string[]
}

/** @deprecated */
export async function destroySession(id: string): Promise<void> {
  await agentApi.post(`/agent/sessions/${id}`)
}

/** @deprecated 使用 chatFree 替代 */
export function chatStream(
  sessionId: string,
  message: string,
  onEvent: (event: AgentEvent) => void,
  onError: (error: Error) => void,
  onDone: () => void,
): AbortController {
  return sseStream(`/agent/sessions/${sessionId}/chat`, { message }, onEvent, onError, onDone)
}

/** @deprecated 使用 abortFree 替代 */
export async function abortSession(sessionId: string): Promise<void> {
  await agentApi.post(`/agent/sessions/${sessionId}/abort`)
}

/** @deprecated 使用 resolveFreePermission 替代 */
export async function resolvePermission(
  sessionId: string,
  approved: boolean,
): Promise<void> {
  await agentApi.post(`/agent/sessions/${sessionId}/permission`, { approved })
}

/** @deprecated 使用 updateFreeContext 替代 */
export async function updateUserContext(
  sessionId: string,
  context: UserContextPayload,
): Promise<void> {
  await agentApi.post(`/agent/sessions/${sessionId}/context`, context)
}
