// 临时预览配置（验收用，勿提交）：独立 vite 服务器渲染 renderer，
// /api 与 /ws 代理到本地 daemon。electron-vite 的三段式配置
// 不能直接喂给纯 vite（主进程段会炸），故单独这份。
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'
import path from 'node:path'
import { resolveDaemonPort } from './src/main/daemonPort'

// 纯浏览器预览没有 Electron 主进程，端口按开发构建取——与 electron-vite dev
// 拉起的那个 daemon 同源（取值规则见 src/main/daemonPort.ts）
const DAEMON_PORT = resolveDaemonPort(true)

export default defineConfig({
  plugins: [react(), tailwindcss()],
  root: path.resolve(__dirname, 'src/renderer'),
  resolve: {
    alias: { '@': path.resolve(__dirname, 'src/renderer/src') },
  },
  server: {
    host: '127.0.0.1',
    port: 5174,
    proxy: {
      '/api': `http://127.0.0.1:${DAEMON_PORT}`,
      '/ws': { target: `ws://127.0.0.1:${DAEMON_PORT}`, ws: true },
    },
  },
})
