/**
 * daemon 进程的精确操作：按端口找监听者 pid，按 pid 收走
 *
 * 为什么不按进程名杀：本机可能同时有多个 wem 相关进程——TUI 连着的 daemon、
 * 另一个端口上的开发 daemon、agent 正在跑的 shell。taskkill /IM wem.exe 之类的
 * 通杀会把用户正在用的会话一起打断，而版本对齐只需要收走一个进程。
 *
 * 端口能唯一指认那个进程：我们刚对 127.0.0.1:<port> 探活过，坐在那个端口上的
 * 监听者就是它，杀它就够了。
 */

import { execFileSync } from 'node:child_process'

/** 监听指定端口的进程 pid；查不到返回 null（没有监听者，或平台工具缺失） */
export function pidOnPort(port: number): number | null {
  return process.platform === 'win32' ? pidOnPortWindows(port) : pidOnPortPosix(port)
}

/** 收走 pid：Windows 连子进程一起收（+T），POSIX 发 SIGTERM */
export function killPid(pid: number): void {
  try {
    if (process.platform === 'win32') {
      execFileSync('taskkill', ['/PID', String(pid), '/T', '/F'], { stdio: 'ignore' })
    } else {
      process.kill(pid, 'SIGTERM')
    }
  } catch {
    // 进程已退出或没有权限：结果由调用方按「端口是否释放」判断
  }
}

// ─── 平台实现 ───────────────────────────────────────────────

/** netstat 的监听行：本地地址带端口、外部地址是通配 :0、最后一列是 pid。
 *  状态列（LISTENING / 本地化译名）不参与匹配，因此不受系统语言影响；
 *  输出按 latin1 解码（TCP 行全是 ASCII，非 ASCII 只会出现在状态列）。 */
const WINDOWS_LISTEN_LINE = /^\s*TCP\s+\S+:(\d+)\s+\S+:0\s+\S+\s+(\d+)\s*$/i

function pidOnPortWindows(port: number): number | null {
  try {
    const out = execFileSync('netstat', ['-ano', '-p', 'TCP'], { encoding: 'latin1' })
    for (const line of out.split(/\r?\n/)) {
      const m = WINDOWS_LISTEN_LINE.exec(line)
      if (m && Number(m[1]) === port) return Number(m[2])
    }
  } catch {
    // netstat 不可用：交给调用方降级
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
    // 没有 lsof，或没有监听者
  }
  // 兜底：ss（iproute2，容器里常见）。-H 去掉表头，输出里带 pid=NNN
  try {
    const out = execFileSync('ss', ['-H', '-ltnp', `sport = :${port}`], { encoding: 'utf8' })
    const m = /pid=(\d+)/.exec(out)
    if (m) return Number(m[1])
  } catch {
    // 没有 ss
  }
  return null
}