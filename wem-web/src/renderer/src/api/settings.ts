/**
 * Settings API — 用户设置持久化
 *
 * 后端将 settings.json 存在数据目录（数据库同级）。
 * 端点返回原始 JSON（不经过 ApiResponse 包装）。
 */

import { createApiClient } from './base'

const api = createApiClient({ timeout: 5_000 })

export async function getSettings(): Promise<Record<string, unknown>> {
  const res = await api.get('/settings')
  return (res.data ?? {}) as Record<string, unknown>
}

export async function saveSettings(settings: object): Promise<void> {
  await api.put('/settings', settings)
}
