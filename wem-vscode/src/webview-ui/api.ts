import { rpc } from './bridge'
import type {
  ApprovalDecision,
  QuestionAnswer,
  SessionSummary,
} from './types'
import type { AgentSnapshot } from './generated/AgentSnapshot'
import type { ContextSnapshot } from './generated/ContextSnapshot'
import type { CreatedSession } from './generated/CreatedSession'
import type { ModelList } from './generated/ModelList'
import type { SessionList } from './generated/SessionList'
import type { SessionSnapshot } from './generated/SessionSnapshot'
import { rpcMethods } from './generated/rpcMethods'

/**
 * 模型下拉的两样东西：协议给的名单，和界面要显示为当前值的那一个
 *（协议默认值为空时退回第一个）。
 */
export interface ModelChoices {
  models: string[]
  defaultModel: string
}

export async function listModels(): Promise<ModelChoices> {
  const result = await rpc<ModelList>('agent.model.list')
  const models = result.models ?? []
  return { models, defaultModel: result.default_model ?? models[0] ?? '' }
}

export async function listSessions(folder: string): Promise<SessionSummary[]> {
  const result = await rpc<SessionList>('sessions.list', {
    folder,
  })
  return (result.sessions ?? []).filter((session) => session.folder)
}

export async function createSession(input: {
  folder: string
  model?: string
  thinking?: string | null
  enabledSources?: string[]
}): Promise<string> {
  const result = await rpc<CreatedSession>(rpcMethods.sessions_create, {
    folder: input.folder,
    model: input.model,
    thinking: input.thinking ?? undefined,
    enabled_sources: input.enabledSources,
  })
  return result.session_id
}

export async function subscribeSession(sessionId: string): Promise<SessionSnapshot> {
  return rpc<SessionSnapshot>(rpcMethods.session_subscribe, { session_id: sessionId })
}

export async function subscribeAgent(
  sessionId: string,
  agentId: string,
  cursor?: string,
  limit = 100,
): Promise<AgentSnapshot> {
  return rpc<AgentSnapshot>(rpcMethods.agent_subscribe, {
    session_id: sessionId,
    agent_id: agentId,
    cursor,
    limit,
  })
}

/** 退订会话：停掉 daemon 侧为这条连接转发的名册与主 agent 事件。订阅归连接、不随视图释放 */
export async function unsubscribeSession(sessionId: string): Promise<void> {
  await rpc(rpcMethods.session_unsubscribe, { session_id: sessionId })
}

/** 退订单个成员的事件流（选中成员切走之后） */
export async function unsubscribeAgent(sessionId: string, agentId: string): Promise<void> {
  await rpc(rpcMethods.agent_unsubscribe, { session_id: sessionId, agent_id: agentId })
}

export async function destroySession(sessionId: string): Promise<void> {
  await rpc('sessions.destroy', { session_id: sessionId })
}

export async function sendMessage(
  sessionId: string,
  message: string,
): Promise<void> {
  await rpc(rpcMethods.session_send, { session_id: sessionId, message })
}

export async function sendSubAgentMessage(
  sessionId: string,
  agentId: string,
  message: string,
): Promise<void> {
  await rpc(rpcMethods.session_send_to_sub_agent, {
    session_id: sessionId,
    agent_id: agentId,
    message,
  })
}

export async function cancelAgent(sessionId: string, agentId: string): Promise<void> {
  await rpc(rpcMethods.agent_cancel, { session_id: sessionId, agent_id: agentId })
}

export async function abortSession(sessionId: string): Promise<void> {
  await rpc('session.abort', { session_id: sessionId })
}

export async function compactSession(sessionId: string): Promise<void> {
  await rpc(rpcMethods.session_compact, { session_id: sessionId })
}

/** 取某个 agent「下一次 Step 将使用的上下文」快照（只读观测，不推进会话）。 */
export async function fetchContext(
  sessionId: string,
  agentId: string,
): Promise<ContextSnapshot> {
  return rpc<ContextSnapshot>(rpcMethods.agent_context, {
    session_id: sessionId,
    agent_id: agentId,
  })
}

export async function resolveApproval(
  sessionId: string,
  approvalId: string,
  decision: ApprovalDecision,
): Promise<void> {
  await rpc('session.resolve_permission', {
    session_id: sessionId,
    approval_id: approvalId,
    decision,
  })
}

export async function resolveQuestions(
  sessionId: string,
  answers: QuestionAnswer[],
): Promise<void> {
  await rpc('session.resolve_question', {
    session_id: sessionId,
    answers,
  })
}

export async function updateSessionModel(input: {
  sessionId: string
  model?: string
  thinking?: string | null
}): Promise<void> {
  await rpc('sessions.set_model', {
    session_id: input.sessionId,
    model: input.model,
    thinking: input.thinking,
  })
}

export async function updateIdeContext(
  sessionId: string,
  ideContext: string,
): Promise<void> {
  await rpc('session.update_context', {
    session_id: sessionId,
    context: { ide_context: ideContext },
  })
}
