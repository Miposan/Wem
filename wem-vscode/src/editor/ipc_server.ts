/**
 * IdeIpcServer — wem-ide-ipc 服务端（03-编辑器集成.md）
 *
 * 在固定路径上监听（与 wem-tui/src/ide_context.rs 的客户端约定一致）：
 *   Windows：\\.\pipe\wem-ide-ipc
 *   Unix：~/.wem/ipc/wem-ide-ipc.sock
 * 帧协议 u32 LE 长度 + JSON（照 Codex 的 ide_context IPC）：
 *   请求 {type:"request", requestId, sourceClientId, version, method:"ide-context",
 *         params:{workspaceRoot}}
 *   响应 {result:{ideContext:{...}}}
 *
 * TUI 从「借道 Codex 扩展」切到自家链路（候选路径 wem 在前）。
 * 多窗口：命名管道/Unix socket 同路径只能一个进程监听——第一个窗口成为
 * server，其余静默降级；请求的 workspaceRoot 与本窗口不匹配时回空结果
 *（客户端按 None 降级）。
 */
import * as net from 'node:net'
import * as os from 'node:os'
import * as fs from 'node:fs'
import * as path from 'node:path'
import * as vscode from 'vscode'
import type { IdeContextJson } from './context'

function ipcPath(): string {
  if (process.platform === 'win32') return '\\\\.\\pipe\\wem-ide-ipc'
  return path.join(os.homedir(), '.wem', 'ipc', 'wem-ide-ipc.sock')
}

export class IdeIpcServer {
  private server?: net.Server

  constructor(private readonly getContext: () => IdeContextJson) {}

  start(): void {
    const target = ipcPath()
    if (process.platform !== 'win32') {
      const dir = path.dirname(target)
      try {
        fs.mkdirSync(dir, { recursive: true })
        // 清残留 socket（上个进程崩溃留下的）
        if (fs.existsSync(target)) fs.unlinkSync(target)
      } catch {
        /* 目录问题：监听会失败，静默降级 */
      }
    }
    const server = net.createServer((sock) => this.serve(sock))
    server.on('error', () => {
      // 已有窗口在监听（多窗口常态）或路径不可用：静默降级
      this.server = undefined
    })
    server.listen(target)
    this.server = server
  }

  stop(): void {
    this.server?.close()
    this.server = undefined
    if (process.platform !== 'win32') {
      try {
        fs.unlinkSync(ipcPath())
      } catch {
        /* 已不存在 */
      }
    }
  }

  /** 单连接服务：读帧 → 应答 → 关连接（客户端一次请求一条连接） */
  private serve(sock: net.Socket): void {
    let buf = Buffer.alloc(0)
    let answered = false
    const reply = (payload: unknown): void => {
      if (answered) return
      answered = true
      const body = Buffer.from(JSON.stringify(payload))
      const len = Buffer.alloc(4)
      len.writeUInt32LE(body.length, 0)
      sock.end(Buffer.concat([len, body]))
    }
    sock.on('data', (chunk) => {
      buf = Buffer.concat([buf, chunk])
      if (buf.length < 4) return
      const len = buf.readUInt32LE(0)
      if (len === 0 || len > 8 * 1024 * 1024) return // 畸形帧：丢弃
      if (buf.length < 4 + len) return
      const frame = buf.subarray(4, 4 + len)
      try {
        const req = JSON.parse(frame.toString('utf8')) as {
          method?: string
          params?: { workspaceRoot?: string }
        }
        if (req.method !== 'ide-context') {
          reply({ error: 'unsupported method' })
          return
        }
        // workspaceRoot 与本窗口匹配才给上下文；不匹配回空（客户端降级）
        const root = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath ?? null
        const wanted = req.params?.workspaceRoot
        if (root && wanted && !samePath(root, wanted)) {
          reply({ result: { ideContext: { openTabs: [] } } })
          return
        }
        reply({ result: { ideContext: this.getContext() } })
      } catch {
        reply({ error: 'bad request' })
      }
    })
    sock.on('error', () => {
      /* 客户端断开：无事 */
    })
  }
}

function samePath(a: string, b: string): boolean {
  const norm = (p: string) => p.replace(/[\\/]+$/, '').toLowerCase().replace(/\\/g, '/')
  return norm(a) === norm(b)
}
