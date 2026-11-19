/**
 * daemon 生命周期托管（探测优先，与 Electron 端同一纪律）
 *
 * 1. 探测 health（2s 超时）——在线即复用（可能是 TUI 拉起的），退出不动它
 * 2. 未在线 → 按 wem.daemonPath → dev 目录 → PATH 找 wem 可执行文件，
 *    拉起 `wem daemon`（daemon 自带退休机制：客户端断开后自行退出）
 * 3. 轮询 health 等就绪（最多 10s）
 *
 * 端口不是本扩展的自由选择——它是协议常量，取值见 resolveDaemonPort。
 */
import * as vscode from 'vscode'
import { spawn } from 'node:child_process'
import { execFileSync, type ChildProcess } from 'node:child_process'
import fs from 'node:fs'
import path from 'node:path'

export const DAEMON_HOST = '127.0.0.1'

// ─── 端口 ─────────────────────────────────────────────────────

/** 协议默认端口。必须与 wem-rs wem-protocol/src/config.rs 的 DEFAULT_PORT 保持一致 */
export const PROTOCOL_DEFAULT_PORT = 6809

/** 开发构建的端口偏移。必须与 config.rs 的 default_port() 保持一致 */
const DEV_PORT_OFFSET = 1

/**
 * daemon 端口：WEM_PORT 覆盖一切 > WEM_ENV 显式指定 dev/prod > 本扩展的运行方式。
 *
 * 为什么要分开发和生产：Rust 侧 wem-protocol 的 default_port() 按构建模式取
 * 默认值（paths::is_dev：WEM_ENV 优先，否则 debug 编译算开发模式），开发构建
 * 偏移一档。开发机上 dev daemon 和正式安装的 prod daemon 常常同时在跑，错开
 * 端口是为了让它们互不误连。
 *
 * 前端如果一律连 6809：TUI 连的是 6810 上的 dev daemon，扩展拉起的是 6809 上的
 * 另一个 daemon——同一台机器两个 daemon、各写一份数据库。
 *
 * 本扩展的判断依据：ExtensionMode.Development（F5 / Extension Development Host，
 * 扩展以源码加载）时按开发构建算——那时 resolveBinary 找到的也是 wem-rs/target/debug
 * 的 debug 构建；正式安装的扩展找 PATH 上的 release 构建。WEM_ENV 显式指定时以它
 * 为准，因为拉起的 daemon 子进程继承环境变量，它自己也按 WEM_ENV 判模式。
 */
export function resolveDaemonPort(isDevExtension: boolean): number {
  // WEM_PORT 覆盖一切（与 Rust 侧 env.rs 的 resolve_port 同规则；解析不出数字就当没设）
  const override = Number.parseInt(process.env['WEM_PORT'] ?? '', 10)
  if (Number.isInteger(override) && override > 0 && override < 65536) return override
  const env = process.env['WEM_ENV']
  const isDev = env === 'dev' ? true : env === 'prod' ? false : isDevExtension
  return PROTOCOL_DEFAULT_PORT + (isDev ? DEV_PORT_OFFSET : 0)
}

/** 到 daemon 的 WebSocket 地址（宿主连的那条） */
export function wsUrl(port: number): string {
  return `ws://${DAEMON_HOST}:${port}/ws`
}

function healthUrl(port: number): string {
  return `http://${DAEMON_HOST}:${port}/api/v1/health`
}

/** 本扩展拉起并持有的 daemon 子进程（进程退出后置空；重启命令优先按端口反查） */
let daemonChild: ChildProcess | null = null

async function probe(port: number): Promise<{ version: string } | null> {
  try {
    const ctl = new AbortController()
    const timer = setTimeout(() => ctl.abort(), 2000)
    const res = await fetch(healthUrl(port), { signal: ctl.signal })
    clearTimeout(timer)
    if (!res.ok) return null
    const body = (await res.json()) as { version?: string }
    return { version: body.version ?? '' }
  } catch {
    return null
  }
}

/** 等待 daemon 就绪（轮询 health，最多 ~10s） */
async function waitReady(port: number): Promise<boolean> {
  for (let i = 0; i < 50; i++) {
    await new Promise((r) => setTimeout(r, 200))
    if (await probe(port)) return true
  }
  return false
}

/** 找 wem 可执行文件：配置 → dev 目录（仓库相对）→ PATH */
function resolveBinary(): string | null {
  const cfg = vscode.workspace.getConfiguration('wem').get<string>('daemonPath')
  if (cfg && fs.existsSync(cfg)) return cfg
  const bin = process.platform === 'win32' ? 'wem.exe' : 'wem'
  // dev：扩展源码在仓库的 wem-vscode/ 下，target 在同级 wem-rs/
  const devCandidates = [
    path.resolve(__dirname, '../../wem-rs/target/debug', bin),
    path.resolve(__dirname, '../../../wem-rs/target/debug', bin),
  ]
  for (const c of devCandidates) {
    if (fs.existsSync(c)) return c
  }
  // PATH
  try {
    const which = process.platform === 'win32' ? 'where' : 'which'
    const out = execFileSync(which, [bin], { encoding: 'utf8' }).trim().split(/\r?\n/)[0]
    if (out && fs.existsSync(out)) return out
  } catch {
    /* PATH 里没有 */
  }
  return null
}

/** 探测优先的就绪保证：在线复用；不在线按配置拉起。返回是否在线 */
export async function ensureDaemon(out: vscode.OutputChannel, port: number): Promise<boolean> {
  const running = await probe(port)
  if (running) {
    out.appendLine(`[wem] daemon 在线（version ${running.version || '未知'}），复用`)
    return true
  }
  if (!vscode.workspace.getConfiguration('wem').get<boolean>('autoStartDaemon', true)) {
    out.appendLine('[wem] daemon 未在线且已关闭自动拉起')
    return false
  }
  const bin = resolveBinary()
  if (!bin) {
    out.appendLine('[wem] 找不到 wem 可执行文件（设置 wem.daemonPath 或安装到 PATH）')
    void vscode.window.showErrorMessage(
      'Wem: 找不到 wem 可执行文件——请在设置里配置 wem.daemonPath',
    )
    return false
  }
  out.appendLine(`[wem] 拉起 daemon：${bin} daemon --host ${DAEMON_HOST} --port ${port}`)
  const child = spawn(bin, ['daemon', '--host', DAEMON_HOST, '--port', String(port)], {
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  daemonChild = child
  child.stdout?.on('data', (d) => out.append(String(d)))
  child.stderr?.on('data', (d) => out.append(String(d)))
  child.on('error', (e) => out.appendLine(`[wem] daemon 启动失败：${e.message}`))
  child.on('exit', () => {
    if (daemonChild === child) daemonChild = null
  })
  const ready = await waitReady(port)
  out.appendLine(ready ? '[wem] daemon 就绪' : '[wem] daemon 启动超时')
  return ready
}

/**
 * 收走占用本端口的 daemon（「重启 daemon」命令用；用户显式触发才做破坏性动作）。
 *
 * 只对端口上的那一个进程动手：pid 先按端口反查监听者（真相在端口上——坐在这个
 * 端口上的就是要重启的那个 daemon），查不到才退回本扩展拉起的子进程 pid。
 * 绝不按进程名通杀：用户 TUI 连着的 daemon 是同一台机器上的另一个进程，按名字
 * 杀会把用户的会话一起打断，而它根本不需要重启。
 * 返回端口是否已释放（false = 没有可收走的进程，或进程不肯退）。
 */
export async function killDaemon(port: number): Promise<boolean> {
  const pid = pidOnPort(port) ?? daemonChild?.pid ?? null
  if (pid === null) return false
  killPid(pid)
  daemonChild = null
  // 等端口释放：旧进程没退干净就拉起新的，新 daemon 会撞「拒绝访问」
  for (let i = 0; i < 20; i++) {
    await new Promise((r) => setTimeout(r, 100))
    if (pidOnPort(port) === null) return true
  }
  return false
}

/** 监听指定端口的进程 pid；查不到返回 null（没有监听者，或平台工具缺失） */
function pidOnPort(port: number): number | null {
  return process.platform === 'win32' ? pidOnPortWindows(port) : pidOnPortPosix(port)
}

/** 收走 pid：Windows 连子进程一起收（/T），POSIX 发 SIGTERM */
function killPid(pid: number): void {
  try {
    if (process.platform === 'win32') {
      execFileSync('taskkill', ['/PID', String(pid), '/T', '/F'], { stdio: 'ignore' })
    } else {
      process.kill(pid, 'SIGTERM')
    }
  } catch {
    /* 进程已退出或没有权限：结果由「端口是否释放」判断 */
  }
}

/** netstat 的监听行：本地地址带端口、外部地址是通配 :0、最后一列是 pid。
 *  状态列（LISTENING 或本地化译名）不参与匹配，因此不受系统语言影响；
 *  输出按 latin1 解码——TCP 行全是 ASCII，非 ASCII 只可能出现在状态列。 */
const WINDOWS_LISTEN_LINE = /^\s*TCP\s+\S+:(\d+)\s+\S+:0\s+\S+\s+(\d+)\s*$/i

function pidOnPortWindows(port: number): number | null {
  try {
    const out = execFileSync('netstat', ['-ano', '-p', 'TCP'], { encoding: 'latin1' })
    for (const line of out.split(/\r?\n/)) {
      const m = WINDOWS_LISTEN_LINE.exec(line)
      if (m && Number(m[1]) === port) return Number(m[2])
    }
  } catch {
    /* netstat 不可用：交给调用方降级 */
  }
  return null
}

function pidOnPortPosix(port: number): number | null {
  // lsof 最通用（macOS 自带，多数 Linux 发行版也有）：-t 只要 pid
  try {
    const out = execFileSync('lsof', ['-nP', `-tiTCP:${port}`, '-sTCP:LISTEN'], {
      encoding: 'utf8',
    })
    const pid = Number.parseInt(out.trim().split(/\s+/)[0] ?? '', 10)
    if (Number.isInteger(pid) && pid > 0) return pid
  } catch {
    /* 没有 lsof，或没有监听者 */
  }
  // 兜底：ss（iproute2，容器里常见）。-H 去掉表头，输出里带 pid=NNN
  try {
    const out = execFileSync('ss', ['-H', '-ltnp', `sport = :${port}`], { encoding: 'utf8' })
    const m = /pid=(\d+)/.exec(out)
    if (m) return Number(m[1])
  } catch {
    /* 没有 ss */
  }
  return null
}
