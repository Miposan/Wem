/**
 * 知识库的接口：工作空间、文档和块都从这里读写。
 *
 * 工作空间是一个文件夹，由 daemon 打开，交回一个句柄。下面每个方法都把句柄当第一个参数
 * 显式带着，这里不藏一个「当前工作空间」；句柄只在这一回 daemon 进程里有效。
 *
 * 打开一篇文档拿到整棵树和版本号。每一次改动都可以带上版本号，交回改完的树和新的
 * 版本号。文档在调用方读过之后被别人改过，带上旧版本号的改动会被拒绝，见 isStale。
 */
import type { Backlink } from './generated/Backlink'
import type { BlockLookup } from './generated/BlockLookup'
import type { BlockSearch } from './generated/BlockSearch'
import type { DocumentChangeNotification } from './generated/DocumentChangeNotification'
import type { DocumentList } from './generated/DocumentList'
import { rpcMethods, rpcNotifications } from './generated/rpcMethods'
import { RpcError, wsClient } from './ws'
import type {
  BlockChange,
  BlockNode,
  DocumentSnapshot,
  DocumentSummary,
  Position,
  SearchHit,
  WorkspaceInfo,
} from '@/types/knowledge'

// ─── 工作空间 ────────────────────────────────────────────────────────

/** 打开一个文件夹成为工作空间。文件夹必须已经在；已经打开着的交回原来的句柄。 */
export function openWorkspace(path: string): Promise<WorkspaceInfo> {
  return wsClient
    .rpc<{ workspace: WorkspaceInfo }>(rpcMethods.workspaces_open, { path })
    .then((result) => result.workspace)
}

/** 在一个文件夹里初始化工作空间，然后打开它。已经初始化过的直接打开，文件夹里别的东西不动。 */
export function initWorkspace(path: string): Promise<WorkspaceInfo> {
  return wsClient
    .rpc<{ workspace: WorkspaceInfo }>(rpcMethods.workspaces_init, { path })
    .then((result) => result.workspace)
}

/** 打开着的全部工作空间，按路径排。 */
export function listWorkspaces(): Promise<WorkspaceInfo[]> {
  return wsClient
    .rpc<{ workspaces: WorkspaceInfo[] }>(rpcMethods.workspaces_list)
    .then((result) => result.workspaces)
}

/** 不再打开一个工作空间。文件夹一个字节不动。 */
export function closeWorkspace(workspace: string): Promise<void> {
  return wsClient
    .rpc(rpcMethods.workspaces_close, { workspace })
    .then(() => undefined)
}

// ─── 文档 ────────────────────────────────────────────────────────

/** 工作空间里的全部文档，按所在的路径排。 */
export function listDocuments(workspace: string): Promise<DocumentSummary[]> {
  return wsClient
    .rpc<DocumentList>(rpcMethods.documents_list, { workspace })
    .then((result) => result.documents)
}

/** 打开一篇文档。 */
export function openDocument(workspace: string, docId: string): Promise<DocumentSnapshot> {
  return wsClient.rpc<DocumentSnapshot>(rpcMethods.documents_get, { workspace, doc_id: docId })
}

/**
 * 新建一篇空文档。folder 是相对工作空间根的文件夹，空串就是根；文件夹不在会一并建出来。
 */
export function createDocument(
  workspace: string,
  title: string,
  folder = '',
): Promise<DocumentSnapshot> {
  return wsClient.rpc<DocumentSnapshot>(rpcMethods.documents_create, { workspace, title, folder })
}

/** 改标题。文件名跟着标题走。 */
export function renameDocument(
  workspace: string,
  docId: string,
  title: string,
  version?: string | null,
): Promise<DocumentSnapshot> {
  return wsClient.rpc<DocumentSnapshot>(rpcMethods.documents_rename, {
    workspace,
    doc_id: docId,
    title,
    version,
  })
}

/** 换一个文件夹。 */
export function moveDocument(
  workspace: string,
  docId: string,
  folder: string,
  version?: string | null,
): Promise<DocumentSnapshot> {
  return wsClient.rpc<DocumentSnapshot>(rpcMethods.documents_move, {
    workspace,
    doc_id: docId,
    folder,
    version,
  })
}

/** 删掉一篇文档。删除是永久的。 */
export function deleteDocument(
  workspace: string,
  docId: string,
  version?: string | null,
): Promise<void> {
  return wsClient
    .rpc(rpcMethods.documents_delete, { workspace, doc_id: docId, version })
    .then(() => undefined)
}

// ─── 块 ─────────────────────────────────────────────────────────

/** 插入一个块，连同它的子块。block 的 id 由调用方生成。 */
export function insertBlock(
  workspace: string,
  docId: string,
  at: Position,
  block: BlockNode,
  version?: string | null,
): Promise<DocumentSnapshot> {
  return wsClient.rpc<DocumentSnapshot>(rpcMethods.blocks_insert, {
    workspace,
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
  workspace: string,
  docId: string,
  blockId: string,
  change: BlockChange,
  version?: string | null,
): Promise<DocumentSnapshot> {
  return wsClient.rpc<DocumentSnapshot>(rpcMethods.blocks_update, {
    workspace,
    doc_id: docId,
    block_id: blockId,
    change,
    version,
  })
}

/** 把一个块连同子块挪到别的位置。 */
export function moveBlock(
  workspace: string,
  docId: string,
  blockId: string,
  to: Position,
  version?: string | null,
): Promise<DocumentSnapshot> {
  return wsClient.rpc<DocumentSnapshot>(rpcMethods.blocks_move, {
    workspace,
    doc_id: docId,
    block_id: blockId,
    to,
    version,
  })
}

/** 删掉一个块，连同它的子块。 */
export function deleteBlock(
  workspace: string,
  docId: string,
  blockId: string,
  version?: string | null,
): Promise<DocumentSnapshot> {
  return wsClient.rpc<DocumentSnapshot>(rpcMethods.blocks_delete, {
    workspace,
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
  workspace: string,
  query: string,
  docId?: string,
  limit?: number,
): Promise<SearchHit[]> {
  return wsClient
    .rpc<BlockSearch>(rpcMethods.blocks_search, { workspace, query, doc_id: docId, limit })
    .then((result) => result.hits)
}

// ─── 通知 ────────────────────────────────────────────────────────

/** document.changed 和 document.deleted 带的参数：哪个工作空间里的哪一篇。 */
export type DocumentEvent = DocumentChangeNotification

export function isDocumentEvent(params: unknown): params is DocumentEvent {
  if (typeof params !== 'object' || params === null) return false
  const { workspace, doc_id } = params as Record<string, unknown>
  return typeof workspace === 'string' && typeof doc_id === 'string'
}

/** 一篇文档变了：新建、改标题、换了文件夹、改了内容。参数见 DocumentEvent。 */
export const DOCUMENT_CHANGED = rpcNotifications.document_changed
/** 一篇文档被删了。参数见 DocumentEvent。 */
export const DOCUMENT_DELETED = rpcNotifications.document_deleted
/** 打开或关闭了一个工作空间。不带参数，收到的界面重新列一遍。 */
export const WORKSPACES_CHANGED = rpcNotifications.workspaces_changed

// ─── 引用 ────────────────────────────────────────────────────────

/**
 * 谁引用了它。给 block_id 查指向这个块的引用，给 doc_id 查指向这篇文档本身的
 * 和指向它任意一个块的引用，两个只能给一个。每一条带着引用方的正文和它所在文档的标题。
 */
export function blockRefs(
  workspace: string,
  target: { block_id: string } | { doc_id: string },
): Promise<Backlink[]> {
  return wsClient
    .rpc<{ refs: Backlink[] }>(rpcMethods.blocks_refs, { workspace, ...target })
    .then((result) => result.refs)
}

/**
 * 按 ID 找块：它所在的文档，和块本身。给悬浮预览和失效引用检查用。
 * 找不到的块交回 block 为 null。
 */
export function lookupBlocks(workspace: string, blockIds: string[]): Promise<BlockLookup[]> {
  return wsClient
    .rpc<{ blocks: BlockLookup[] }>(rpcMethods.blocks_lookup, { workspace, block_ids: blockIds })
    .then((result) => result.blocks)
}

// ─── 错误 ────────────────────────────────────────────────────────

// 后端 jsonrpc.rs 里定的错误码。句柄不对也是 -32001：那个工作空间没有打开
const NOT_FOUND = -32001
const STALE = -32002

/** 文档在调用方读过之后被别人改过，这一步没有保存。重新打开再 redo。 */
export function isStale(error: unknown): boolean {
  return error instanceof RpcError && error.code === STALE
}

/** 要改的文档或块已经不在了，或者它所在的工作空间已经关掉了。 */
export function isNotFound(error: unknown): boolean {
  return error instanceof RpcError && error.code === NOT_FOUND
}
