/**
 * auth — daemon 连接钥匙（renderer 侧）
 *
 * 钥匙存在本地数据根的 token 文件里，网页（包括渲染进程自己）读不到磁盘
 * 文件，只能经 Electron 主进程的 IPC 转发拿。非 Electron 环境返回空串
 * （开发调试用；空钥匙会被 daemon 拒绝）。
 */

let tokenPromise: Promise<string> | null = null

/** 拿钥匙（整个应用生命周期只取一次，缓存结果） */
export function getDaemonToken(): Promise<string> {
  tokenPromise ??= window.electronFS?.getDaemonToken().catch(() => '') ?? Promise.resolve('')
  return tokenPromise
}
