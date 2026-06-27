import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import './index.css'
import App from './App'
import { wsClient } from './api/ws'

// 启动即连 daemon /ws（失败自动重连）
wsClient.connect().catch((e) => console.warn('[ws] 连接失败，将重试:', e))

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>,
)
