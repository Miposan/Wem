/**
 * WebSocket + JSON-RPC 2.0 client
 *
 * 连接 wem-daemon 的 /ws 端点，提供：
 * - `rpc(method, params)`：发 JSON-RPC 请求，按 id 匹配响应，返回 Promise
 * - `onAgentEvent(handler)`：订阅 server 推送的 agent 流式 notification（AgentEvent）
 * - 自动重连
 *
 * 这是前端从 HTTP/axios 迁移到 WebSocket+JSON-RPC 的基础设施。
 * 对应后端 `wem-daemon/src/ws.rs` + `jsonrpc.rs`。
 */

// ─── JSON-RPC 2.0 协议类型 ─────────────────────────────────────

type RpcId = number | string

interface RpcRequest {
  jsonrpc: '2.0'
  id: RpcId
  method: string
  params?: unknown
}

interface RpcNotification {
  jsonrpc: '2.0'
  method: string
  params?: unknown
}

interface RpcResponse {
  jsonrpc: '2.0'
  id: RpcId
  result?: unknown
  error?: { code: number; message: string; data?: unknown }
}

type IncomingMessage = RpcResponse | RpcNotification

// ─── 错误 ──────────────────────────────────────────────────────

export class RpcError extends Error {
  /** JSON-RPC 错误码（如 -32601 method_not_found / -32001 not_found） */
  public code: number
  constructor(code: number, message: string) {
    super(message)
    this.name = 'RpcError'
    this.code = code
  }
}

// ─── notification 处理器 ──────────────────────────────────────
//
// 后端通过 notification 推送业务事件（agent.event / document.* / block.* 等）。
// 具体事件结构由业务层（api/types.ts 的 AgentEvent 等）定义，这里只透传 unknown。
// 注意：AgentEvent 是内部标记序列化 `{"type":"..."}`，见 api/types.ts。

type NotificationHandler = (params: unknown, method: string) => void

// ─── WS client ─────────────────────────────────────────────────

interface Pending {
  resolve: (value: unknown) => void
  reject: (error: Error) => void
}

export class WsClient {
  private ws: WebSocket | null = null
  private nextId = 1
  private pending = new Map<RpcId, Pending>()
  private agentHandlers = new Set<NotificationHandler>()
  private readonly url: string
  private reconnectDelay = 1000
  private shouldReconnect = true
  private connectPromise: Promise<void> | null = null

  constructor(url: string) {
    this.url = url
  }

  /** 建立连接（幂等，并发调用复用同一 Promise；已建立则不再另开 socket）。 */
  connect(): Promise<void> {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) return Promise.resolve()
    if (this.connectPromise) return this.connectPromise
    this.connectPromise = this.doConnect()
    return this.connectPromise
  }

  private doConnect(): Promise<void> {
    // daemon 校验回环绑定与握手 Origin；Electron 主进程负责规范化生产页面的 Origin
    return this.openSocket(this.url)
  }

  /** 建立实际连接并挂事件（resolve 在 onopen，reject 在 onerror） */
  private openSocket(url: string): Promise<void> {
    return new Promise((resolve, reject) => {
      const ws = new WebSocket(url)
      this.ws = ws
      ws.onopen = () => {
        this.reconnectDelay = 1000
        this.connectPromise = null
        resolve()
      }
      ws.onmessage = (e) => {
        if (typeof e.data === 'string') this.handleMessage(e.data)
      }
      ws.onclose = () => {
        this.ws = null
        this.connectPromise = null
        // 拒绝所有 pending（连接断了）
        for (const p of this.pending.values()) p.reject(new Error('连接已关闭'))
        this.pending.clear()
        if (this.shouldReconnect) {
          setTimeout(() => this.connect().catch(() => {}), this.reconnectDelay)
          this.reconnectDelay = Math.min(this.reconnectDelay * 2, 10_000)
        }
      }
      ws.onerror = () => reject(new Error(`WS 连接失败: ${url}`))
    })
  }

  private handleMessage(data: string) {
    let msg: IncomingMessage
    try {
      msg = JSON.parse(data)
    } catch {
      return
    }
    if ('id' in msg && msg.id != null && !('method' in msg)) {
      // 响应：按 id 匹配 pending
      const p = this.pending.get(msg.id)
      if (p) {
        this.pending.delete(msg.id)
        if (msg.error) p.reject(new RpcError(msg.error.code, msg.error.message))
        else p.resolve(msg.result)
      }
    } else if ('method' in msg) {
      // 通知：分发到 agent 处理器
      this.agentHandlers.forEach((h) => {
        try {
          h(msg.params, msg.method)
        } catch {
          /* 单个 handler 异常不影响其他 */
        }
      })
    }
  }

  /** 发 JSON-RPC 请求，返回结果。 */
  rpc<T = unknown>(method: string, params?: unknown): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      if (!this.ws || this.ws.readyState !== WebSocket.OPEN) {
        reject(new Error('WS 未连接'))
        return
      }
      const id = this.nextId++
      this.pending.set(id, {
        resolve: (v) => resolve(v as T),
        reject,
      })
      const req: RpcRequest = { jsonrpc: '2.0', id, method, params }
      this.ws.send(JSON.stringify(req))
    })
  }

  /**
   * 订阅所有 notification（底层，收所有 method：agent.event / document / block 等）。
   * 名字历史遗留（原 agent 专用），实际收全部。上层用 onNotification(method, handler) 过滤。
   */
  onAgentEvent(handler: NotificationHandler): () => void {
    this.agentHandlers.add(handler)
    return () => this.agentHandlers.delete(handler)
  }

  /** 订阅 notification（method 过滤）。返回取消订阅。用于 knowledge 变更广播。 */
  onNotification(method: string, handler: (params: unknown) => void): () => void {
    const h: NotificationHandler = (_params, m) => {
      if (m === method) handler(_params)
    }
    return this.onAgentEvent(h)
  }
}

// ─── 单例（连本地 daemon /ws）──────────────────────────────────
//
// 端口来自主进程（preload 暴露的 window.wemDaemonPort）：端口的唯一决定者是
// 主进程——它知道本次拉起的是哪个构建的 daemon（开发构建 6810、生产 6809），
// 也负责给握手补 Origin。构建期不再烘死一份，否则 dev/prod 会各存一份会分叉的
// 事实。纯浏览器调试（没有 preload，走 vite dev server）退回页面同源 /ws，
// 由 dev 代理转到同一个端口。

declare global {
  interface Window {
    /** 主进程的 daemon 端口（preload 注入；非 Electron 环境没有） */
    wemDaemonPort?: number
  }
}

/** daemon 的 HTTP 根。和 WebSocket 用同一个端口；纯浏览器调试时走页面同源，由开发代理转过去。 */
export function daemonHttpBase(): string {
  const port = window.wemDaemonPort
  if (port) return `http://127.0.0.1:${port}`
  return `${location.protocol}//${location.host}`
}

function buildWsUrl(): string {
  return `${daemonHttpBase().replace(/^http/, 'ws')}/ws`
}

export const wsClient = new WsClient(buildWsUrl())
