/**
 * API 基础设施 — 共享 axios 实例工厂与错误类型
 */

import axios from 'axios'
import { API_BASE_URL } from '@/lib/utils'
import { getDaemonToken } from './auth'

/** 统一响应格式（后端 ApiResponse） */
interface ApiResponse<T = unknown> {
  code: number
  msg: string
  data?: T
}

// ─── Error ───

export class ApiError extends Error {
  public status: number
  public code: number

  constructor(status: number, code: number, msg: string) {
    super(msg)
    this.name = 'ApiError'
    this.status = status
    this.code = code
  }
}

// ─── 工厂 ───

export interface ClientOptions {
  /** 请求超时 ms */
  timeout?: number
  /** 是否挂载 ApiResponse 解包拦截器 */
  unwrap?: boolean
}

export function createApiClient(options: ClientOptions = {}) {
  const { timeout = 10_000, unwrap = false } = options

  const instance = axios.create({
    baseURL: API_BASE_URL,
    headers: { 'Content-Type': 'application/json' },
    timeout,
  })

  // 所有 HTTP 接口都要求带连接钥匙（health 除外，但走这里的没有 health）
  instance.interceptors.request.use(async (config) => {
    const token = await getDaemonToken()
    if (token) config.headers.Authorization = `Bearer ${token}`
    return config
  })

  if (unwrap) {
    instance.interceptors.response.use(
      (res) => {
        const body = res.data as ApiResponse
        if (body.code !== 0) {
          return Promise.reject(new ApiError(res.status, body.code, body.msg))
        }
        res.data = body.data
        return res
      },
      (error) => {
        if (error.response) {
          const body = error.response.data as ApiResponse
          const code = body?.code ?? error.response.status
          const msg = body?.msg ?? error.message
          return Promise.reject(new ApiError(error.response.status, code, msg))
        }
        return Promise.reject(error)
      },
    )
  }

  return instance
}
