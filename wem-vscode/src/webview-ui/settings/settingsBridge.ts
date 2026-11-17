/**
 * 设置面板与宿主的通道约定
 *
 * 复用对话视图的 bridge（ready 握手 / 宿主状态 / RPC 收发），设置面板只多
 * 两件事：等 daemon 连上再读配置；未保存时请求宿主关掉面板（Esc 二次确认后）。
 */
import { connect, postToHost, rpc } from '../bridge'

/** 连接闸门：等宿主报到 daemon 已连接（最多约 8 秒，之后由 RPC 报错说话） */
export function whenDaemonConnected(): Promise<void> {
  return connect()
}

/** 请求宿主关闭本面板 */
export function requestPanelClose(): void {
  postToHost({ kind: 'close' })
}

/** 面板内 RPC（方法白名单由宿主 settings_provider 一侧校验） */
export function settingsRpc<T>(method: string, params?: unknown): Promise<T> {
  return rpc<T>(method, params)
}