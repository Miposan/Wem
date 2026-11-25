/**
 * 测试进程直连 daemon 的 JSON-RPC 2.0 客户端（WebSocket）
 *
 * 不复用 renderer 的 api/ws.ts：那份跑在浏览器里，背着自动重连和通知分发；测试进程要的
 * 恰恰相反——一个连接、按 id 配对、超时即失败。测试挂住不报错比失败更糟，所以每次
 * 调用都带硬超时。
 *
 * 这条连接还兼作 daemon 的保活：daemon 在没有任何 WS 客户端连续 10 秒后会自行退休
 *（wem-daemon server.rs 的 retirement_watchdog），页面打开前的窗口期全靠它撑着。
 */

const CALL_TIMEOUT_MS = 10_000
const CLOSE_TIMEOUT_MS = 2_000

interface RpcErrorBody {
  code: number
  message: string
  data?: unknown
}

/** 有 id 的是响应；通知（带 method）测试进程不关心，直接忽略 */
interface RpcResponse {
  id: number
  result?: unknown
  error?: RpcErrorBody
}

interface Pending {
  method: string
  resolve: (value: unknown) => void
  reject: (error: Error) => void
  timer: ReturnType<typeof setTimeout>
}

export class RpcClient {
  readonly #ws: WebSocket
  readonly #pending = new Map<number, Pending>()
  #nextId = 1

  private constructor(ws: WebSocket) {
    this.#ws = ws
    ws.addEventListener('message', (event) => this.#onMessage(event))
    ws.addEventListener('close', () => this.#rejectAll(new Error('到 daemon 的 WS 连接已关闭')))
  }

  static connect(url: string): Promise<RpcClient> {
    return new Promise((resolve, reject) => {
      const ws = new WebSocket(url)
      ws.addEventListener('open', () => resolve(new RpcClient(ws)), { once: true })
      ws.addEventListener('error', () => reject(new Error(`WS 连接失败: ${url}`)), { once: true })
    })
  }

  call<T = unknown>(method: string, params?: unknown): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      if (this.#ws.readyState !== WebSocket.OPEN) {
        reject(new Error(`WS 未连接，调不了 ${method}`))
        return
      }
      const id = this.#nextId++
      const timer = setTimeout(() => {
        this.#pending.delete(id)
        reject(new Error(`RPC ${method} 超过 ${CALL_TIMEOUT_MS} ms 没有响应`))
      }, CALL_TIMEOUT_MS)
      this.#pending.set(id, { method, resolve: (value) => resolve(value as T), reject, timer })
      this.#ws.send(JSON.stringify({ jsonrpc: '2.0', id, method, params }))
    })
  }

  /** 关连接；对端不回 close 帧也不卡住收尾 */
  close(): Promise<void> {
    return new Promise((resolve) => {
      if (this.#ws.readyState === WebSocket.CLOSED) {
        resolve()
        return
      }
      const timer = setTimeout(resolve, CLOSE_TIMEOUT_MS)
      this.#ws.addEventListener(
        'close',
        () => {
          clearTimeout(timer)
          resolve()
        },
        { once: true },
      )
      this.#ws.close()
    })
  }

  #onMessage(event: MessageEvent): void {
    if (typeof event.data !== 'string') return
    let msg: RpcResponse
    try {
      msg = JSON.parse(event.data) as RpcResponse
    } catch {
      return
    }
    if (typeof msg?.id !== 'number') return
    const pending = this.#pending.get(msg.id)
    if (pending === undefined) return
    this.#pending.delete(msg.id)
    clearTimeout(pending.timer)
    if (msg.error) {
      const detail = msg.error.data === undefined ? '' : ` ${JSON.stringify(msg.error.data)}`
      pending.reject(
        new Error(`RPC ${pending.method} 失败（code ${msg.error.code}）: ${msg.error.message}${detail}`),
      )
    } else {
      pending.resolve(msg.result)
    }
  }

  #rejectAll(error: Error): void {
    for (const pending of this.#pending.values()) {
      clearTimeout(pending.timer)
      pending.reject(error)
    }
    this.#pending.clear()
  }
}