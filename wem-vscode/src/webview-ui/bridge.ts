/**
 * bridge — webview 侧的宿主桥（构建期替换 `@/api/ws`，见 vite.config.ts）
 *
 * 两件事：
 * 1. 传输替换：与 wem-web 的 WsClient 同接口（connect / rpc / onNotification），
 *    消息经 postMessage 到宿主、由宿主转发 daemon——共享代码对传输零感知
 * 2. electronFS 注入：wem-web 的 @ 文件候选与「+」选择器走 api/fs 的
 *    window.electronFS 接缝——这里实现为宿主消息（readdir → daemon 的
 *    session.list_files；showOpenDialog → 宿主文件对话框），ChatView 零改动
 *
 * 消息形状对齐 01-架构.md：rpc / rpc-result / notification / host /
 * ide-context / prefill / pick-result。
 */

interface VsCodeApi {
  postMessage(msg: unknown): void
}

declare function acquireVsCodeApi(): VsCodeApi

const vscode = acquireVsCodeApi()

// ─── 请求配对 ──────────────────────────────────────────────────

let nextId = 1
const pending = new Map<number, { resolve: (v: unknown) => void; reject: (e: Error) => void }>()

export class RpcError extends Error {
  code: number
  constructor(code: number, message: string) {
    super(message)
    this.name = 'RpcError'
    this.code = code
  }
}

export function rpc<T = unknown>(method: string, params?: unknown): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const id = nextId++
    // 宿主无响应兜底（60s；正常路径由宿主 rpc-result 收口）
    const timer = setTimeout(() => {
      if (pending.delete(id)) reject(new Error('宿主响应超时'))
    }, 60_000)
    pending.set(id, {
      resolve: (v) => {
        clearTimeout(timer)
        resolve(v as T)
      },
      reject: (e) => {
        clearTimeout(timer)
        reject(e)
      },
    })
    vscode.postMessage({ kind: 'rpc', id, method, params })
  })
}

// ─── 通知分发（同 wem-web WsClient 的订阅面）────────────────────

type NotificationHandler = (params: unknown, method: string) => void
const handlers = new Set<NotificationHandler>()

function onNotification(method: string, handler: (params: unknown) => void): () => void {
  const h: NotificationHandler = (params, m) => {
    if (m === method) handler(params)
  }
  handlers.add(h)
  return () => handlers.delete(h)
}

function onAgentEvent(handler: NotificationHandler): () => void {
  handlers.add(handler)
  return () => handlers.delete(handler)
}

// ─── 宿主状态 ──────────────────────────────────────────────────

export interface HostState {
  workspace: string | null
  daemon: 'connecting' | 'connected' | 'disconnected'
  error?: string
}

let hostState: HostState = { workspace: null, daemon: 'connecting' }
const stateHandlers = new Set<(s: HostState) => void>()
let readyResolvers: Array<() => void> = []

export function currentHostState(): HostState {
  return hostState
}

export function onHostState(handler: (s: HostState) => void): () => void {
  stateHandlers.add(handler)
  return () => stateHandlers.delete(handler)
}

/** 与 wem-web 的 wsClient.connect 同接口：等宿主连上 daemon（5s 超时放行） */
async function connect(): Promise<void> {
  vscode.postMessage({ kind: 'ready' })
  if (hostState.daemon === 'connected') return
  await new Promise<void>((resolve) => {
    const timer = setTimeout(finish, 5000)
    function finish(): void {
      clearTimeout(timer)
      readyResolvers = readyResolvers.filter((r) => r !== finish)
      resolve()
    }
    readyResolvers.push(finish)
  })
}

// ─── ide-context / prefill 订阅（ChatApp 用）────────────────────

const ideHandlers = new Set<(ctx: unknown) => void>()
const prefillHandlers = new Set<(text: string) => void>()

export function onIdeContext(handler: (ctx: unknown) => void): () => void {
  ideHandlers.add(handler)
  return () => ideHandlers.delete(handler)
}

export function onPrefill(handler: (text: string) => void): () => void {
  prefillHandlers.add(handler)
  return () => prefillHandlers.delete(handler)
}

// ─── 宿主消息入口 ──────────────────────────────────────────────

window.addEventListener('message', (e: MessageEvent) => {
  const msg = e.data as {
    kind?: string
    id?: number
    result?: unknown
    error?: string
    method?: string
    params?: unknown
    state?: HostState
    context?: unknown
    text?: string
    path?: string | null
  }
  switch (msg.kind) {
    case 'rpc-result': {
      const p = msg.id != null ? pending.get(msg.id) : undefined
      if (p) {
        pending.delete(msg.id!)
        if (msg.error) p.reject(new Error(msg.error))
        else p.resolve(msg.result)
      }
      break
    }
    case 'notification':
      handlers.forEach((h) => {
        try {
          h(msg.params, msg.method ?? '')
        } catch {
          /* 单个 handler 异常不影响其他 */
        }
      })
      break
    case 'host':
      hostState = msg.state ?? hostState
      if (hostState.daemon === 'connected') {
        readyResolvers.forEach((r) => r())
        readyResolvers = []
      }
      stateHandlers.forEach((h) => h(hostState))
      break
    case 'ide-context':
      ideHandlers.forEach((h) => h(msg.context))
      break
    case 'prefill':
      prefillHandlers.forEach((h) => h(msg.text ?? ''))
      break
    case 'pick-result': {
      const p = msg.id != null ? pending.get(msg.id) : undefined
      if (p) {
        pending.delete(msg.id!)
        p.resolve({ path: msg.path ?? null })
      }
      break
    }
  }
})

// ─── electronFS 注入（wem-web api/fs 的既有接缝）────────────────
//
// readdir 需要会话寻址（daemon 的 list_files 按会话定工作目录）——
// ChatApp 在会话就绪/切换时经 setSessionId 同步。

let sessionId: string | null = null

export function setSessionId(id: string | null): void {
  sessionId = id
}

interface FsDirEntry {
  name: string
  path: string
  isDirectory: boolean
  isFile: boolean
}

function pickPath(): Promise<string | null> {
  return new Promise((resolve) => {
    const id = nextId++
    const timer = setTimeout(() => {
      if (pending.delete(id)) resolve(null)
    }, 120_000)
    pending.set(id, {
      resolve: (v) => {
        clearTimeout(timer)
        // 宿主回 {kind:'pick-result', id, path}：resolve 的是 rpc-result 面——
        // pick 走独立 kind，这里用 pending 槽兼容两种回执
        resolve((v as { path?: string | null }).path ?? null)
      },
      reject: () => {
        clearTimeout(timer)
        resolve(null)
      },
    })
    vscode.postMessage({ kind: 'pickPath', id })
  })
}

;(window as unknown as { electronFS?: unknown }).electronFS = {
  readdir: async (dir: string): Promise<FsDirEntry[]> => {
    if (!sessionId) return []
    const r = await rpc<{ entries: Array<{ name: string; path: string; is_directory: boolean; is_file: boolean }> }>(
      'session.list_files',
      { session_id: sessionId, dir },
    )
    return r.entries.map((e) => ({
      name: e.name,
      path: e.path,
      isDirectory: e.is_directory,
      isFile: e.is_file,
    }))
  },
  readFile: async (): Promise<string> => {
    throw new Error('webview 不支持 readFile')
  },
  stat: async (): Promise<never> => {
    throw new Error('webview 不支持 stat')
  },
  showOpenDialog: (): Promise<string | null> => pickPath(),
}

// ─── 导出（对齐 wem-web ws.ts 的消费面）────────────────────────

export const wsClient = { connect, rpc, onNotification, onAgentEvent }
