type NotificationHandler = (params: unknown, method: string) => void

interface VsCodeApi {
  postMessage(message: unknown): void
}

declare function acquireVsCodeApi(): VsCodeApi

const vscode = acquireVsCodeApi()

interface Pending {
  resolve: (value: unknown) => void
  reject: (error: Error) => void
}

/** 发一条自定义的宿主消息（不走 RPC 通道的视图级请求：关闭面板等） */
export function postToHost(message: unknown): void {
  vscode.postMessage(message)
}

let nextRpcId = 1
const pending = new Map<number, Pending>()
const notificationHandlers = new Set<NotificationHandler>()

export interface HostState {
  workspace: string | null
  daemon: 'connecting' | 'connected' | 'disconnected'
  error?: string
}

let hostState: HostState = { workspace: null, daemon: 'connecting' }
const hostStateHandlers = new Set<(state: HostState) => void>()
const ideContextHandlers = new Set<(context: unknown) => void>()
const prefillHandlers = new Set<(text: string) => void>()
let connectPromise: Promise<void> | null = null

export function currentHostState(): HostState {
  return hostState
}

export function onHostState(handler: (state: HostState) => void): () => void {
  hostStateHandlers.add(handler)
  return () => hostStateHandlers.delete(handler)
}

export function onNotification(handler: NotificationHandler): () => void {
  notificationHandlers.add(handler)
  return () => notificationHandlers.delete(handler)
}

export function onIdeContext(handler: (context: unknown) => void): () => void {
  ideContextHandlers.add(handler)
  return () => ideContextHandlers.delete(handler)
}

export function onPrefill(handler: (text: string) => void): () => void {
  prefillHandlers.add(handler)
  return () => prefillHandlers.delete(handler)
}

function requestHostState(): void {
  vscode.postMessage({ kind: 'ready' })
}

export function connect(): Promise<void> {
  if (hostState.daemon === 'connected') return Promise.resolve()
  if (connectPromise) return connectPromise

  connectPromise = new Promise<void>((resolve) => {
    let attempts = 0
    requestHostState()
    const timer = setInterval(() => {
      attempts += 1
      requestHostState()
      if (hostState.daemon === 'connected' || attempts >= 20) {
        clearInterval(timer)
        connectPromise = null
        resolve()
      }
    }, 400)
  })
  return connectPromise
}

export function rpc<T = unknown>(method: string, params?: unknown): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const id = nextRpcId++
    const timer = setTimeout(() => {
      if (pending.delete(id)) reject(new Error('插件宿主响应超时'))
    }, 60_000)

    pending.set(id, {
      resolve: (value) => {
        clearTimeout(timer)
        resolve(value as T)
      },
      reject: (error) => {
        clearTimeout(timer)
        reject(error)
      },
    })

    vscode.postMessage({ kind: 'rpc', id, method, params })
  })
}

window.addEventListener('message', (event: MessageEvent) => {
  const message = event.data as {
    kind?: string
    id?: number
    result?: unknown
    error?: string
    method?: string
    params?: unknown
    state?: HostState
    context?: unknown
    text?: string
  }

  if (message.kind === 'rpc-result') {
    const item = message.id == null ? undefined : pending.get(message.id)
    if (!item) return
    pending.delete(message.id!)
    if (message.error) item.reject(new Error(message.error))
    else item.resolve(message.result)
    return
  }

  if (message.kind === 'notification') {
    for (const handler of notificationHandlers) {
      try {
        handler(message.params, message.method ?? '')
      } catch {
        // A subscriber must not break the webview message loop.
      }
    }
    return
  }

  if (message.kind === 'host') {
    hostState = message.state ?? hostState
    for (const handler of hostStateHandlers) handler(hostState)
  }

  if (message.kind === 'ide-context') {
    for (const handler of ideContextHandlers) handler(message.context)
    return
  }

  if (message.kind === 'prefill') {
    for (const handler of prefillHandlers) handler(message.text ?? '')
  }
})
