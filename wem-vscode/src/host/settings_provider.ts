/**
 * SettingsPanel — 「Wem 设置」独立面板（供应商 + 默认模型）
 *
 * 面板单例：命令反复触发只把已开的面板拉到前面。宿主薄——转发 RPC、推
 * 连接状态、接受关闭请求；表单状态、校验、dirty 全在 webview 侧。
 */
import * as vscode from 'vscode'
import type { RpcClient } from '../rpc'
import { webviewHtml } from './html'
import { forwardRpc, hostState, type RpcMessage } from './webview_message'

const VIEW_TITLE = 'Wem 设置'
const PANEL_TYPE = 'wem.settings'

export class SettingsPanel {
  private static current: SettingsPanel | undefined

  /** 打开（已有则拉到前面）。面板自身持有生命周期，调用方不保存句柄 */
  static show(extensionUri: vscode.Uri, rpc: RpcClient, out: vscode.OutputChannel): void {
    if (SettingsPanel.current) {
      SettingsPanel.current.panel.reveal()
      return
    }
    SettingsPanel.current = new SettingsPanel(extensionUri, rpc, out)
  }

  private readonly panel: vscode.WebviewPanel
  private readonly unsubscribeState: () => void

  private constructor(
    extensionUri: vscode.Uri,
    private readonly rpc: RpcClient,
    private readonly out: vscode.OutputChannel,
  ) {
    this.panel = vscode.window.createWebviewPanel(
      PANEL_TYPE,
      VIEW_TITLE,
      vscode.ViewColumn.Active,
      {
        enableScripts: true,
        // 切走再切回不重载：表单里没保存的编辑不丢
        retainContextWhenHidden: true,
        localResourceRoots: [vscode.Uri.joinPath(extensionUri, 'out', 'webview')],
      },
    )
    this.panel.webview.html = webviewHtml(this.panel.webview, extensionUri, 'settings')
    this.panel.webview.onDidReceiveMessage((raw: unknown) => void this.onMessage(raw))
    this.unsubscribeState = this.rpc.onStateChange((connected) =>
      this.post({ kind: 'host', state: hostState(connected, null, 'daemon WebSocket 未打开') }),
    )
    this.panel.onDidDispose(() => {
      this.unsubscribeState()
      SettingsPanel.current = undefined
    })
    // 设置面板可能是用户打开的第一个 Wem 界面：自己拉起连接
    this.rpc.connect()
  }

  private async onMessage(raw: unknown): Promise<void> {
    const msg = raw as RpcMessage & { kind?: string }
    switch (msg.kind) {
      case 'rpc':
        await forwardRpc(msg, this.rpc, (m) => this.post(m))
        break
      case 'ready':
        // 前端就绪：回当前连接状态（设置面板不需要工作区信息）
        this.post({
          kind: 'host',
          state: hostState(this.rpc.connected, null, 'daemon WebSocket 未打开'),
        })
        break
      case 'close':
        this.panel.dispose()
        break
      default:
        this.out.appendLine(`[wem] 设置面板未知消息：${String(msg.kind)}`)
    }
  }

  private post(message: unknown): void {
    void this.panel.webview.postMessage(message)
  }
}