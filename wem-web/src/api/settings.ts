/**
 * Settings API — 用户设置持久化
 *
 * 后端将 settings.json 存在数据目录（数据库同级）。
 * 前端通过此模块读写完整设置对象。
 */

import axios from 'axios'
import { API_BASE_URL } from '@/lib/utils'

const api = axios.create({
  baseURL: API_BASE_URL,
  headers: { 'Content-Type': 'application/json' },
  timeout: 5_000,
})

export async function getSettings(): Promise<Record<string, unknown>> {
  const res = await api.get('/settings')
  return (res.data ?? {}) as Record<string, unknown>
}

export async function saveSettings(settings: Record<string, unknown>): Promise<void> {
  await api.put('/settings', settings)
}
