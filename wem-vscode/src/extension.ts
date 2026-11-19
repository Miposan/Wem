/**
 * Wem VSCode 扩展入口：激活装配 + 命令 + 状态栏
 *
 * 组装顺序：输出通道 → daemon 就绪（探测优先，不阻塞激活）→ RPC 连接 →
 * 编辑器上下文采集 → IPC server → 聊天视图 provider。
 * deactivate 只断开与停服——daemon 由自身退休机制收尾。
 */
import * as vscode from 'vscode'
import path from 'node:path'
import { RpcClient } from './rpc'
import { DAEMON_HOST, ensureDaemon, killDaemon, resolveDaemonPort, wsUrl } from './daemon'
import { ChatViewProvider } from './host/provider'
import { SettingsPanel } from './host/settings_provider'
import { IdeContextCollector } from './editor/context'
import { IdeIpcServer } from './editor/ipc_server'
import { selectionMessage } from './editor/actions'

let rpc: RpcClient | undefined
let ipcServer: IdeIpcServer | undefined

export function activate(context: vscode.ExtensionContext): void {
  const out = vscode.window.createOutputChannel('Wem')
  context.subscriptions.push(out)

  // 开发/生产先判一次：端口（daemon 的默认端口按构建模式取）和 dev 回退工作区
  // 都用它。ExtensionMode.Development = F5 / Extension Development Host 加载源码，
  // 那时拉起的也是 wem-rs/target/debug 的 debug 构建。
  const isDev = context.extensionMode === vscode.ExtensionMode.Development
  const daemonPort = resolveDaemonPort(isDev)

  const rpcClient = new RpcClient(wsUrl(daemonPort))
  rpc = rpcClient

  // IDE 上下文采集：快照变化推给 webview（会话上报由 webview 侧做——宿主不知道会话）
  const collector = new IdeContextCollector(() => {
    provider.pushIdeContext()
  })
  const provider = new ChatViewProvider(
    context.extensionUri,
    rpcClient,
    out,
    () => collector.current(),
    isDev ? path.resolve(context.extensionUri.fsPath, '..') : undefined,
  )

  // daemon 就绪（异步：探测 → 拉起 → 连接）
  void (async () => {
    const ok = await ensureDaemon(out, daemonPort)
    if (ok) {
      rpcClient.connect()
    } else {
      provider.markOffline('daemon 未运行')
    }
  })()

  // IPC server（TUI 等本地客户端拉 IDE 上下文；失败静默——多窗口降级）
  ipcServer = new IdeIpcServer(() => collector.current())
  ipcServer.start()

  context.subscriptions.push(
    vscode.window.registerWebviewViewProvider(ChatViewProvider.viewType, provider, {
      webviewOptions: { retainContextWhenHidden: true },
    }),
  )

  // 状态栏：运行状态指示 + 点击开面板
  const status = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 100)
  status.text = '$(comment-discussion) Wem'
  status.tooltip = '打开 Wem 对话'
  status.command = 'wem.openChat'
  status.show()
  rpcClient.onStateChange((connected) => {
    status.text = connected ? '$(comment-discussion) Wem' : '$(debug-disconnect) Wem'
    status.tooltip = connected ? 'Wem 已连接' : 'Wem：daemon 未连接'
  })
  context.subscriptions.push(status)

  const sendWithSelection = (question: string): void => {
    const text = selectionMessage(question)
    if (!text) {
      void vscode.window.showInformationMessage('Wem: 先在编辑器里选中一段代码')
      return
    }
    provider.pushPrefill(text)
  }

  context.subscriptions.push(
    vscode.commands.registerCommand('wem.openChat', () => {
      void vscode.commands.executeCommand('wem.chat.focus')
    }),
    vscode.commands.registerCommand('wem.newSession', () => {
      void vscode.commands.executeCommand('wem.chat.focus')
      // 会话管理在面板内（agentStore）；新会话由面板头部按钮触发
    }),
    // 供应商设置（独立面板：provider 表单 + 默认模型 + max_tokens）
    vscode.commands.registerCommand('wem.openSettings', () => {
      SettingsPanel.show(context.extensionUri, rpcClient, out)
    }),
    vscode.commands.registerCommand('wem.sendSelection', () => {
      sendWithSelection('请看这段代码。')
    }),
    vscode.commands.registerCommand('wem.explainSelection', () => {
      sendWithSelection('解释这段代码。')
    }),
    vscode.commands.registerCommand('wem.startDaemonInTerminal', () => {
      const term = vscode.window.createTerminal('Wem daemon')
      term.show()
      // 端口显式给出：终端里的 wem 按它自己的构建模式取默认端口，可能与本扩展不同
      term.sendText(`wem daemon --host ${DAEMON_HOST} --port ${daemonPort}`)
    }),
    vscode.commands.registerCommand('wem.restartDaemon', async () => {
      const pick = await vscode.window.showWarningMessage(
        `Wem: 重启 daemon？（会终止占用 ${DAEMON_HOST}:${daemonPort} 的 daemon 后重新拉起，正连着它的界面会断开）`,
        { modal: true },
        '重启',
      )
      if (pick !== '重启') return
      const killed = await killDaemon(daemonPort)
      out.appendLine(
        killed
          ? `[wem] 已收走 ${DAEMON_HOST}:${daemonPort} 上的 daemon`
          : `[wem] ${DAEMON_HOST}:${daemonPort} 上没有可收走的 daemon`,
      )
      const ok = await ensureDaemon(out, daemonPort)
      if (ok) rpcClient.connect()
      else void vscode.window.showErrorMessage('Wem: daemon 重启失败，详见输出面板')
    }),
  )

  // 热重载：配置变化时重连（daemonPath/autoStart 变更）
  context.subscriptions.push(
    vscode.workspace.onDidChangeConfiguration((e) => {
      if (e.affectsConfiguration('wem')) rpcClient.connect()
    }),
  )
}

export function deactivate(): void {
  // 不杀 daemon（由 daemon 自身退休机制收尾）；只断开与停服
  ipcServer?.stop()
  rpc?.close()
}
