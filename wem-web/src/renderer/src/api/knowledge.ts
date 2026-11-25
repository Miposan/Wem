/**
 * 知识库的接口：文档和块都从这里读写。
 *
 * 打开一篇文档拿到整棵树和版本号。每一次改动都可以带上版本号，交回改完的树和新的
 * 版本号。文档在调用方读过之后被别人改过，带上旧版本号的改动会被拒绝，见 isStale。
 */
import type { Backlink } from './generated/Backlink'
import type { BlockLookup } from './generated/BlockLookup'
import { rpcMethods, rpcNotifications } from './generated/rpcMethods'
import { RpcError, wsClient } from './ws'
import type {
  BlockChange,
  BlockNode,
  DocumentSnapshot,
  DocumentSummary,
  Position,
  SearchHit,
} from '@/types/knowledge'

// ─── 文档 ────────────────────────────────────────────────────────

/** 空间里的全部文档，按所在的路径排。 */
export function listDocuments(): Promise<DocumentSummary[]> {
  return wsClient
    .rpc<{ documents: DocumentSummary[] }>(rpcMethods.documents_list)
    .then((result) => result.documents)
}

/** 打开一篇文档。 */
export function openDocument(docId: string): Promise<DocumentSnapshot> {
  return wsClient.rpc<DocumentSnapshot>(rpcMethods.documents_get, { doc_id: docId })
}

/**
 * 新建一篇空文档。folder 是相对空间根的文件夹，空串就是根；文件夹不在会一并建出来。
 */
export function createDocument(title: string, folder = ''): Promise<DocumentSnapshot> {
  return wsClient.rpc<DocumentSnapshot>(rpcMethods.documents_create, { title, folder })
}

/** 改标题。文件名跟着标题走。 */
export function renameDocument(
  docId: string,
  title: string,
  version?: string | null,
): Promise<DocumentSnapshot> {
  return wsClient.rpc<DocumentSnapshot>(rpcMethods.documents_rename, {
    doc_id: docId,
    title,
    version,
  })
}

/** 换一个文件夹。 */
export function moveDocument(
  docId: string,
  folder: string,
  version?: string | null,
): Promise<DocumentSnapshot> {
  return wsClient.rpc<DocumentSnapshot>(rpcMethods.documents_move, {
    doc_id: docId,
    folder,
    version,
  })
}

/** 删掉一篇文档。删除是永久的。 */
export function deleteDocument(docId: string, version?: string | null): Promise<void> {
  return wsClient
    .rpc(rpcMethods.documents_delete, { doc_id: docId, version })
    .then(() => undefined)
}

// ─── 块 ─────────────────────────────────────────────────────────

/** 插入一个块，连同它的子块。block 的 id 由调用方生成。 */
export function insertBlock(
  docId: string,
  at: Position,
  block: BlockNode,
  version?: string | null,
): Promise<DocumentSnapshot> {
  return wsClient.rpc<DocumentSnapshot>(rpcMethods.blocks_insert, {
    doc_id: docId,
    at,
    block,
    version,
  })
}

/**
 * 改一个块。没给的地方不动，content 和 reference 给 null 是清掉。
 * set_props 设属性，remove_props 删属性，先后按这个顺序。
 */
export function updateBlock(
  docId: string,
  blockId: string,
  change: BlockChange,
  version?: string | null,
): Promise<DocumentSnapshot> {
  return wsClient.rpc<DocumentSnapshot>(rpcMethods.blocks_update, {
    doc_id: docId,
    block_id: blockId,
    change,
    version,
  })
}

/** 把一个块连同子块挪到别的位置。 */
export function moveBlock(
  docId: string,
  blockId: string,
  to: Position,
  version?: string | null,
): Promise<DocumentSnapshot> {
  return wsClient.rpc<DocumentSnapshot>(rpcMethods.blocks_move, {
    doc_id: docId,
    block_id: blockId,
    to,
    version,
  })
}

/** 删掉一个块，连同它的子块。 */
export function deleteBlock(
  docId: string,
  blockId: string,
  version?: string | null,
): Promise<DocumentSnapshot> {
  return wsClient.rpc<DocumentSnapshot>(rpcMethods.blocks_delete, {
    doc_id: docId,
    block_id: blockId,
    version,
  })
}

/**
 * 搜正文。docId 给了就只搜那一篇。最多回 limit 条，后端另有自己的上限。
 * 命中带回正文，界面直接拿它显示。
 */
export function searchBlocks(
  query: string,
  docId?: string,
  limit?: number,
): Promise<SearchHit[]> {
  return wsClient
    .rpc<{ hits: SearchHit[] }>(rpcMethods.blocks_search, { query, doc_id: docId, limit })
    .then((result) => result.hits)
}

// ─── 通知 ────────────────────────────────────────────────────────

/** 一篇文档变了：新建、改标题、换了文件夹、改了内容。带着 doc_id。 */
export const DOCUMENT_CHANGED = rpcNotifications.document_changed
/** 一篇文档被删了。带着 doc_id。 */
export const DOCUMENT_DELETED = rpcNotifications.document_deleted

// ─── 引用 ────────────────────────────────────────────────────────

/**
 * 谁引用了它。给 block_id 查指向这个块的引用，给 doc_id 查指向这篇文档本身的
 * 和指向它任意一个块的引用，两个只能给一个。每一条带着引用方的正文和它所在文档的标题。
 */
export function blockRefs(target: { block_id: string } | { doc_id: string }): Promise<Backlink[]> {
  return wsClient
    .rpc<{ refs: Backlink[] }>(rpcMethods.blocks_refs, target)
    .then((result) => result.refs)
}

/**
 * 按 ID 找块：它所在的文档，和块本身。给悬浮预览和失效引用检查用。
 * 找不到的块交回 block 为 null。
 */
export function lookupBlocks(blockIds: string[]): Promise<BlockLookup[]> {
  return wsClient
    .rpc<{ blocks: BlockLookup[] }>(rpcMethods.blocks_lookup, { block_ids: blockIds })
    .then((result) => result.blocks)
}

// ─── 错误 ────────────────────────────────────────────────────────

// 后端 jsonrpc.rs 里定的错误码
const NOT_FOUND = -32001
const STALE = -32002

/** 文档在调用方读过之后被别人改过，这一步没有保存。重新打开再 redo。 */
export function isStale(error: unknown): boolean {
  return error instanceof RpcError && error.code === STALE
}

/** 要改的文档或块已经不在了。 */
export function isNotFound(error: unknown): boolean {
  return error instanceof RpcError && error.code === NOT_FOUND
}
