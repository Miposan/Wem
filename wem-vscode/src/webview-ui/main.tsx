import { createRoot } from 'react-dom/client'
import '@vscode/codicons/dist/codicon.css'
import './index.css'
import { ChatApp } from './ChatApp'
import { SettingsApp } from './settings/SettingsApp'

const root = document.getElementById('root')
// 两个 webview 共用这一份产物：#root 的 data-view 决定挂哪个界面（宿主 html.ts 写入）
const view = root?.dataset.view ?? 'chat'
if (root) createRoot(root).render(view === 'settings' ? <SettingsApp /> : <ChatApp />)
