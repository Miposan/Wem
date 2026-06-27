/**
 * Electron 主进程
 *
 * 职责（保持薄）：daemon 进程托管 + 窗口 + 系统 IPC（dialog/fs）。
 * 所有业务逻辑在 renderer，直连 daemon（HTTP/WS）；不在此中转。
 *
 * daemon 托管采用「检测优先」：
 *   启动先探 127.0.0.1:{port}/api/v1/health
 *     - 已在线（用户手动 `cargo run -- serve`）→ 复用，退出时不 kill
 *     - 未在线 → spawn wem-kernel serve（dev 指 target/release，prod 指 resourcesPath）
 *   dev 改 daemon 无需重启 Electron；prod 自包含。
 */

import { app, BrowserWindow, ipcMain, dialog } from 'electron'
import { spawn, type ChildProcess } from 'node:child_process'
import path from 'node:path'
import fs from 'node:fs/promises'
import { fileURLToPath } from 'node:url'

const __dirname = path.dirname(fileURLToPath(import.meta.url))

// electron-vite dev 注入的 renderer dev server URL；prod 为空 → loadFile
const RENDERER_URL = process.env['ELECTRON_RENDERER_URL']
const BACKEND_HOST = '127.0.0.1'
const BACKEND_PORT = 6809
const BACKEND_ORIGIN = `http://${BACKEND_HOST}:${BACKEND_PORT}`

let mainWindow: BrowserWindow | null = null
let backendProcess: ChildProcess | null = null
/** 本次 Electron 是否自己拉起了 daemon（复用外部 daemon 时为 false，退出不 kill） */
let spawnedBackend = false

// ─── daemon 托管 ────────────────────────────────────────────

async function isBackendAlive(): Promise<boolean> {
  try {
    const res = await fetch(`${BACKEND_ORIGIN}/api/v1/health`)
    return res.ok
  } catch {
    return false
  }
}

/** daemon binary 路径：dev 指 wem-kernel 的 release 产物，prod 指 打包的 resourcesPath。 */
function resolveBackendBinary(): { path: string; cwd: string } | null {
  const binaryName = process.platform === 'win32' ? 'wem-kernel.exe' : 'wem-kernel'
  if (app.isPackaged) {
    const p = path.join(process.resourcesPath, 'backend', binaryName)
    return { path: p, cwd: path.dirname(p) }
  }
  // dev：../../wem-kernel 相对 wem-web（同级 workspace）
  const devPath = path.resolve(app.getAppPath(), '../../wem-kernel/target/release', binaryName)
  return { path: devPath, cwd: path.dirname(devPath) }
}

/** 拉起 daemon（若未在线），并轮询 health 等待就绪。 */
async function ensureBackend(): Promise<void> {
  if (await isBackendAlive()) {
    console.log('[backend] 检测到已运行的 daemon，复用')
    return
  }
  const resolved = resolveBackendBinary()
  if (!resolved) return

  backendProcess = spawn(
    resolved.path,
    ['serve', '--host', BACKEND_HOST, '--port', String(BACKEND_PORT)],
    { cwd: resolved.cwd, stdio: ['ignore', 'pipe', 'pipe'], env: { ...process.env, RUST_LOG: 'info' } },
  )
  spawnedBackend = true
  backendProcess.stdout?.on('data', (d) => process.stdout.write(`[backend] ${d}`))
  backendProcess.stderr?.on('data', (d) => process.stderr.write(`[backend] ${d}`))
  backendProcess.on('exit', (code) => console.log(`[backend] exited with code ${code}`))

  // 轮询 health，最多等待 ~10s
  for (let i = 0; i < 50; i++) {
    await new Promise((r) => setTimeout(r, 200))
    if (await isBackendAlive()) {
      console.log('[backend] daemon 就绪')
      return
    }
  }
  console.error('[backend] daemon 启动超时')
}

function killBackend(): void {
  if (spawnedBackend && backendProcess) {
    backendProcess.kill()
    backendProcess = null
  }
}

// ─── 窗口 ───────────────────────────────────────────────────

function createWindow(): void {
  mainWindow = new BrowserWindow({
    width: 1280,
    height: 832,
    minWidth: 800,
    minHeight: 600,
    titleBarStyle: 'hiddenInset',
    backgroundColor: '#ffffff',
    show: false,
    webPreferences: {
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: false, // ESM preload 需要（contextIsolation 仍隔离）
      preload: path.join(__dirname, '../preload/index.mjs'),
    },
  })

  mainWindow.on('ready-to-show', () => mainWindow?.show())
  mainWindow.on('closed', () => {
    mainWindow = null
  })

  if (RENDERER_URL) {
    mainWindow.loadURL(RENDERER_URL)
  } else {
    mainWindow.loadFile(path.join(__dirname, '../renderer/index.html'))
  }
}

// ─── 系统 IPC（preload 暴露给 renderer 的受限能力）──────────

function registerIpc(): void {
  ipcMain.handle('dialog:openDirectory', async () => {
    const result = await dialog.showOpenDialog({ properties: ['openDirectory'] })
    return result.filePaths[0] ?? null
  })

  ipcMain.handle('fs:readdir', async (_e, dirPath: string) => {
    const entries = await fs.readdir(dirPath, { withFileTypes: true })
    const result = []
    for (const entry of entries) {
      if (entry.name.startsWith('.')) continue
      result.push({
        name: entry.name,
        path: path.join(dirPath, entry.name),
        isDirectory: entry.isDirectory(),
        isFile: entry.isFile(),
      })
    }
    result.sort((a, b) =>
      a.isDirectory !== b.isDirectory ? (a.isDirectory ? -1 : 1) : a.name.localeCompare(b.name),
    )
    return result
  })

  ipcMain.handle('fs:readFile', async (_e, filePath: string) => {
    const stat = await fs.stat(filePath)
    if (stat.size > 10 * 1024 * 1024) throw new Error('File too large (>10MB)')
    return fs.readFile(filePath, 'utf-8')
  })

  ipcMain.handle('fs:stat', async (_e, filePath: string) => {
    const stat = await fs.stat(filePath)
    return {
      size: stat.size,
      isFile: stat.isFile(),
      isDirectory: stat.isDirectory(),
      mtime: stat.mtime.toISOString(),
    }
  })
}

// ─── 生命周期 ───────────────────────────────────────────────

app.whenReady().then(async () => {
  await ensureBackend()
  registerIpc()
  createWindow()

  app.on('activate', () => {
    if (BrowserWindow.getAllWindows().length === 0) createWindow()
  })
})

app.on('window-all-closed', () => {
  killBackend()
  if (process.platform !== 'darwin') app.quit()
})

app.on('before-quit', killBackend)
