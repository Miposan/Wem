/**
 * knowledge API — 文档树 CRUD 封装（调 wsClient.rpc documents.*）。
 * 类型安全 + 统一入口，组件/页面用这些方法，不直接拼 method 字符串。
 */
import { wsClient } from './ws'
import type { Document, Block } from '@/types/knowledge'

// ─── documents ────────────────────────────────────────────────

export function listDocuments(): Promise<Document[]> {
  return wsClient.rpc<{ documents: Document[] }>('documents.list').then((r) => r.documents)
}

export function getDocument(docId: string): Promise<Document | null> {
  return wsClient.rpc<{ document: Document | null }>('documents.get', { id: docId }).then((r) => r.document)
}

export function createDocument(opts: {
  doc_id: string
  title: string
  parent?: string
  icon?: string
}): Promise<Document> {
  return wsClient.rpc<Document>('documents.create', opts)
}

export function renameDocument(docId: string, title: string): Promise<void> {
  return wsClient.rpc('documents.rename', { id: docId, title }).then(() => undefined)
}

export function moveDocument(docId: string, parent?: string | null): Promise<void> {
  return wsClient.rpc('documents.move', { id: docId, parent: parent ?? null }).then(() => undefined)
}

export function deleteDocument(docId: string): Promise<void> {
  return wsClient.rpc('documents.delete', { id: docId }).then(() => undefined)
}

// ─── blocks ───────────────────────────────────────────────────

export function listBlocks(docId: string): Promise<Block[]> {
  return wsClient.rpc<{ blocks: Block[] }>('blocks.list', { doc_id: docId }).then((r) => r.blocks)
}

export function createBlock(opts: {
  doc_id: string
  block_id: string
  block_type?: string
  content?: string
  parent?: string
}): Promise<Block> {
  return wsClient.rpc<Block>('blocks.create', opts)
}

export function updateBlockContent(docId: string, blockId: string, content: string): Promise<void> {
  return wsClient.rpc('blocks.update_content', { doc_id: docId, block_id: blockId, content }).then(
    () => undefined,
  )
}

export function deleteBlock(docId: string, blockId: string): Promise<void> {
  return wsClient.rpc('blocks.delete', { doc_id: docId, block_id: blockId }).then(() => undefined)
}
