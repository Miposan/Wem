/**
 * webview HTML 模板：CSP 收紧（网络全在宿主，界面上不留出网能力）+ nonce +
 * asWebviewUri 资源。产物由 vite 构建到 out/webview/（main.js / main.css）。
 */
import * as vscode from 'vscode'

function nonce(): string {
  const chars = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789'
  let s = ''
  for (let i = 0; i < 32; i++) s += chars[Math.floor(Math.random() * chars.length)]
  return s
}

export function webviewHtml(webview: vscode.Webview, extensionUri: vscode.Uri): string {
  const script = webview.asWebviewUri(
    vscode.Uri.joinPath(extensionUri, 'out', 'webview', 'main.js'),
  )
  const style = webview.asWebviewUri(
    vscode.Uri.joinPath(extensionUri, 'out', 'webview', 'main.css'),
  )
  const n = nonce()
  // connect-src 'none'：webview 不直接连网（RPC 经宿主）。
  // img-src 放 data:/https:——markdown 里的内嵌图与外链图可显示
  const csp = [
    `default-src 'none'`,
    `style-src ${webview.cspSource} 'unsafe-inline'`,
    `img-src ${webview.cspSource} data: https:`,
    `font-src ${webview.cspSource}`,
    `script-src 'nonce-${n}'`,
  ].join('; ')
  return `<!DOCTYPE html>
<html lang="zh">
<head>
  <meta charset="UTF-8">
  <meta http-equiv="Content-Security-Policy" content="${csp}">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
  <link rel="stylesheet" href="${style}">
  <title>Wem</title>
</head>
<body>
  <div id="root"></div>
  <script type="module" nonce="${n}" src="${script}"></script>
</body>
</html>`
}
