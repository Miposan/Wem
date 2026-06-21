/**
 * API 层 — WebSocket + JSON-RPC（迁移自 HTTP/axios）
 *
 * 已实现的 method 走 wsClient.rpc；export/import/upload/moveTree 因涉及
 * multipart/复杂 depth 暂留 HTTP（逐步迁移）。
 */

import { createApiClient } from './base'
import { wsClient } from './ws'
import type {
  Block,
  BatchReq,
  BatchResult,
  BreadcrumbResult,
  CreateBlockReq,
  CreateDocumentReq,
  DocumentChildrenResult,
  DocumentContentResult,
  MergeReq,
  MergeResult,
  MoveBlockReq,
  MoveTreeReq,
  SplitReq,
  SplitResult,
  UpdateBlockReq,
} from '@/types/api'

const api = createApiClient({ timeout: 10_000, unwrap: true })

export { ApiError } from './base'
export { wsClient } from './ws'

function post<T>(url: string, data?: unknown) {
  return api.post<T>(url, data).then((r) => r.data as T)
}

// ---- Document ----

export function listDocuments() {
  return wsClient.rpc<Block[]>('documents.list')
}
export function createDocument(req: CreateDocumentReq) {
  return wsClient.rpc<Block>('documents.create', req)
}
export function getDocument(id: string) {
  return wsClient.rpc<DocumentContentResult>('documents.get', { id })
}
export function deleteDocument(id: string) {
  return wsClient.rpc<{ id: string; document_id: string; version: number; cascade_count: number }>('documents.delete', { id })
}
export function getDocumentChildren(id: string) {
  return wsClient.rpc<DocumentChildrenResult>('documents.children', { id })
}
export function getBreadcrumb(id: string) {
  return wsClient.rpc<BreadcrumbResult>('documents.breadcrumb', { id })
}

// ---- Block ----

export function createBlock(req: CreateBlockReq) {
  return wsClient.rpc<Block>('blocks.create', req)
}
export function getBlock(id: string, includeDeleted = false) {
  return wsClient.rpc<Block>('blocks.get', { id, include_deleted: includeDeleted })
}
export function updateBlock(id: string, req: Omit<UpdateBlockReq, 'id'>) {
  return wsClient.rpc<Block>('blocks.update', { id, ...req })
}
export function deleteBlock(id: string, editor_id?: string) {
  return wsClient.rpc<{ id: string; document_id: string; version: number; cascade_count: number }>('blocks.delete', { id, editor_id })
}
export function deleteTree(id: string, editor_id?: string) {
  return wsClient.rpc<{ id: string; document_id: string; version: number; cascade_count: number }>('blocks.deleteTree', { id, editor_id })
}
export function moveBlock(id: string, req: Omit<MoveBlockReq, 'id'>) {
  return wsClient.rpc<Block>('blocks.move', { id, ...req })
}
export function splitBlock(id: string, req: Omit<SplitReq, 'id'>) {
  return wsClient.rpc<SplitResult>('blocks.split', { id, ...req })
}
export function mergeBlock(id: string, req: Omit<MergeReq, 'id'>) {
  return wsClient.rpc<MergeResult>('blocks.merge', { id, ...req })
}
export function batchBlocks(req: BatchReq) {
  return wsClient.rpc<BatchResult>('blocks.batch', req)
}

// ---- 以下暂留 HTTP（multipart/复杂 depth/未补 method）----

export function moveTree(id: string, req: Omit<MoveTreeReq, 'id'>) {
  return wsClient.rpc<Block>('blocks.moveTree', { id, ...req })
}
export async function uploadAsset(file: File): Promise<string> {
  const formData = new FormData()
  formData.append('file', file)
  const res = await api.post<{ succ_map: Record<string, string> }>('/assets/upload', formData, {
    headers: { 'Content-Type': 'multipart/form-data' },
    timeout: 30_000,
  })
  const path = Object.values(res.data.succ_map)[0]
  if (!path) throw new Error('上传失败：未返回资源路径')
  return path
}
export function getAssetUrl(relativePath: string): string {
  return `${api.defaults.baseURL}/assets/${relativePath.replace(/^assets\//, '')}`
}
export function searchDocuments(query: string) {
  return wsClient.rpc<Array<{ id: string; title: string; icon?: string; snippet: string }>>('documents.search', { query })
}
export function getTags() {
  return wsClient.rpc<Array<{ name: string; count: number }>>('tags.list')
}
export function getDocumentsByTag(tag: string) {
  return wsClient.rpc<Array<{ id: string; title: string; icon?: string }>>('tags.documents', { tag })
}
