/**
 * daemon 生命周期托管（探测优先，与 Electron 端同一纪律）
 *
 * 1. 探测 health（2s 超时）——在线即复用（可能是 TUI 拉起的），退出不动它
 * 2. 未在线 → 按 wem.daemonPath → dev 目录 → PATH 找 wem 可执行文件，
 *    拉起 `wem daemon`（daemon 自带退休机制：客户端断开后自行退出）
 * 3. 轮询 health 等就绪（最多 10s）
 */
import * as vscode from 'vscode'
import { spawn } from 'node:child_process'
import { execFileSync } from 'node:child_process'
import fs from 'node:fs'
import path from 'node:path'

export const DAEMON_HOST = '127.0.0.1'
export const DAEMON_PORT = 6809
export const WS_URL = `ws://${DAEMON_HOST}:${DAEMON_PORT}/ws`
const HEALTH_URL = `http://${DAEMON_HOST}:${DAEMON_PORT}/api/v1/health`

export async function probe(): Promise<{ version: string } | null> {
  try {
    const ctl = new AbortController()
    const timer = setTimeout(() => ctl.abort(), 2000)
    const res = await fetch(HEALTH_URL, { signal: ctl.signal })
    clearTimeout(timer)
    if (!res.ok) return null
    const body = (await res.json()) as { version?: string }
    return { version: body.version ?? '' }
  } catch {
    return null
  }
}

/** 等待 daemon 就绪（轮询 health，最多 ~10s） */
async function waitReady(): Promise<boolean> {
  for (let i = 0; i < 50; i++) {
    await new Promise((r) => setTimeout(r, 200))
    if (await probe()) return true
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
export async function ensureDaemon(out: vscode.OutputChannel): Promise<boolean> {
  const running = await probe()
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
  out.appendLine(`[wem] 拉起 daemon：${bin} daemon --host ${DAEMON_HOST} --port ${DAEMON_PORT}`)
  const child = spawn(
    bin,
    ['daemon', '--host', DAEMON_HOST, '--port', String(DAEMON_PORT)],
    { stdio: ['ignore', 'pipe', 'pipe'] },
  )
  child.stdout?.on('data', (d) => out.append(String(d)))
  child.stderr?.on('data', (d) => out.append(String(d)))
  child.on('error', (e) => out.appendLine(`[wem] daemon 启动失败：${e.message}`))
  const ready = await waitReady()
  out.appendLine(ready ? '[wem] daemon 就绪' : '[wem] daemon 启动超时')
  return ready
}

/** 收走外部 daemon（重启命令用；用户显式触发才做破坏性动作） */
export function killExternal(): void {
  try {
    if (process.platform === 'win32') {
      execFileSync('taskkill', ['/IM', 'wem.exe', '/F'], { stdio: 'ignore' })
    } else {
      execFileSync('pkill', ['-f', 'wem daemon'], { stdio: 'ignore' })
    }
  } catch {
    /* 没有 wem 进程时非零退出，忽略 */
  }
}
