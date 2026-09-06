// 临时预览配置（验收用，勿提交）：独立 vite 服务器渲染 renderer，
// /api 与 /ws 代理到本地 daemon（6809）。electron-vite 的三段式配置
// 不能直接喂给纯 vite（主进程段会炸），故单独这份。
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'
import path from 'node:path'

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
      '/api': 'http://127.0.0.1:6809',
      '/ws': { target: 'ws://127.0.0.1:6809', ws: true },
    },
  },
})
