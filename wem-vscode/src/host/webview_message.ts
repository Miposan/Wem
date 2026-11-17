/**
 * webview → 宿主消息的公共部分：RPC 白名单转发 + 宿主状态形状。
 *
 * 对话视图（WebviewView）与设置面板（WebviewPanel）共用同一条通道，
 * 只有「视图自己的动作」（选文件、打开文件、关闭面板）留在各自 provider。
 */
import type { RpcClient } from '../rpc'

/** RPC 白名单前缀（挡 webview 被注入后乱调）；daemon 侧的安全设计另计 */
const ALLOWED_PREFIXES = [
  'sessions.',
  'session.',
  'agent.',
  'server.',
  'settings.',
  'documents.',
  'blocks.',
]

/** 转发用到的消息字段（webview 发来的 {kind:'rpc'} 原样带这三个） */
export interface RpcMessage {
  id?: number
  method?: string
  params?: unknown
}

/** 宿主状态（连接情况 + 工作区）：两个视图同一形状，前端 bridge 只认这一份 */
export interface HostState {
  workspace: string | null
  daemon: 'connecting' | 'connected' | 'disconnected'
  error?: string
}

export function hostState(
  connected: boolean,
  workspace: string | null,
  error?: string,
): HostState {
  return {
    workspace,
    daemon: connected ? 'connected' : 'disconnected',
    error: connected ? undefined : error,
  }
}

/** 转发一条 daemon RPC；结果或错误按 {kind:'rpc-result'} 回到 webview */
export async function forwardRpc(
  msg: RpcMessage,
  rpc: RpcClient,
  post: (message: unknown) => void,
): Promise<void> {
  const method = msg.method ?? ''
  if (!ALLOWED_PREFIXES.some((prefix) => method.startsWith(prefix))) {
    post({ kind: 'rpc-result', id: msg.id, error: `RPC 方法不允许：${method}` })
    return
  }
  try {
    post({ kind: 'rpc-result', id: msg.id, result: await rpc.rpc(method, msg.params) })
  } catch (e) {
    post({ kind: 'rpc-result', id: msg.id, error: e instanceof Error ? e.message : String(e) })
  }
}