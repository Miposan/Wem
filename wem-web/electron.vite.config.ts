import { defineConfig, externalizeDepsPlugin } from 'electron-vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'
import path from 'node:path'
import { execSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import { resolveDaemonPort } from './src/main/daemonPort'

const __dirname = path.dirname(fileURLToPath(import.meta.url))
// dev server 只在开发流程里跑（electron-vite dev），那时主进程也按开发构建拉
// daemon（app.isPackaged 为假）——与主进程同一个判断，端口同源
// （取值规则见 src/main/daemonPort.ts）
const DEV_DAEMON_PORT = resolveDaemonPort(true)

// git 版本标识（与 Rust 侧 wem-protocol build.rs 同规则：短哈希 + dirty）。
// 注入 main 进程，用于和 daemon 的 /api/v1/health 版本对比（旧 daemon 提醒）。
function gitVersion(): string {
  try {
    const hash = execSync('git rev-parse --short HEAD').toString().trim()
    try {
      execSync('git diff --quiet')
      return hash
    } catch {
      return `${hash}-dirty`
    }
  } catch {
    return 'unknown'
  }
}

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
    define: {
      __WEM_GIT_VERSION__: JSON.stringify(gitVersion()),
    },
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
    // renderer 的 daemon 端口在运行期由主进程经 preload 告知（window.wemDaemonPort），
    // 构建期不再注入——开发和打包、以及 electron-vite preview 三种跑法端口不会跑偏
    resolve: {
      alias: { '@': path.resolve(__dirname, 'src/renderer/src') },
    },
    server: {
      // 显式 IPv4：默认行为下 vite 只绑 ::1（IPv6），而 Chromium 解析
      // localhost 优先 127.0.0.1——页面 HTTP 有栈回退能加载，JS WebSocket
      // 回退不可靠撞空端口，表现为「页面开着但 WS 永远连不上」
      host: '127.0.0.1',
      proxy: {
        // dev：renderer 同源请求代理到本地 daemon（prod 由 daemon 直接监听）
        '/api': { target: `http://127.0.0.1:${DEV_DAEMON_PORT}`, changeOrigin: true },
        '/ws': { target: `ws://127.0.0.1:${DEV_DAEMON_PORT}`, ws: true, changeOrigin: true },
      },
    },
  },
})
