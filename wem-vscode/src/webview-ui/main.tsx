/**
 * webview 入口：主题联动（VSCode 暗/亮 → html.dark）+ 挂载 ChatApp
 */
import { createRoot } from 'react-dom/client'
import './index.css'
import { ChatApp } from './ChatApp'

// 主题：宿主 body 带 vscode-dark / vscode-light / vscode-high-contrast 类——
// 映射到共享 tokens.css 的 .dark 切换机制（theme.tsx 同款）
function syncTheme(): void {
  const cls = document.body.className
  const dark = cls.includes('vscode-dark') || cls.includes('vscode-high-contrast')
  document.documentElement.classList.toggle('dark', dark)
}
syncTheme()
new MutationObserver(syncTheme).observe(document.body, {
  attributes: true,
  attributeFilter: ['class'],
})

const root = document.getElementById('root')
if (root) {
  createRoot(root).render(<ChatApp />)
}
