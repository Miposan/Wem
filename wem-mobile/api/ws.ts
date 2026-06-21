/**
 * WebSocket + JSON-RPC client (React Native)
 *
 * RN 内置全局 WebSocket。URL 用 Platform 区分（android 模拟器 10.0.2.2 / ios localhost）。
 * 对应后端 wem-daemon /ws。
 */

import { Platform } from 'react-native'

type RpcId = number | string

interface RpcResponse {
  jsonrpc: '2.0'
  id: RpcId
  result?: unknown
  error?: { code: number; message: string }
}

export class RpcError extends Error {
  code: number
  constructor(code: number, message: string) {
    super(message)
    this.name = 'RpcError'
    this.code = code
  }
}

export type AgentEvent = { [key: string]: unknown }
type AgentHandler = (event: AgentEvent, method: string) => void

interface Pending {
  resolve: (v: unknown) => void
  reject: (e: Error) => void
}

function wsBaseUrl(): string {
  if (Platform.OS === 'android') return 'ws://10.0.2.2:6809/ws'
  return 'ws://localhost:6809/ws'
}

export class WsClient {
  private ws: WebSocket | null = null
  private nextId = 1
  private pending = new Map<RpcId, Pending>()
  private handlers = new Set<AgentHandler>()
  private connectPromise: Promise<void> | null = null
  private reconnectDelay = 1000

  connect(): Promise<void> {
    if (this.connectPromise) return this.connectPromise
    this.connectPromise = this.doConnect()
    return this.connectPromise
  }

  private doConnect(): Promise<void> {
    return new Promise((resolve, reject) => {
      const ws = new WebSocket(wsBaseUrl())
      this.ws = ws
      ws.onopen = () => {
        this.reconnectDelay = 1000
        this.connectPromise = null
        resolve()
      }
      ws.onmessage = (e: WebSocketMessageEvent) => {
        if (typeof e.data === 'string') this.handle(e.data)
      }
      ws.onclose = () => {
        this.ws = null
        this.connectPromise = null
        for (const p of this.pending.values()) p.reject(new Error('连接已关闭'))
        this.pending.clear()
        setTimeout(() => this.connect().catch(() => {}), this.reconnectDelay)
        this.reconnectDelay = Math.min(this.reconnectDelay * 2, 10_000)
      }
      ws.onerror = () => reject(new Error('WS 连接失败'))
    })
  }

  private handle(data: string) {
    let msg: RpcResponse | { method: string; params?: unknown }
    try {
      msg = JSON.parse(data)
    } catch {
      return
    }
    if ('id' in msg && msg.id != null && !('method' in msg)) {
      const p = this.pending.get((msg as RpcResponse).id)
      if (p) {
        this.pending.delete((msg as RpcResponse).id)
        const r = msg as RpcResponse
        if (r.error) p.reject(new RpcError(r.error.code, r.error.message))
        else p.resolve(r.result)
      }
    } else if ('method' in msg) {
      this.handlers.forEach((h) => {
        try {
          h((msg as { params?: unknown }).params as AgentEvent, (msg as { method: string }).method)
        } catch {}
      })
    }
  }

  rpc<T = unknown>(method: string, params?: unknown): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      if (!this.ws || this.ws.readyState !== WebSocket.OPEN) {
        reject(new Error('WS 未连接'))
        return
      }
      const id = this.nextId++
      this.pending.set(id, { resolve: (v) => resolve(v as T), reject })
      this.ws.send(JSON.stringify({ jsonrpc: '2.0', id, method, params }))
    })
  }

  onAgentEvent(h: AgentHandler): () => void {
    this.handlers.add(h)
    return () => {
      this.handlers.delete(h)
    }
  }
}

export const wsClient = new WsClient()
