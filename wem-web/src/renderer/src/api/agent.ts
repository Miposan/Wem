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
  ApprovalDecision,
  SessionMessage,
  ChatRoomSummary,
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
  await wsClient.rpc('chat_rooms.set_model', { chat_room_id: sessionId, model })
}

// ─── Session API ───

export interface CreateSessionOpts {
  model?: string
  temperature?: number
  maxContextTokens?: number
  systemPrompt?: string
  workingDir?: string
  allowedTools?: string[]
}

/** 创建聊天室（后端返回 chat_room_id；权限模式恒为 bypass，不再下发） */
export async function createSession(opts?: CreateSessionOpts): Promise<{ sessionId: string }> {
  const r = await wsClient.rpc<{ chat_room_id: string }>('chat_rooms.create', {
    model: opts?.model,
    temperature: opts?.temperature,
    max_context_tokens: opts?.maxContextTokens,
    system_prompt: opts?.systemPrompt,
    working_dir: opts?.workingDir,
    allowed_tools: opts?.allowedTools,
  })
  return { sessionId: r.chat_room_id }
}

export async function destroySession(id: string): Promise<void> {
  await wsClient.rpc('chat_rooms.destroy', { chat_room_id: id })
}

/** 房间摘要列表（workspace 过滤：传项目目录只看该项目；缺省全部） */
export async function listChatRoomSummaries(workspace?: string): Promise<ChatRoomSummary[]> {
  const r = await wsClient.rpc<{ chat_rooms: ChatRoomSummary[] }>('chat_rooms.list', {
    workspace: workspace || undefined,
  })
  return r.chat_rooms ?? []
}

/** 项目聚合列表（projects.list：按最近活跃倒序） */
export async function listProjects(): Promise<
  Array<import('./types').ProjectSummary>
> {
  const r = await wsClient.rpc<{ projects: Array<import('./types').ProjectSummary> }>(
    'projects.list',
  )
  return r.projects ?? []
}

/** 取 session 历史（messages），供切换会话时重建对话 */
export async function getSession(id: string): Promise<{ messages: SessionMessage[] }> {
  return wsClient.rpc<{ messages: SessionMessage[] }>('chat_rooms.get', {
    chat_room_id: id,
  })
}

// ─── Chat ───

export async function abortSession(sessionId: string): Promise<void> {
  await wsClient.rpc('chat_room.abort', { chat_room_id: sessionId })
}

/** 发消息（事件经常驻 agent.event 订阅消费；request_id 缺省走无幂等路径） */
export async function sendMessage(sessionId: string, message: string): Promise<void> {
  await wsClient.rpc('chat_room.send', { chat_room_id: sessionId, message })
}

/** 手动压缩上下文（/compact） */
export async function compactSession(sessionId: string): Promise<void> {
  await wsClient.rpc('chat_room.compact', { chat_room_id: sessionId })
}

/** 权限规则快照（/permissions） */
export async function listPermissions(
  sessionId: string,
): Promise<Array<import('./types').PermissionRule>> {
  const r = await wsClient.rpc<{ rules: Array<import('./types').PermissionRule> }>(
    'chat_room.permissions',
    { chat_room_id: sessionId },
  )
  return r.rules ?? []
}

export async function resolvePermission(
  sessionId: string,
  decision: ApprovalDecision,
): Promise<void> {
  await wsClient.rpc('chat_room.resolve_permission', { chat_room_id: sessionId, decision })
}

// ─── 用户上下文 ───

export async function updateUserContext(
  sessionId: string,
  context: UserContextPayload,
): Promise<void> {
  await wsClient.rpc('chat_room.update_context', { chat_room_id: sessionId, context })
}
