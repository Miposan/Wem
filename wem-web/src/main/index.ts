/**
 * Electron 主进程
 *
 * 职责（保持薄）：daemon 进程托管 + 窗口 + 系统 IPC（dialog/fs）。
 * 所有业务逻辑在 renderer，直连 daemon（HTTP/WS）；不在此中转。
 *
 * daemon 托管采用「检测优先」：
 *   启动先探 127.0.0.1:{port}/api/v1/health
 *     - 已在线（用户手动 `cargo run -p wem-daemon`）→ 复用，退出时不 kill
 *     - 未在线 → spawn wem-daemon（dev 指 target/debug，prod 指 resourcesPath）
 *   dev 改 daemon 无需重启 Electron；prod 自包含。
 */

import { app, BrowserWindow, ipcMain, dialog, session } from 'electron'
import { spawn, execFile, type ChildProcess } from 'node:child_process'
import path from 'node:path'
import fs from 'node:fs/promises'
import { fileURLToPath } from 'node:url'
import iconv from 'iconv-lite'
import { initPlugins } from './plugins'
import { resolveDaemonPort } from './daemonPort'
import { killPid, pidOnPort } from './daemonProcess'

const __dirname = path.dirname(fileURLToPath(import.meta.url))

// electron-vite dev 注入的 renderer dev server URL；prod 为空 → loadFile
const RENDERER_URL = process.env['ELECTRON_RENDERER_URL']
const BACKEND_HOST = '127.0.0.1'
/**
 * daemon 端口：协议常量，取值规则镜像在 daemonPort.ts。
 * 判断开发/生产用 app.isPackaged——与 resolveBackendBinary 同一个判断：开发版
 * 拉 target/debug 的 debug 构建（Rust 侧 is_dev 为真，协议端口偏移一档到 6810），
 * 打包版拉 resources 里的 release 构建（生产端口 6809）。两端必须同源，否则
 * 开发机上桌面端连 6809、TUI 连 6810，会各自拉起一个 daemon、各写一份数据库。
 */
const BACKEND_PORT = resolveDaemonPort(!app.isPackaged)
const BACKEND_ORIGIN = `http://${BACKEND_HOST}:${BACKEND_PORT}`
const BACKEND_WS_URL = `ws://${BACKEND_HOST}:${BACKEND_PORT}/ws`
// electron.vite.config 构建期注入的 git 版本（与 daemon 的 GIT_VERSION 同源）
declare const __WEM_GIT_VERSION__: string

let mainWindow: BrowserWindow | null = null
let backendProcess: ChildProcess | null = null
/** 本次 Electron 是否自己拉起了 daemon（复用外部 daemon 时为 false，退出不 kill） */
let spawnedBackend = false

/**
 * 生产窗口用 loadFile 加载，WebSocket 的浏览器 Origin 是本地文件来源
 * （file://，Chromium 也可能表示为 null）；daemon 两者都不信任。这里只针对
 * 本应用发往固定 daemon /ws 的握手，
 * 把 Origin 规范成回环 HTTP 来源，仍由 daemon 执行同一套 Origin 校验。
 */
function configureRendererTransport(): void {
  session.defaultSession.webRequest.onBeforeSendHeaders(
    {
      urls: [`ws://${BACKEND_HOST}:${BACKEND_PORT}/*`],
      types: ['webSocket'],
    },
    (details, callback) => {
      if (details.url !== BACKEND_WS_URL) {
        callback({ requestHeaders: details.requestHeaders })
        return
      }
      const requestHeaders = { ...details.requestHeaders }
      for (const name of Object.keys(requestHeaders)) {
        if (name.toLowerCase() === 'origin') delete requestHeaders[name]
      }
      requestHeaders.Origin = BACKEND_ORIGIN
      callback({ requestHeaders })
    },
  )
}

// ─── 控制台输出编码（Windows 中文终端）──────────────────────

/** 终端期望的输出编码。daemon/Node 全是 UTF-8 字符串，但 dev 链路
 *  （electron → electron-vite → npm → 终端）对 stdout 是字节透传，
 *  GBK 代码页（936）的终端显示 UTF-8 中文会乱码——按活动代码页转码 */
let consoleEncoding = 'utf8'

/** 启动时检测一次活动代码页（chcp）。TTY 场景 Node 走宽字符 API
 *  本来就正确；管道场景按代码页决定是否转 GBK */
async function initConsoleEncoding(): Promise<void> {
  if (process.platform !== 'win32' || process.stdout.isTTY) return
  try {
    const out = await new Promise<string>((resolve, reject) => {
      execFile('chcp.com', [], { timeout: 2000 }, (e, stdout) =>
        e ? reject(e) : resolve(String(stdout)),
      )
    })
    const m = /:\s*(\d+)/.exec(out)
    if (m && m[1] === '936') consoleEncoding = 'gbk'
  } catch {
    // 检测失败按 UTF-8 直写（UTF-8 终端不受影响）
  }
}

/** 中文日志统一出口：GBK 终端转码后写，其余原样 */
function writeConsole(text: string, err = false): void {
  const data =
    consoleEncoding === 'utf8' ? text : iconv.encode(text, consoleEncoding)
  ;(err ? process.stderr : process.stdout).write(data)
}

// ─── daemon 托管 ────────────────────────────────────────────

/** dev 启动时增量编译内核（无改动秒级，改过则自动编新版）。
 *  解决「exe 过期」：版本对齐机制只能收走外部旧 daemon，拉起自己的
 *  旧 exe 时无感——exe 跟随代码，版本错位从根上消失。
 *  编译失败警告并继续用现有 exe（编译错误在终端可见） */
async function buildBackend(): Promise<void> {
  await new Promise<void>((resolve) => {
    const p = spawn('cargo', ['build'], {
      cwd: path.join(repoRoot(), 'wem-rs'),
      stdio: ['ignore', 'pipe', 'pipe'],
    })
    writeConsole('[backend] cargo build（增量）...\n')
    p.stdout?.on('data', (d) => writeConsole(`[build] ${d}`))
    p.stderr?.on('data', (d) => writeConsole(`[build] ${d}`, true))
    p.on('error', () => {
      writeConsole('[backend] cargo 不可用，跳过编译\n', true)
      resolve()
    })
    p.on('exit', (code) => {
      if (code !== 0) writeConsole(`[backend] cargo build 失败（exit ${code}），继续用现有 exe\n`, true)
      resolve()
    })
  })
}

/** 仓库根（dev 计算；packaged 不用）。锚定 main 脚本自身位置：
 *  out/main/index.js 向上三级 = 仓库根。不依赖 app.getAppPath()——
 *  它随启动方式（从 wem-web 内 or 仓库根/IDE 启动）返回不同深度，
 *  曾把仓库根算成上级目录导致 spawn 的 exe 路径少一层而 ENOENT */
function repoRoot(): string {
  return path.resolve(__dirname, '../../..')
}

/** 探活并顺带拿 daemon 版本；不在线返回 null */
async function probeBackend(): Promise<{ version: string } | null> {
  try {
    const res = await fetch(`${BACKEND_ORIGIN}/api/v1/health`)
    if (!res.ok) return null
    const body = (await res.json()) as { version?: string }
    return { version: body.version ?? '' }
  } catch {
    return null
  }
}

async function isBackendAlive(): Promise<boolean> {
  return (await probeBackend()) !== null
}

/** daemon 可执行文件在哪（单二进制 wem 的 daemon 子命令）：
 *  - 打包后的正式版：安装目录里的 resources/backend
 *  - 开发模式：wem-rs/target/debug（改完 Rust 代码 cargo build 就更新这里）
 *  - 设了 WEM_DAEMON_BIN 环境变量就用指定的路径
 *  启动目录统一设为仓库根：daemon 找 wem.json 时优先看当前目录，
 *  这样开发模式下它能读到仓库根的 wem.json。 */
function resolveBackendBinary(): { path: string; cwd: string } | null {
  const binaryName = process.platform === 'win32' ? 'wem.exe' : 'wem'
  if (app.isPackaged) {
    const p = path.join(process.resourcesPath, 'backend', binaryName)
    return { path: p, cwd: path.dirname(p) }
  }
  const root = repoRoot()
  const override = process.env['WEM_DAEMON_BIN']
  if (override) return { path: override, cwd: root }
  return { path: path.resolve(root, 'wem-rs/target/debug', binaryName), cwd: root }
}

/** 收走版本不一致的 daemon（只动端口上的那一个进程）。
 *  pid 来源：先按端口反查监听者（我们刚探活过，坐在这个端口上的就是它），
 *  查不到才退回本程序拉起的子进程 pid。绝不按进程名通杀——用户 TUI 连着的
 *  daemon 是同一台机器上的另一个进程，杀它会打断用户的会话。
 *  返回端口是否已释放：没释放就不要再拉新的（新 daemon 绑不上端口）。 */
async function killExternalDaemon(): Promise<boolean> {
  const pid = pidOnPort(BACKEND_PORT) ?? backendProcess?.pid ?? null
  if (pid === null) {
    // 指认不出进程：旧 daemon 可能已经自己退休了（那就直接拉新的），
    // 也可能只是反查工具缺了（端口还被占着，那就不能再拉）
    const alive = await isBackendAlive()
    writeConsole(
      `[backend] 找不到监听 ${BACKEND_HOST}:${BACKEND_PORT} 的进程（health ${alive ? '仍在线' : '已离线'}）\n`,
      true,
    )
    return !alive
  }
  writeConsole(`[backend] 收走 pid ${pid}（监听 ${BACKEND_HOST}:${BACKEND_PORT}）\n`)
  killPid(pid)
  backendProcess = null
  spawnedBackend = false
  // 等端口真的释放：旧进程没退干净就拉起新的，会撞「拒绝访问」
  for (let i = 0; i < 20; i++) {
    await new Promise((r) => setTimeout(r, 100))
    if (!(await isBackendAlive())) return true
  }
  writeConsole('[backend] 旧 daemon 仍在响应，端口没有释放\n', true)
  return false
}

/** 拉起 daemon（若未在线），并轮询 health 等待就绪。启动时调用一次：
 *  版本一致复用，不一致收走重拉——Electron 与 daemon 同版本同生命周期 */
async function ensureBackend(): Promise<void> {
  const running = await probeBackend()
  if (running) {
    if (running.version === __WEM_GIT_VERSION__) {
      writeConsole('[backend] daemon 在线且版本一致，复用\n')
      return
    }
    writeConsole(
      `[backend] daemon 版本 ${running.version || '未知'} 与本程序 ${__WEM_GIT_VERSION__} 不一致，收走重拉\n`,
      true,
    )
    if (!(await killExternalDaemon())) {
      // 收不走就复用：端口被占着，再拉一个只会启动失败
      writeConsole('[backend] 继续使用端口上已有的 daemon\n', true)
      return
    }
  }
  const resolved = resolveBackendBinary()
  if (!resolved) return

  backendProcess = spawn(
    resolved.path,
    // daemon 子命令（单二进制）。daemon 常驻不退休：本进程退出时收走
    //（killBackend），生命周期不靠自动机制
    ['daemon', '--host', BACKEND_HOST, '--port', String(BACKEND_PORT)],
    { cwd: resolved.cwd, stdio: ['ignore', 'pipe', 'pipe'], env: { ...process.env, RUST_LOG: 'info' } },
  )
  spawnedBackend = true
  backendProcess.stdout?.on('data', (d) => writeConsole(`[backend] ${d}`))
  backendProcess.stderr?.on('data', (d) => writeConsole(`[backend] ${d}`, true))
  backendProcess.on('exit', (code) => writeConsole(`[backend] exited with code ${code}
`))
  // spawn 失败必须报出来（exe 正被 cargo build 写入/路径错都会走这里），
  // 不监听则静默失败，只会看到 vite proxy 一路 ECONNREFUSED
  backendProcess.on('error', (e) => writeConsole(`[backend] spawn 失败: ${e}
`, true))

  // 轮询 health，最多等待 60s：打包版首次启动要初始化数据库与索引，
  // 实测冷启动 14s 才就绪，开发版热启动 1-2s。窗口按慢的那一端定，
  // 超时只写日志不杀进程——内核还在起，杀掉只会让用户再等一次
  for (let i = 0; i < 300; i++) {
    await new Promise((r) => setTimeout(r, 200))
    if (await isBackendAlive()) {
      writeConsole('[backend] daemon 就绪\n')
      return
    }
  }
  writeConsole('[backend] daemon 60s 内未就绪，仍在后台启动；界面会持续重试\n', true)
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
  mainWindow.webContents.setWindowOpenHandler(() => ({ action: 'deny' }))
  if (!RENDERER_URL) {
    // 生产 renderer 始终是本地构建产物；禁止页面跳到远端后复用同一窗口。
    mainWindow.webContents.on('will-navigate', (event) => event.preventDefault())
  }

  if (RENDERER_URL) {
    mainWindow.loadURL(RENDERER_URL)
  } else {
    mainWindow.loadFile(path.join(__dirname, '../renderer/index.html'))
  }
}

// ─── 系统 IPC（preload 暴露给 renderer 的受限能力）──────────

function registerIpc(): void {
  // renderer 要知道 daemon 端口才能直连。这里用同步 IPC：preload 在页面脚本之前
  // 跑，renderer 拿到的必须是常量而不是 Promise。也不能在构建期烘死一份——端口
  // 由本进程按「拉起哪个构建」决定，烘死会出现第二份会分叉的事实。
  ipcMain.on('daemon:port', (event) => {
    event.returnValue = BACKEND_PORT
  })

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
  // 控制台编码检测先于一切 [backend] 输出（GBK 终端中文转码依赖它）
  await initConsoleEncoding()
  // 麦克风权限：无 handler 时 Electron 默认拒绝 getUserMedia（语音输入
  // 静默失败）。本地单用户应用，媒体权限直接放行，其余保守拒绝
  session.defaultSession.setPermissionRequestHandler((_wc, permission, callback) => {
    callback(permission === 'media')
  })
  configureRendererTransport()
  // dev：先增量编译内核再拉 daemon（exe 永远跟随代码；打包版跳过）
  if (!app.isPackaged) await buildBackend()
  await ensureBackend()
  registerIpc()
  createWindow()
  initPlugins()

  app.on('activate', () => {
    if (BrowserWindow.getAllWindows().length === 0) createWindow()
  })
})

app.on('window-all-closed', () => {
  killBackend()
  if (process.platform !== 'darwin') app.quit()
})

app.on('before-quit', killBackend)
