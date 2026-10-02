/**
 * RpcClient — Node 侧 WS JSON-RPC 客户端
 *
 * 宿主持唯一一条到 daemon 的连接（所有 webview 的请求经它转发）。
 * 与 wem-web 的 WsClient 同语义：rpc 按 id 配对、notification 分发、
 * 指数退避重连。Node 22 起有全局 WebSocket，不再引 ws 包。
 */

type NotificationHandler = (params: unknown, method: string) => void
type StateHandler = (connected: boolean) => void

interface Pending {
  resolve: (value: unknown) => void
  reject: (error: Error) => void
}

export class RpcClient {
  private ws: WebSocket | null = null
  private nextId = 1
  private pending = new Map<number, Pending>()
  private handlers = new Set<NotificationHandler>()
  private stateHandlers = new Set<StateHandler>()
  private reconnectDelay = 1000
  private closed = false
  private readonly url: string

  constructor(url: string) {
    this.url = url
  }

  get connected(): boolean {
    return this.ws !== null && this.ws.readyState === WebSocket.OPEN
  }

  /** 建立连接（幂等；断线后按退避自动重连） */
  connect(): void {
    if (this.closed || this.ws) return
    this.openSocket()
  }

  private openSocket(): void {
    const ws = new WebSocket(this.url)
    this.ws = ws
    ws.onopen = () => {
      this.reconnectDelay = 1000
      this.emitState(true)
    }
    ws.onmessage = (e) => {
      if (typeof e.data === 'string') this.handleMessage(e.data)
    }
    ws.onclose = () => {
      this.ws = null
      this.emitState(false)
      // 在飞请求立即回错（与 wem-web 的语义一致）
      for (const p of this.pending.values()) p.reject(new Error('daemon 连接已断开'))
      this.pending.clear()
      if (!this.closed) {
        setTimeout(() => this.connect(), this.reconnectDelay)
        this.reconnectDelay = Math.min(this.reconnectDelay * 2, 10_000)
      }
    }
    ws.onerror = () => {
      /* onclose 会跟进；错误不单独上报 */
    }
  }

  private handleMessage(data: string): void {
    let msg: { id?: number; method?: string; params?: unknown; result?: unknown; error?: { code: number; message: string } }
    try {
      msg = JSON.parse(data)
    } catch {
      return
    }
    if (msg.id != null && msg.method == null) {
      const p = this.pending.get(msg.id)
      if (p) {
        this.pending.delete(msg.id)
        if (msg.error) p.reject(new Error(msg.error.message))
        else p.resolve(msg.result)
      }
    } else if (msg.method) {
      this.handlers.forEach((h) => {
        try {
          h(msg.params, msg.method!)
        } catch {
          /* 单个 handler 异常不影响其他 */
        }
      })
    }
  }

  rpc<T = unknown>(method: string, params?: unknown): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      if (!this.connected) {
        reject(new Error('daemon 未连接'))
        return
      }
      const id = this.nextId++
      this.pending.set(id, { resolve: resolve as (v: unknown) => void, reject })
      this.ws!.send(JSON.stringify({ jsonrpc: '2.0', id, method, params }))
    })
  }

  onNotification(handler: NotificationHandler): () => void {
    this.handlers.add(handler)
    return () => this.handlers.delete(handler)
  }

  onStateChange(handler: StateHandler): () => void {
    this.stateHandlers.add(handler)
    return () => this.stateHandlers.delete(handler)
  }

  private emitState(connected: boolean): void {
    this.stateHandlers.forEach((h) => h(connected))
  }

  close(): void {
    this.closed = true
    this.ws?.close()
    this.ws = null
  }
}
