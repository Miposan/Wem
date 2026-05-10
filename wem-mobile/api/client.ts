/**
 * API Client — RN 原生 fetch
 *
 * 与 web 端共享 types，独立实现 HTTP 层。
 */

import { Platform } from 'react-native'
import type {
  ApiResponse,
  Block,
  CreateDocumentReq,
  DocumentContentResult,
} from '../types'

const BASE_URL = Platform.OS === 'android'
  ? 'http://10.0.2.2:6809/api/v1'
  : 'http://localhost:6809/api/v1'

class ApiError extends Error {
  status: number
  code: number
  constructor(status: number, code: number, msg: string) {
    super(msg)
    this.name = 'ApiError'
    this.status = status
    this.code = code
  }
}

async function post<T>(path: string, body?: unknown): Promise<T> {
  const res = await fetch(`${BASE_URL}${path}`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: body ? JSON.stringify(body) : undefined,
  })
  const data: ApiResponse<T> = await res.json()
  if (data.code !== 0) throw new ApiError(res.status, data.code, data.msg)
  return data.data
}

// ─── Document ───

export function listDocuments() {
  return post<Block[]>('/documents/list')
}

export function createDocument(req: CreateDocumentReq) {
  return post<Block>('/documents', req)
}

export function getDocument(id: string) {
  return post<DocumentContentResult>('/documents/get', { id })
}

export function updateBlock(id: string, req: { content?: string }) {
  return post<Block>('/blocks/update', { id, ...req })
}
