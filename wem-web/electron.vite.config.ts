import { defineConfig, externalizeDepsPlugin } from 'electron-vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const __dirname = path.dirname(fileURLToPath(import.meta.url))

// electron-vite 三进程统一配置：
//   main    — Node 主进程：daemon 托管、窗口、系统 IPC（dialog/fs）
//   preload — contextBridge 安全桥：仅暴露白名单 IPC 给 renderer
//   renderer— Chromium 渲染进程：React UI，直连 daemon 的 HTTP/WS
//
// renderer 与 daemon 的业务通信（agent / Loro 同步）走 fetch/WebSocket 直连，
// 不经 main 中转；只有需要 OS 能力（打开文件对话框、读本地文件）才走 preload→main。
export default defineConfig({
  main: {
    plugins: [externalizeDepsPlugin()],
    build: {
      rollupOptions: { input: { index: 'src/main/index.ts' } },
    },
  },
  preload: {
    plugins: [externalizeDepsPlugin()],
    build: {
      rollupOptions: { input: { index: 'src/preload/index.ts' } },
    },
  },
  renderer: {
    root: path.resolve(__dirname, 'src/renderer'),
    plugins: [react(), tailwindcss()],
    resolve: {
      alias: { '@': path.resolve(__dirname, 'src/renderer/src') },
    },
    server: {
      proxy: {
        // dev：renderer 同源请求代理到本地 daemon（prod 由 daemon 直接监听）
        '/api': { target: 'http://127.0.0.1:6809', changeOrigin: true },
        '/ws': { target: 'ws://127.0.0.1:6809', ws: true, changeOrigin: true },
      },
    },
  },
})
