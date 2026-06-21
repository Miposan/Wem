/**
 * API Client — WebSocket + JSON-RPC（迁移自 RN fetch）
 *
 * 与 web 端共享 types，WS 层独立实现（RN 全局 WebSocket）。
 */

import type {
  Block,
  CreateDocumentReq,
  DocumentContentResult,
} from '../types'
import { wsClient } from './ws'

export { wsClient } from './ws'

// ─── Document ───

export function listDocuments() {
  return wsClient.rpc<Block[]>('documents.list')
}

export function createDocument(req: CreateDocumentReq) {
  return wsClient.rpc<Block>('documents.create', req)
}

export function getDocument(id: string) {
  return wsClient.rpc<DocumentContentResult>('documents.get', { id })
}

export function updateBlock(id: string, req: { content?: string }) {
  return wsClient.rpc<Block>('blocks.update', { id, ...req })
}
