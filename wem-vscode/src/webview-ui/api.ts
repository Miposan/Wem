import { rpc } from './bridge'
import type {
  ApprovalDecision,
  QuestionAnswer,
  SessionSummary,
} from './types'
import type { AgentSnapshot } from './generated/AgentSnapshot'
import type { ContextSnapshot } from './generated/ContextSnapshot'
import type { SessionSnapshot } from './generated/SessionSnapshot'
import { rpcMethods } from './generated/rpcMethods'

export interface ModelList {
  models: string[]
  defaultModel: string
}

export async function listModels(): Promise<ModelList> {
  const result = await rpc<{ models?: string[]; default_model?: string }>(
    'agent.model.list',
  )
  const models = result.models ?? []
  return { models, defaultModel: result.default_model ?? models[0] ?? '' }
}

export async function listSessions(workspace: string): Promise<SessionSummary[]> {
  const result = await rpc<{ sessions?: SessionSummary[] }>('sessions.list', {
    workspace,
  })
  return (result.sessions ?? []).filter((session) => session.workspace)
}

export async function createSession(input: {
  workspace: string
  model?: string
  thinking?: string | null
  enabledSources?: string[]
}): Promise<string> {
  const result = await rpc<{ session_id: string }>(rpcMethods.sessions_create, {
    working_dir: input.workspace,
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
