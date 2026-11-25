/**
 * Wem 网页端自测台：一条 withWem() 拉起整套环境、交给回调、回调结束后收拾干净。
 *
 * 用法——写个脚本用 node 直接跑（node e2e/xxx.ts）：
 *
 *   await withWem(async (w) => {
 *     const { workspace } = await w.rpc('workspaces.init', { path: w.workspaceDir })  // 文档都住在一个工作空间里，先初始化一个
 *     await w.rpc('documents.create', { workspace: workspace.id, title: '测试' })   // 准备数据 / 断言，直连 daemon
 *     await w.page.click('[data-testid=editor]')           // puppeteer 的页
 *     await w.type('标题')                                  // 逐个字符键入（实体键盘）
 *     await w.commitText('输入法上屏的一段')                 // 整段插入（composition 提交）
 *     console.log(await w.shot('editor-after-ime'))        // e2e/shots/editor-after-ime.png
 *   })
 *
 * 回调开始时环境已就绪：daemon 在跑、页面打开且首屏渲染完、页面的 /ws 握手成功。
 * 回调返回或抛错后按相反顺序收拾：关浏览器、关开发服务器、关 RPC、收走自己拉起的
 * daemon、删临时目录。任何一步起不来都带着原因抛出，不留半截环境。
 *
 * 环境三件东西：
 * - daemon：wem-rs/target/debug/wem.exe daemon，端口 6931，数据根和家目录都在系统临时
 *   目录的沙箱里（细节见 startDaemon）；
 * - 开发服务器：纯浏览器没有 preload，renderer 按页面同源 /ws 连（api/ws.ts 的
 *   buildWsUrl），由 vite 代理转给 daemon。代理配置直接取 electron.vite.config.ts 的
 *   renderer 段，目标端口由 resolveDaemonPort 读 WEM_PORT 决定——这里只设 WEM_PORT，
 *   不另抄一份配置；
 * - 浏览器：puppeteer-core 驱动本机 Edge（没有再找 Chrome），不下载浏览器。
 *
 * 不碰别人的东西：6931 被占直接报错（可能是你自己起的 daemon），不 kill 任何不是自己
 * spawn 的进程，临时目录只删自己的。
 */

import { existsSync } from 'node:fs'
import { type ChildProcess, spawn } from 'node:child_process'
import { access, mkdir, mkdtemp, readdir, rm, stat } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { fileURLToPath } from 'node:url'
import type { UserConfig as ElectronViteConfig } from 'electron-vite'
import puppeteer, { type Browser, type CDPSession, type Page, TimeoutError } from 'puppeteer-core'
import { createServer, loadConfigFromFile } from 'vite'
import { RpcClient } from './rpc.ts'

const DAEMON_HOST = '127.0.0.1'
const DAEMON_PORT = 6931
const DAEMON_START_TIMEOUT_MS = 30_000
const PAGE_START_TIMEOUT_MS = 30_000
const VIEWPORT = { width: 1440, height: 900 }

const E2E_DIR = path.dirname(fileURLToPath(import.meta.url))
const WEB_ROOT = path.resolve(E2E_DIR, '..')
const WEM_RS_ROOT = path.resolve(WEB_ROOT, '..', 'wem-rs')
const SHOTS_DIR = path.join(E2E_DIR, 'shots')

export interface Wem {
  /** puppeteer 的页：已打开应用首页，首屏渲染完、/ws 已握手 */
  page: Page
  /** 直连 daemon 的 JSON-RPC 调用，准备数据和断言用 */
  rpc: <T = unknown>(method: string, params?: unknown) => Promise<T>
  /** 逐个字符键入，走实体键盘路径：拉丁字符每个一组 keydown / keypress / keyup，中文等没有对应按键的字符逐个 insertText；全程没有 composition */
  type: (text: string, delay?: number) => Promise<void>
  /** 输入法上屏：整段文本走 composition 提交（compositionstart → compositionupdate → compositionend） */
  commitText: (text: string) => Promise<void>
  /** 截当前视口到 e2e/shots/<name>.png（覆盖同名），返回绝对路径 */
  shot: (name: string) => Promise<string>
  /** 页面地址（开发服务器） */
  readonly origin: string
  readonly daemonPort: number
  /** daemon 的数据根，在系统临时目录下，回调结束后随沙箱一起删 */
  readonly dataDir: string
  /** 沙箱里一个空文件夹，给用例打开成工作空间；随沙箱一起删 */
  readonly workspaceDir: string
}

export async function withWem<T>(body: (wem: Wem) => Promise<T>): Promise<T> {
  // 开发服务器的代理目标和 daemon 子进程的端口是同一个事实：WEM_PORT
  //（electron.vite.config.ts 加载时读它算代理目标，daemon 子进程继承它）
  process.env['WEM_PORT'] = String(DAEMON_PORT)
  await assertDaemonPortFree()
  await mkdir(SHOTS_DIR, { recursive: true })

  const cleanup: Array<() => Promise<void>> = []
  try {
    const t0 = performance.now()
    const sandbox = await makeSandbox()
    // daemon 刚死、杀软正在扫新建的 wem.db 时目录会短暂被占，多等几轮再放弃
    cleanup.push(() => rm(sandbox.root, { recursive: true, force: true, maxRetries: 20, retryDelay: 250 }))

    const daemon = await startDaemon(sandbox)
    cleanup.push(daemon.stop)
    const rpc = await RpcClient.connect(`ws://${DAEMON_HOST}:${DAEMON_PORT}/ws`)
    cleanup.push(() => rpc.close())
    const tDaemon = performance.now()
    console.log(`[e2e] daemon 就绪 ${elapsed(t0, tDaemon)}：${DAEMON_HOST}:${DAEMON_PORT}，数据目录 ${sandbox.data}`)

    const devServer = await startDevServer()
    cleanup.push(() => devServer.close())
    const tVite = performance.now()
    console.log(`[e2e] 开发服务器就绪 ${elapsed(tDaemon, tVite)}：${devServer.origin}`)

    const app = await openApp(devServer.origin)
    cleanup.push(() => app.browser.close())
    const tPage = performance.now()
    console.log(`[e2e] 页面就绪 ${elapsed(tVite, tPage)}：首屏已渲染，/ws 已握手；环境总用时 ${elapsed(t0, tPage)}`)

    return await body({
      page: app.page,
      rpc: <T>(method: string, params?: unknown) => rpc.call<T>(method, params),
      type: (text, delay) => app.page.keyboard.type(text, { delay }),
      commitText: (text) => commitText(app.cdp, text),
      shot: (name) => screenshot(app.page, name),
      origin: devServer.origin,
      daemonPort: DAEMON_PORT,
      dataDir: sandbox.data,
      workspaceDir: sandbox.workspace,
    })
  } finally {
    for (const finish of cleanup.reverse()) {
      try {
        await finish()
      } catch (error) {
        console.error('[e2e] 收尾出错（继续收拾剩下的）:', error)
      }
    }
  }
}

// ─── daemon ─────────────────────────────────────────────────────

interface Sandbox {
  root: string
  /** WEM_DATA_ROOT */
  data: string
  /** USERPROFILE / HOME */
  home: string
  /** 一个空文件夹，打开成工作空间用 */
  workspace: string
}

/** 6931 上已经有人在应答就停：那可能是你自己起的 daemon，自测台不动它，也不共用它 */
async function assertDaemonPortFree(): Promise<void> {
  let answer: string
  try {
    const res = await fetch(`http://${DAEMON_HOST}:${DAEMON_PORT}/api/v1/health`, {
      signal: AbortSignal.timeout(1_000),
    })
    answer = res.ok ? await res.text() : `HTTP ${res.status}`
  } catch {
    return
  }
  throw new Error(`端口 ${DAEMON_PORT} 已有服务在应答（${answer}），自测台不会动它，请先停掉再跑`)
}

/** 系统临时目录下的沙箱：data 给 WEM_DATA_ROOT，home 给 USERPROFILE / HOME */
async function makeSandbox(): Promise<Sandbox> {
  const root = await mkdtemp(path.join(tmpdir(), 'wem-e2e-'))
  const data = path.join(root, 'data')
  const home = path.join(root, 'home')
  const workspace = path.join(root, 'workspace')
  await Promise.all([mkdir(data), mkdir(home), mkdir(workspace)])
  return { root, data, home, workspace }
}

interface Daemon {
  /** 收走自己拉起的 daemon；它已经自己退了（退休）就什么都不做 */
  stop: () => Promise<void>
}

/**
 * 数据隔离靠三个环境变量，缺一不可：
 * - WEM_DATA_ROOT：数据根（wem.db、wem.json、logs、sessions、notes）整个搬进沙箱
 *   （wem-protocol paths.rs：它的优先级最高）；
 * - WEM_ENV=dev：debug 构建本来就是开发模式，显式写死是为了换一个 exe 跑也不变；
 * - USERPROFILE / HOME：权限配置（wem-agent permission/config.rs）和全局助手工作区
 *   （wem-protocol project.rs 的 wem_home）是直接拼家目录的，不经过 data_root——
 *   不把家目录搬进沙箱，daemon 仍会去读用户真实的 ~/.wem/permissions.json。
 * WEM_CONFIG / WEM_DB_PATH 能把配置或数据库单独指回真实目录，子进程环境里一律清掉。
 *
 * 启动参数与 Electron 主进程拉 daemon 时一致（daemon --host 127.0.0.1 --port N）。
 */
async function startDaemon(sandbox: Sandbox): Promise<Daemon> {
  const bin = await ensureDaemonBinary()
  await warnIfDaemonStale(bin)
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    WEM_ENV: 'dev',
    WEM_PORT: String(DAEMON_PORT),
    WEM_DATA_ROOT: sandbox.data,
    USERPROFILE: sandbox.home,
    HOME: sandbox.home,
    RUST_LOG: 'info',
  }
  delete env['WEM_CONFIG']
  delete env['WEM_DB_PATH']

  const child = spawn(bin, ['daemon', '--host', DAEMON_HOST, '--port', String(DAEMON_PORT)], {
    cwd: sandbox.root,
    env,
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  const exited = new Promise<void>((resolve) => child.once('exit', () => resolve()))
  // dev 模式的日志同时打到 stdout；起不来时这是唯一能看到原因的地方，留最后一段
  let log = ''
  const keep = (chunk: Buffer) => {
    log = (log + chunk.toString()).slice(-16_384)
  }
  child.stdout?.on('data', keep)
  child.stderr?.on('data', keep)
  try {
    await waitHealthy(child, () => log)
  } catch (error) {
    // 起不来也不能把半死的进程留在 6931 上
    child.kill()
    throw error
  }

  return {
    async stop() {
      if (child.exitCode !== null || child.signalCode !== null) return
      child.kill()
      await exited
    },
  }
}

/** wem.exe 不在就 cargo build -p wem；WEM_DAEMON_BIN 指定的路径不在则直接报错，不猜该编译什么 */
async function ensureDaemonBinary(): Promise<string> {
  const bin =
    process.env['WEM_DAEMON_BIN'] ??
    path.join(WEM_RS_ROOT, 'target', 'debug', process.platform === 'win32' ? 'wem.exe' : 'wem')
  try {
    await access(bin)
    return bin
  } catch {
    // 不在就编译
  }
  if (process.env['WEM_DAEMON_BIN']) throw new Error(`WEM_DAEMON_BIN 指向的 ${bin} 不存在`)
  console.log(`[e2e] 没有 ${bin}，先 cargo build -p wem（首次可能要几分钟）`)
  await run('cargo', ['build', '-p', 'wem'], WEM_RS_ROOT)
  return bin
}

/**
 * daemon 比源码旧时 RPC 形状可能对不上（源码里的协议 vs 跑着的旧 exe），表现为莫名其妙的
 * -32602。提前说一声，省得对着错误码猜。Windows 上正在跑的 wem.exe 被占用，重新 build
 * 前得先停掉它。
 */
async function warnIfDaemonStale(bin: string): Promise<void> {
  const exeTime = (await stat(bin)).mtimeMs
  const sources = await readdir(path.join(WEM_RS_ROOT, 'crates'), { recursive: true, withFileTypes: true })
  let sourceTime = 0
  for (const entry of sources) {
    if (!entry.isFile() || !entry.name.endsWith('.rs')) continue
    sourceTime = Math.max(sourceTime, (await stat(path.join(entry.parentPath, entry.name))).mtimeMs)
  }
  if (sourceTime > exeTime) {
    const when = (ms: number) => new Date(ms).toLocaleString('zh-CN', { hour12: false })
    console.warn(
      `[e2e] 注意：${bin} 比源码旧（exe ${when(exeTime)}，最新源码 ${when(sourceTime)}），RPC 形状可能对不上；重新 cargo build -p wem 前先停掉正在用它的 wem 进程`,
    )
  }
}

function run(command: string, args: string[], cwd: string): Promise<void> {
  return new Promise((resolve, reject) => {
    const child = spawn(command, args, { cwd, stdio: 'inherit' })
    child.once('error', reject)
    child.once('exit', (code) => {
      if (code === 0) resolve()
      else reject(new Error(`${command} ${args.join(' ')} 退出码 ${code}`))
    })
  })
}

/** 探活与 Electron 主进程同一条路：GET /api/v1/health */
async function waitHealthy(child: ChildProcess, log: () => string): Promise<void> {
  const deadline = Date.now() + DAEMON_START_TIMEOUT_MS
  while (Date.now() < deadline) {
    if (child.exitCode !== null || child.signalCode !== null) {
      throw new Error(`daemon 启动后立刻退出（${describeExit(child)}）：\n${log()}`)
    }
    try {
      const res = await fetch(`http://${DAEMON_HOST}:${DAEMON_PORT}/api/v1/health`, {
        signal: AbortSignal.timeout(1_000),
      })
      if (res.ok) return
    } catch {
      // 还没监听，下一轮再探
    }
    await sleep(150)
  }
  throw new Error(`daemon ${DAEMON_START_TIMEOUT_MS / 1000} 秒内没在 ${DAEMON_PORT} 应答 health：\n${log()}`)
}

function describeExit(child: ChildProcess): string {
  return child.exitCode !== null ? `退出码 ${child.exitCode}` : `信号 ${child.signalCode}`
}

// ─── 开发服务器 ─────────────────────────────────────────────────

interface DevServer {
  origin: string
  close: () => Promise<void>
}

/**
 * 直接用 electron-vite dev 的 renderer 段（root、插件、别名、/api 与 /ws 代理），代理规则
 * 只有一份。electron-vite 的配置不能整个喂给 vite（main / preload 段会炸），所以先
 * loadConfigFromFile 再只取 renderer。代理目标是加载时由 resolveDaemonPort 读 WEM_PORT
 * 算出的，withWem 已把它设成 6931。端口被占（比如 electron-vite dev 正开着）vite 会顺延。
 */
async function startDevServer(): Promise<DevServer> {
  const loaded = await loadConfigFromFile(
    { command: 'serve', mode: 'development' },
    path.join(WEB_ROOT, 'electron.vite.config.ts'),
    WEB_ROOT,
  )
  const renderer = (loaded?.config as ElectronViteConfig | undefined)?.renderer
  if (!renderer) throw new Error('electron.vite.config.ts 里没有 renderer 段，开发服务器不知道怎么起')
  const server = await createServer({ ...renderer, configFile: false })
  await server.listen()
  const origin = server.resolvedUrls?.local[0]
  if (!origin) {
    await server.close()
    throw new Error('vite 起来了但没报出本地地址')
  }
  return { origin, close: () => server.close() }
}

// ─── 浏览器 ─────────────────────────────────────────────────────

interface App {
  browser: Browser
  page: Page
  cdp: CDPSession
}

async function openApp(origin: string): Promise<App> {
  const browser = await puppeteer.launch({
    executablePath: findBrowser(),
    headless: true,
    args: ['--no-first-run', '--no-default-browser-check', '--disable-extensions'],
  })
  try {
    const page = await browser.newPage()
    await page.setViewport(VIEWPORT)
    // 页面里的报错原样转出来：看不见屏幕时，这是画面之外唯一的线索
    page.on('pageerror', (error) => console.error(`[page] 未捕获异常: ${String(error)}`))
    page.on('console', (msg) => {
      if (msg.type() === 'error') console.error(`[page] ${msg.text()}`)
    })

    const cdp = await page.createCDPSession()
    await cdp.send('Network.enable')
    const handshake = pageWsHandshake(cdp)

    await page.goto(origin, { waitUntil: 'load' })
    await waitForFirstScreen(page)
    await handshake
    await settleAfterReloads(page)
    await page.evaluate(async () => {
      await document.fonts.ready
    })
    return { browser, page, cdp }
  } catch (error) {
    await browser.close()
    throw error
  }
}

/** 首屏超时要把人往对的地方引：界面代码没编译过时 vite 只会在上面打 [vite] 错误，页面上只剩它的错误浮层 */
async function waitForFirstScreen(page: Page): Promise<void> {
  try {
    await page.waitForFunction(firstScreenRendered, { timeout: PAGE_START_TIMEOUT_MS })
  } catch (error) {
    if (error instanceof TimeoutError) {
      throw new Error(
        `页面 ${PAGE_START_TIMEOUT_MS / 1000} 秒内没有渲染出首屏（#root 是空的）——上面若有 [vite] 转换错误，先修它`,
      )
    }
    throw error
  }
}

/** 本机浏览器：Edge 优先，没有再找 Chrome；Windows 按 Program Files 各根目录找，其他平台按常见安装路径 */
function findBrowser(): string {
  const roots = ['ProgramFiles(x86)', 'ProgramFiles', 'LOCALAPPDATA']
    .map((key) => process.env[key])
    .filter((root): root is string => root !== undefined)
  const windows = [
    ...roots.map((root) => path.join(root, 'Microsoft', 'Edge', 'Application', 'msedge.exe')),
    ...roots.map((root) => path.join(root, 'Google', 'Chrome', 'Application', 'chrome.exe')),
  ]
  const posix = [
    '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge',
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    '/usr/bin/google-chrome',
    '/usr/bin/chromium',
  ]
  const candidates = process.platform === 'win32' ? windows : posix
  const found = candidates.find((file) => existsSync(file))
  if (!found) throw new Error(`本机没找到 Edge 或 Chrome（找过：${candidates.join('；')}）`)
  return found
}

/** 首屏已渲染：React 挂进了 #root。只看挂载，不看具体界面元素，界面重写不受影响 */
function firstScreenRendered(): boolean {
  const root = document.getElementById('root')
  return root !== null && root.childElementCount > 0
}

/**
 * 页面自己到 /ws 的握手结果：101 算连上，别的状态码（比如 Origin 被拦的 403）立刻报错。
 * vite 的 HMR 也是 WS，按 URL 路径区分。
 */
function pageWsHandshake(cdp: CDPSession): Promise<void> {
  const handshake = new Promise<void>((resolve, reject) => {
    const urls = new Map<string, string>()
    const timer = setTimeout(
      () => reject(new Error(`页面 ${PAGE_START_TIMEOUT_MS / 1000} 秒内没有连上 /ws`)),
      PAGE_START_TIMEOUT_MS,
    )
    // 首屏先失败时没人再等它：定时器别拖着进程不退，迟到的拒绝也别变成没人处理
    timer.unref()
    cdp.on('Network.webSocketCreated', (event) => urls.set(event.requestId, event.url))
    cdp.on('Network.webSocketHandshakeResponseReceived', (event) => {
      const url = urls.get(event.requestId)
      if (url === undefined || new URL(url).pathname !== '/ws') return
      clearTimeout(timer)
      if (event.response.status === 101) resolve()
      else reject(new Error(`页面连 /ws 被拒（HTTP ${event.response.status}）`))
    })
  })
  handshake.catch(() => {})
  return handshake
}

/** vite 发现新依赖会整页重载；首屏出来后再等一段没有导航的时间，回调拿到的才是稳定的页面 */
async function settleAfterReloads(page: Page): Promise<void> {
  let navigations = 0
  page.on('framenavigated', (frame) => {
    if (frame === page.mainFrame()) navigations++
  })
  for (;;) {
    const seen = navigations
    await sleep(800)
    if (navigations === seen) return
    await page.waitForFunction(firstScreenRendered, { timeout: PAGE_START_TIMEOUT_MS })
  }
}

/**
 * 输入法上屏：先以 composition 呈现整段文本，再一次提交。走的是 Chromium 的 IME 通道：
 * Input.imeSetComposition 产生 compositionstart / compositionupdate；CDP 没有单独的
 * 提交命令，Input.insertText 走的是浏览器的 ImeCommitText——有进行中的 composition
 * 就先结束它（compositionend），再把文本作为 insertText 上屏，和真实输入法上屏同一条路。
 * 编辑器收到的这一串事件和键盘逐字敲进去的不同，这正是要分开模拟的原因。
 */
async function commitText(cdp: CDPSession, text: string): Promise<void> {
  await cdp.send('Input.imeSetComposition', {
    text,
    selectionStart: text.length,
    selectionEnd: text.length,
  })
  await cdp.send('Input.insertText', { text })
}

async function screenshot(page: Page, name: string): Promise<string> {
  if (!/^[A-Za-z0-9][A-Za-z0-9._-]*$/.test(name)) {
    throw new Error(`截图名只能用字母、数字、点、横线、下划线：${name}`)
  }
  const file = path.join(SHOTS_DIR, `${name}.png`)
  await page.screenshot({ path: file })
  return file
}

function elapsed(from: number, to: number): string {
  return `${Math.round(to - from)} ms`
}