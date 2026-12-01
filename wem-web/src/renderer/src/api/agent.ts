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
  QuestionAnswer,
  SessionSummary,
} from './types'
import type { AgentSnapshot } from './generated/AgentSnapshot'
import type { CreatedSession } from './generated/CreatedSession'
import type { McpServerConfig } from './generated/McpServerConfig'
import type { McpStatus } from './generated/McpStatus'
import type { ModelList } from './generated/ModelList'
import type { ProviderModels } from './generated/ProviderModels'
import type { SessionList } from './generated/SessionList'
import type { SessionSnapshot } from './generated/SessionSnapshot'
import { rpcMethods } from './generated/rpcMethods'
import { adoptSnapshot, cursorOf } from './resume'

/** 协议里主 agent 固定叫 main */
const MAIN_AGENT = 'main'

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

// ─── 模型配置读写（设置界面表单） ───

/** 单个模型条目：字符串形态或带 vision/ctx 声明的对象形态（与后端 ModelInfo 同构） */
export type ModelEntry = string | { id: string; vision?: boolean; ctx?: number }

export interface ProviderConfig {
  id: string
  name?: string
  base_url?: string
  wire?: 'chat' | 'anthropic_messages' | 'responses'
  /** 打码值（***尾4）表示「已设置，未修改」；空串 = 清除；其他 = 新 key */
  api_key?: string
  /** 环境变量名（高级用法：key 不落盘，从环境变量读） */
  env_key?: string
  models?: ModelEntry[]
}

export interface AgentSettingsForm {
  default_model?: string
  max_tokens?: number
  providers: ProviderConfig[]
  /** MCP server 列表（设置 → MCP 表单管理；这里只为读回时带上） */
  mcp_servers?: McpServerConfig[]
}

/** 读模型配置（api_key 已打码） */
export async function readAgentSettings(): Promise<AgentSettingsForm> {
  const r = await wsClient.rpc<{ agent: AgentSettingsForm }>('agent.config.read')
  return r.agent ?? { providers: [] }
}

/**
 * 保存模型配置（合并语义：只写 providers / default_model / max_tokens，
 * wem.json 里其他内容不动）。保存即热重载，下一轮对话生效；
 * 配置错误在这里直接抛出（表单当场显示）。
 *
 * 只发这三个字段：readAgentSettings 读回来的整段里还有 mcp_servers、hooks
 * 等别的东西，原样回传会让「保存模型配置」顺带改写别的段的管理权
 */
export async function writeAgentSettings(agent: AgentSettingsForm): Promise<void> {
  await wsClient.rpc('agent.config.write', {
    agent: {
      providers: agent.providers,
      default_model: agent.default_model,
      max_tokens: agent.max_tokens,
    },
  })
}

// ─── MCP server 配置（设置 → MCP）──────────────────────────────

/** 读 MCP server 列表（agent.config.read 的 mcp_servers 一节） */
export async function readMcpServers(): Promise<McpServerConfig[]> {
  const agent = await readAgentSettings()
  return agent.mcp_servers ?? []
}

/**
 * 保存 MCP server 列表：只写 agent.mcp_servers 这一节，wem.json 其余内容不动。
 * 保存即热重载（新加的连上、删掉的断开、改了配置的重连），不用重启；
 * 名字/形态/url/头名不合法时 daemon 在落盘前就拒，错误在这里抛给表单
 */
export async function writeMcpServers(servers: McpServerConfig[]): Promise<void> {
  await wsClient.rpc(rpcMethods.agent_config_write, { agent: { mcp_servers: servers } })
}

/** MCP server 最近一次连不上的原因（键是 server 名；没有条目 = 这个 server 正常） */
export async function readMcpStatus(): Promise<Record<string, string>> {
  const r = await wsClient.rpc<McpStatus>(rpcMethods.agent_mcp_status)
  return r.failures ?? {}
}

export async function listModels(): Promise<string[]> {
  const r = await wsClient.rpc<ModelList>('agent.model.list')
  return r.models ?? []
}

/**
 * 从服务商拉取可用模型列表（服务端用表单当前的地址/协议探测，key 的
 * 打码值还原成已保存真值）。拉取成功 = 地址和 key 都配对了（兼作连接
 * 测试），失败抛人话错误给表单显示。
 */
export async function listProviderModels(
  provider: Pick<ProviderConfig, 'id' | 'wire' | 'base_url' | 'api_key'>,
): Promise<string[]> {
  const r = await wsClient.rpc<ProviderModels>('agent.provider.models', { provider })
  return r.models ?? []
}

/**
 * 更新会话模型设置（一个 RPC 两个可选维度：模型与思考档位，
 * 至少传一个）。thinking 传 null = 恢复端点默认。运行时覆盖，
 * daemon 重启后回到会话创建快照。
 */
export async function setSessionModel(
  sessionId: string,
  settings: { model?: string; thinking?: string | null },
): Promise<void> {
  await wsClient.rpc('sessions.set_model', { session_id: sessionId, ...settings })
}

// ─── Session API ───

export interface CreateSessionOpts {
  model?: string
  temperature?: number
  systemPrompt?: string
  /** 会话归属的文件夹（绝对路径；不给 = 不归属任何文件夹，也就是全局助手） */
  folder?: string
  allowedTools?: string[]
  enabledSources?: string[]
  /** true = 全局助手会话（folder 归 NULL；锚点由 daemon 填 ~/.wem/workspace） */
  global?: boolean
  /** 思考档位（off/low/medium/high；缺省 = 端点默认） */
  thinking?: string
}

/** 创建会话（后端返回 session_id；权限模式恒为 bypass，不再下发） */
export async function createSession(opts?: CreateSessionOpts): Promise<{ sessionId: string }> {
  const r = await wsClient.rpc<CreatedSession>(rpcMethods.sessions_create, {
    model: opts?.model,
    temperature: opts?.temperature,
    system_prompt: opts?.systemPrompt,
    folder: opts?.folder,
    allowed_tools: opts?.allowedTools,
    enabled_sources: opts?.enabledSources,
    global: opts?.global,
    thinking: opts?.thinking,
  })
  return { sessionId: r.session_id }
}

export async function destroySession(id: string): Promise<void> {
  await wsClient.rpc('sessions.destroy', { session_id: id })
}

/** 会话摘要列表（folder 过滤：传文件夹只看该文件夹；缺省全部） */
export async function listSessionSummaries(folder?: string): Promise<SessionSummary[]> {
  const r = await wsClient.rpc<SessionList>(rpcMethods.sessions_list, {
    folder: folder || undefined,
  })
  return r.sessions ?? []
}

/** 文件夹聚合列表（folders.list：按最近活跃倒序） */
export async function listFolders(): Promise<
  Array<import('./types').FolderSummary>
> {
  const r = await wsClient.rpc<{ folders: Array<import('./types').FolderSummary> }>(
    rpcMethods.folders_list,
  )
  return r.folders ?? []
}

/** 建立 Session 订阅并取快照。带上「看到第几条了」：内核补得上就接着补发 */
export async function subscribeSession(id: string): Promise<SessionSnapshot> {
  const snapshot = await wsClient.rpc<SessionSnapshot>(rpcMethods.session_subscribe, {
    session_id: id,
    since: cursorOf(id, MAIN_AGENT),
  })
  adoptSnapshot(id, MAIN_AGENT, snapshot.main_agent)
  return snapshot
}

export async function subscribeAgent(
  sessionId: string,
  agentId: string,
  cursor?: string,
  limit = 100,
): Promise<AgentSnapshot> {
  const snapshot = await wsClient.rpc<AgentSnapshot>(rpcMethods.agent_subscribe, {
    session_id: sessionId,
    agent_id: agentId,
    cursor,
    limit,
    since: cursorOf(sessionId, agentId),
  })
  adoptSnapshot(sessionId, agentId, snapshot)
  return snapshot
}

/** 退订会话：停掉 daemon 侧为这条连接转发的名册与主 agent 事件。订阅归连接、不随视图释放 */
export async function unsubscribeSession(sessionId: string): Promise<void> {
  await wsClient.rpc(rpcMethods.session_unsubscribe, { session_id: sessionId })
}

/** 退订单个成员的事件流（选中成员切走之后） */
export async function unsubscribeAgent(sessionId: string, agentId: string): Promise<void> {
  await wsClient.rpc(rpcMethods.agent_unsubscribe, { session_id: sessionId, agent_id: agentId })
}

// ─── Chat ───

export async function abortSession(sessionId: string): Promise<void> {
  await wsClient.rpc('session.abort', { session_id: sessionId })
}

/** 发消息（事件经常驻 agent.event 订阅消费；request_id 缺省走无幂等路径） */
export async function sendMessage(sessionId: string, message: string): Promise<void> {
  await wsClient.rpc(rpcMethods.session_send, { session_id: sessionId, message })
}

export async function sendSubAgentMessage(
  sessionId: string,
  agentId: string,
  message: string,
): Promise<void> {
  await wsClient.rpc(rpcMethods.session_send_to_sub_agent, {
    session_id: sessionId,
    agent_id: agentId,
    message,
  })
}

export async function cancelAgent(sessionId: string, agentId: string): Promise<void> {
  await wsClient.rpc(rpcMethods.agent_cancel, { session_id: sessionId, agent_id: agentId })
}

/** 手动压缩上下文（/compact） */
export async function compactSession(sessionId: string): Promise<void> {
  await wsClient.rpc('session.compact', { session_id: sessionId })
}

/** 权限规则快照（/permissions） */
export async function listPermissions(
  sessionId: string,
): Promise<Array<import('./types').PermissionRule>> {
  const r = await wsClient.rpc<{ rules: Array<import('./types').PermissionRule> }>(
    'session.permissions',
    { session_id: sessionId },
  )
  return r.rules ?? []
}

export async function resolvePermission(
  sessionId: string,
  approvalId: string,
  decision: ApprovalDecision,
): Promise<void> {
  await wsClient.rpc('session.resolve_permission', {
    session_id: sessionId,
    approval_id: approvalId,
    decision,
  })
}

export async function resolveQuestions(
  sessionId: string,
  answers: QuestionAnswer[] | null,
): Promise<void> {
  await wsClient.rpc(rpcMethods.session_resolve_question, {
    session_id: sessionId,
    answers,
  })
}

