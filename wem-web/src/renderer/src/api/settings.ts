/**
 * Settings API — 用户设置持久化（WS RPC settings.get/set）
 *
 * 后端将 settings.json 存在数据目录（数据库同级），不关心 schema（前端校验）。
 * 随 HTTP settings 端点退役，统一走 WS JSON-RPC。
 */

import { wsClient } from './ws'

export async function getSettings(): Promise<Record<string, unknown>> {
  return wsClient.rpc<Record<string, unknown>>('settings.get')
}

export async function saveSettings(settings: object): Promise<void> {
  await wsClient.rpc('settings.set', { settings })
}
