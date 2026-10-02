// webview 前端打包（浏览器目标）
//
// 复用策略（docs/vscode/04-工程.md）：聊天栈源码直引 wem-web 的 renderer——
// `@/` 全目录 alias 到 wem-web 源码，`@/api/ws` 精确 alias 到本工程的
// bridge（传输从 WebSocket 换成 postMessage 桥）。
// alias 是有序数组：精确项在前，前缀项兜底。
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const __dirname = path.dirname(fileURLToPath(import.meta.url))
const WEB_SRC = path.resolve(__dirname, '../wem-web/src/renderer/src')

export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: {
    alias: [
      { find: /^@\/api\/ws$/, replacement: path.resolve(__dirname, 'src/webview-ui/bridge.ts') },
      { find: /^@\//, replacement: WEB_SRC + '/' },
    ],
  },
  build: {
    outDir: 'out/webview',
    emptyOutDir: true,
    rollupOptions: {
      // 无 HTML 入口：宿主（provider）提供 HTML，这里只出 js/css 资产
      input: path.resolve(__dirname, 'src/webview-ui/main.tsx'),
      output: {
        entryFileNames: 'main.js',
        assetFileNames: 'main.[ext]',
      },
    },
  },
})
