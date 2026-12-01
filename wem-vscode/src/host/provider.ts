/**
 * ChatViewProvider — 宿主与 webview 的桥。
 *
 * - webview → 宿主：{kind:'rpc', id, method, params}（白名单前缀校验后转发 daemon）、
 *   {kind:'pickPath', id}（VSCode 文件对话框）、{kind:'openFile', path, line?}
 * - 宿主 → webview：{kind:'rpc-result'} / {kind:'notification'}（daemon 推送原样转发）/
 *   {kind:'host', state}（连接状态与 folder）/ {kind:'ide-context'} / {kind:'prefill'}
 *
 * 宿主薄：不持有会话状态、不做方法级分发——只转发、采集（编辑器上下文）、
 * 托管（daemon 进程，见 daemon.ts）。唯一的例外是订阅账本：订阅归连接、不随
 * 视图释放，而 webview 没有可靠的卸载时机，视图销毁时只能由宿主替它退。
 */
import * as vscode from 'vscode'
import { RpcClient } from '../rpc'
import { webviewHtml } from './html'
import { forwardRpc, hostState } from './webview_message'
import { rpcMethods } from '../webview-ui/generated/rpcMethods'

export class ChatViewProvider implements vscode.WebviewViewProvider {
  public static readonly viewType = 'wem.chat'

  private view?: vscode.WebviewView
  private offlineError?: string
  /** 对话视图在这条连接上还挂着的订阅：键是 session_id + agent_id，值是它的退订请求 */
  private readonly subscriptions = new Map<string, { method: string; params: unknown }>()

  constructor(
    private readonly extensionUri: vscode.Uri,
    private readonly rpc: RpcClient,
    private readonly out: vscode.OutputChannel,
    /** 取当前 IDE 上下文（Codex 形状 JSON；editor/context.ts 提供） */
    private readonly getIdeContext: () => unknown,
    /** Extension Development Host 未打开 folder 时的源码仓库回退 */
    private readonly fallbackFolder?: string,
  ) {
    // daemon 通知 → 全部转发给 webview（客户端按 focus 自行过滤——既有语义）
    this.rpc.onNotification((params, method) => {
      this.post({ kind: 'notification', method, params })
    })
    this.rpc.onStateChange((connected) => {
      this.pushHostState(connected)
    })
  }

  resolveWebviewView(view: vscode.WebviewView): void {
    this.view = view
    view.webview.options = {
      enableScripts: true,
      localResourceRoots: [vscode.Uri.joinPath(this.extensionUri, 'out', 'webview')],
    }
    view.webview.html = webviewHtml(view.webview, this.extensionUri)
    view.webview.onDidReceiveMessage((msg: unknown) => void this.onMessage(msg))
    view.onDidDispose(() => {
      this.view = undefined
      this.releaseSubscriptions()
    })
    this.rpc.connect()
  }

  /** 视图销毁：替它退掉还挂着的订阅。连接没开就没什么可退（订阅随连接销毁） */
  private releaseSubscriptions(): void {
    for (const { method, params } of this.subscriptions.values()) {
      this.rpc.rpc(method, params).catch(() => {})
    }
    this.subscriptions.clear()
  }

  /** webview 发过的订阅记下它的退订请求，退订时销掉——账本只记「还挂着的」 */
  private trackSubscription(msg: { method?: string; params?: unknown }): void {
    const { session_id, agent_id } = (msg.params ?? {}) as {
      session_id?: string
      agent_id?: string
    }
    const key = `${session_id}:${agent_id ?? ''}`
    switch (msg.method) {
      case rpcMethods.session_subscribe:
        this.subscriptions.set(key, {
          method: rpcMethods.session_unsubscribe,
          params: { session_id },
        })
        break
      case rpcMethods.agent_subscribe:
        this.subscriptions.set(key, {
          method: rpcMethods.agent_unsubscribe,
          params: { session_id, agent_id },
        })
        break
      case rpcMethods.session_unsubscribe:
      case rpcMethods.agent_unsubscribe:
        this.subscriptions.delete(key)
        break
      default:
    }
  }

  /** daemon 未在运行时前端会收到明确错误（不静默 pending） */
  markOffline(reason: string): void {
    this.offlineError = reason
    this.pushHostState(false)
  }

  private async onMessage(raw: unknown): Promise<void> {
    const msg = raw as {
      kind?: string
      id?: number
      method?: string
      params?: unknown
      path?: string
      line?: number
    }
    switch (msg.kind) {
      case 'rpc': {
        await forwardRpc(msg, this.rpc, (m) => this.post(m))
        this.trackSubscription(msg)
        break
      }
      case 'ready':
        if (!this.view) return
        this.pushHostState(this.rpc.connected)
        break
      case 'pickPath': {
        const picked = await vscode.window.showOpenDialog({ canSelectMany: false })
        this.post({ kind: 'pick-result', id: msg.id, path: picked?.[0]?.fsPath ?? null })
        break
      }
      case 'openFile': {
        if (msg.path) {
          const doc = await vscode.workspace.openTextDocument(msg.path)
          const editor = await vscode.window.showTextDocument(doc)
          if (msg.line != null) {
            const pos = new vscode.Position(Math.max(0, msg.line - 1), 0)
            editor.revealRange(new vscode.Range(pos, pos), vscode.TextEditorRevealType.InCenter)
            editor.selection = new vscode.Selection(pos, pos)
          }
        }
        break
      }
      default:
        this.out.appendLine(`[wem] webview 未知消息：${String(msg.kind)}`)
    }
  }

  private pushHostState(connected: boolean): void {
    const folder =
      vscode.workspace.workspaceFolders?.[0]?.uri.fsPath ?? this.fallbackFolder ?? null
    if (connected) this.offlineError = undefined
    else this.offlineError ??= 'daemon WebSocket 未打开'
    this.post({
      kind: 'host',
      state: hostState(connected, folder, this.offlineError),
    })
    if (connected && !this.rpc.connected) {
      this.rpc.connect()
    }
  }

  /** IDE 上下文本地快照推给 webview（会话上报由 webview 侧完成——宿主不知道会话） */
  pushIdeContext(): void {
    this.post({ kind: 'ide-context', context: this.getIdeContext() })
  }

  /** 预填/直接发送消息（选区命令用） */
  pushPrefill(text: string): void {
    void vscode.commands.executeCommand('wem.chat.focus')
    this.post({ kind: 'prefill', text })
  }

  private post(msg: unknown): void {
    void this.view?.webview.postMessage(msg)
  }
}
