import { rpc } from './bridge'
import type {
  ApprovalDecision,
  QuestionAnswer,
  SessionMessage,
  SessionSummary,
} from './types'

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
}): Promise<string> {
  const result = await rpc<{ session_id: string }>('sessions.create', {
    working_dir: input.workspace,
    model: input.model,
    thinking: input.thinking ?? undefined,
  })
  return result.session_id
}

export async function getSessionHistory(
  sessionId: string,
): Promise<{ messages: SessionMessage[]; model: string }> {
  const result = await rpc<{
    messages?: SessionMessage[]
    config?: { model?: string }
  }>('sessions.get', {
    session_id: sessionId,
  })
  return {
    messages: result.messages ?? [],
    model: result.config?.model ?? '',
  }
}

export async function destroySession(sessionId: string): Promise<void> {
  await rpc('sessions.destroy', { session_id: sessionId })
}

export async function sendMessage(
  sessionId: string,
  message: string,
): Promise<void> {
  await rpc('session.send', { session_id: sessionId, message })
}

export async function abortSession(sessionId: string): Promise<void> {
  await rpc('session.abort', { session_id: sessionId })
}

export async function compactSession(sessionId: string): Promise<void> {
  await rpc('session.compact', { session_id: sessionId })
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
