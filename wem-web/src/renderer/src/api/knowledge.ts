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

export function getBlock(docId: string, blockId: string): Promise<Block | null> {
  return wsClient
    .rpc<{ block: Block | null }>('blocks.get', { doc_id: docId, block_id: blockId })
    .then((r) => r.block)
}

export function createBlock(opts: {
  doc_id: string
  block_id: string
  block_type?: string
  content?: string
  /** 类型相关属性（heading.level / code_block.language / list.ordered / ...） */
  properties?: Record<string, unknown>
  /** 父块 ID（undefined / null = 文档根） */
  parent?: string | null
  /** 排到指定兄弟块之后（优先级高于 before；省略则 append 到 parent 末尾） */
  after?: string
  /** 排到指定兄弟块之前 */
  before?: string
}): Promise<Block> {
  return wsClient.rpc<Block>('blocks.create', opts)
}

export function updateBlockContent(docId: string, blockId: string, content: string): Promise<void> {
  return wsClient.rpc('blocks.update_content', { doc_id: docId, block_id: blockId, content }).then(
    () => undefined,
  )
}

/**
 * 组合更新块（convert / 结构变更用）：type / content / properties 任选。
 * 后端 `blocks.update` 按存在性应用，一次广播。
 */
export function updateBlock(
  docId: string,
  blockId: string,
  opts: {
    block_type?: string
    content?: string
    properties?: Record<string, unknown>
  },
): Promise<void> {
  return wsClient
    .rpc('blocks.update', { doc_id: docId, block_id: blockId, ...opts })
    .then(() => undefined)
}

/**
 * 移动块。三选一指定目标（优先级 after > before > parent）：
 * - `after`：排到指定兄弟块之后（跨父重排，Loro mov_after）
 * - `before`：排到指定兄弟块之前（Loro mov_before）
 * - `parent`：挂到新父块下 append（None = 提升为文档根）
 *
 * 拖拽 before/after、列表缩进/反缩进、heading 嵌套都通过这三者表达。子树自动跟随。
 */
export function moveBlock(
  docId: string,
  blockId: string,
  target: { after?: string; before?: string; parent?: string | null },
): Promise<void> {
  return wsClient
    .rpc('blocks.move', { doc_id: docId, block_id: blockId, ...target })
    .then(() => undefined)
}

export function deleteBlock(docId: string, blockId: string): Promise<void> {
  return wsClient.rpc('blocks.delete', { doc_id: docId, block_id: blockId }).then(() => undefined)
}
