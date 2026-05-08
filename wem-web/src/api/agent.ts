/**
 * Agent API — AI Agent 客户端
 *
 * Session 模式：每个 Copilot 面板拥有独立 session，消息后端持久化。
 * SSE 流式接口通过 fetch API 直接调用（axios 不支持 streaming）。
 * Agent 端点返回原始 JSON（不经过 ApiResponse 包装），使用独立 axios 实例。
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

export async function createSession(opts?: CreateSessionOpts): Promise<string> {
  const res = await agentApi.post('/agent/sessions', {
    model: opts?.model,
    temperature: opts?.temperature,
    max_steps: opts?.maxSteps,
    max_context_tokens: opts?.maxContextTokens,
    system_prompt: opts?.systemPrompt,
    working_dir: opts?.workingDir,
    allowed_tools: opts?.allowedTools,
  })
  return res.data.session_id as string
}

export async function listSessions(): Promise<string[]> {
  const res = await agentApi.post('/agent/sessions/list')
  return res.data.sessions as string[]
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
  return sseStream(
    `/agent/sessions/${sessionId}/chat`,
    { message, request_id: requestId },
    onEvent,
    onError,
    onDone,
  )
}

export async function abortSession(sessionId: string): Promise<void> {
  await agentApi.post(`/agent/sessions/${sessionId}/abort`)
}

export async function resolvePermission(
  sessionId: string,
  approved: boolean,
): Promise<void> {
  await agentApi.post(`/agent/sessions/${sessionId}/permission`, { approved })
}

export interface BlockPreview {
  id: string
}

export interface UserContextPayload {
  open_document_id?: string
  open_document_title?: string
  selected_blocks?: BlockPreview[]
}

export async function updateUserContext(
  sessionId: string,
  context: UserContextPayload,
): Promise<void> {
  await agentApi.post(`/agent/sessions/${sessionId}/context`, context)
}
