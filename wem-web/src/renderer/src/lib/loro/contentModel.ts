/**
 * contentModel — 文档内容副本（各 doc_id 的内容 doc）的读写
 *
 * 操作 content LoroDoc 的 `"blocks"` LoroTree：
 * - block = LoroTreeNode，meta 存 block_id / block_type / properties(JSON) /
 *   content(Markdown 字符串) / ref_id / 时间戳 / author
 * - **文本是 Markdown 字符串**（LoroMap 字段，LWW 整块替换）—— 阶段 1，无字符级协同
 * - **结构（create/move/delete）走 LoroTree**（CRDT 协同）
 *
 * 文本编辑高频：提供 `setBlockContent`（只 set 不 flush，编辑器每键本地乐观更新）
 * + `flushDoc`（防抖/blur 后统一推增量）。结构操作低频，直接 set + flush。
 */

import type { LoroMap, LoroTreeNode } from 'loro-crdt'
import { F, CONTENT_TREE } from './constants'
import { knowledgeSync } from './sync'
import type { BlockView, BlockType } from '@/types/knowledge'

// ─── LoroMap 读取辅助 ───────────────────────────────────────

function mapStr(m: LoroMap, key: string): string {
  const v = m.get(key)
  return typeof v === 'string' ? v : ''
}
function mapStrOpt(m: LoroMap, key: string): string | undefined {
  const v = m.get(key)
  return typeof v === 'string' ? v : undefined
}
/** JSON 对象字段（properties）—— 损坏或缺失返回空对象 */
function mapJson(m: LoroMap, key: string): Record<string, unknown> {
  const v = m.get(key)
  if (typeof v !== 'string') return {}
  try {
    const o = JSON.parse(v)
    return o && typeof o === 'object' ? (o as Record<string, unknown>) : {}
  } catch {
    return {}
  }
}

// ─── 节点 ↔ BlockView ────────────────────────────────────────

function nodeToBlock(node: LoroTreeNode, docId: string): BlockView | null {
  const m = node.data
  const blockId = mapStr(m, F.blockId)
  if (!blockId) return null
  const parent = node.parent()
  return {
    blockId,
    blockType: (mapStr(m, F.blockType) || 'paragraph') as BlockType,
    properties: mapJson(m, F.properties),
    content: mapStrOpt(m, F.content),
    refId: mapStrOpt(m, F.refId),
    parentBlockId: parent ? mapStrOpt(parent.data, F.blockId) : undefined,
    docId,
    created: mapStr(m, F.created),
    modified: mapStr(m, F.modified),
    author: mapStr(m, F.author) || 'system',
  }
}

function findBlockNode(docId: string, blockId: string): LoroTreeNode | undefined {
  return knowledgeSync
    .getDoc(docId)
    .getTree(CONTENT_TREE)
    .nodes()
    .find((n) => !n.isDeleted() && mapStr(n.data, F.blockId) === blockId)
}

// ─── 读取（React 渲染用）─────────────────────────────────────

/** 所有 block（扁平，含 parentBlockId 层级信息） */
export function readBlocks(docId: string): BlockView[] {
  return knowledgeSync
    .getDoc(docId)
    .getTree(CONTENT_TREE)
    .nodes()
    .filter((n) => !n.isDeleted())
    .map((n) => nodeToBlock(n, docId))
    .filter((b): b is BlockView => b !== null)
}

/** 根 block（parent 为根） */
export function readRootBlocks(docId: string): BlockView[] {
  return knowledgeSync
    .getDoc(docId)
    .getTree(CONTENT_TREE)
    .roots()
    .map((n) => nodeToBlock(n, docId))
    .filter((b): b is BlockView => b !== null)
}

// ─── 文本编辑（高频，本地乐观 + 防抖 flush）───────────────────

/** 设置 block 文本内容（Markdown 字符串），**只改本地不 flush**。
 * 编辑器每键调用（本地立即生效）；之后由调用方防抖/blur 调 `flushDoc`。 */
export function setBlockContent(docId: string, blockId: string, content: string): void {
  const node = findBlockNode(docId, blockId)
  if (!node) throw new Error(`block not found: ${blockId}`)
  node.data.set(F.content, content)
  node.data.set(F.modified, now())
}

/** 推送当前 doc 的增量 update 到 daemon（文本防抖 / 结构操作后调用）。 */
export function flushDoc(docId: string): void {
  knowledgeSync.flush(docId)
}

// ─── 结构操作（低频，set + flush）──────────────────────────────

function newId(): string {
  return crypto.randomUUID()
}
function now(): string {
  return new Date().toISOString()
}

export interface CreateBlockOpts {
  blockType?: BlockType
  content?: string
  properties?: Record<string, unknown>
  refId?: string
  parentBlockId?: string
}

/** 新建 block。返回新建的 BlockView。 */
export async function createBlock(docId: string, opts: CreateBlockOpts = {}): Promise<BlockView> {
  await knowledgeSync.ensureDoc(docId)
  const tree = knowledgeSync.getDoc(docId).getTree(CONTENT_TREE)
  const parent = opts.parentBlockId ? findBlockNode(docId, opts.parentBlockId) : undefined
  const node = parent ? parent.createNode() : tree.createNode()

  const ts = now()
  const m = node.data
  const blockId = newId()
  m.set(F.blockId, blockId)
  m.set(F.blockType, opts.blockType ?? 'paragraph')
  if (opts.content !== undefined) m.set(F.content, opts.content)
  if (opts.refId !== undefined) m.set(F.refId, opts.refId)
  if (opts.properties && Object.keys(opts.properties).length > 0) {
    m.set(F.properties, JSON.stringify(opts.properties))
  }
  m.set(F.created, ts)
  m.set(F.modified, ts)
  m.set(F.author, 'user:local')

  knowledgeSync.flush(docId)
  return nodeToBlock(node, docId)!
}

/** 改块类型（paragraph ↔ heading ↔ code_block …），可选顺带改 properties */
export async function updateBlockType(
  docId: string,
  blockId: string,
  blockType: BlockType,
  properties?: Record<string, unknown>,
): Promise<void> {
  await knowledgeSync.ensureDoc(docId)
  const node = findBlockNode(docId, blockId)
  if (!node) throw new Error(`block not found: ${blockId}`)
  node.data.set(F.blockType, blockType)
  if (properties !== undefined) {
    if (Object.keys(properties).length === 0) node.data.delete(F.properties)
    else node.data.set(F.properties, JSON.stringify(properties))
  }
  node.data.set(F.modified, now())
  knowledgeSync.flush(docId)
}

/** 移动 block 到新父（newParentBlockId 为空 = 移到根） */
export async function moveBlock(docId: string, blockId: string, newParentBlockId?: string): Promise<void> {
  await knowledgeSync.ensureDoc(docId)
  const tree = knowledgeSync.getDoc(docId).getTree(CONTENT_TREE)
  const node = findBlockNode(docId, blockId)
  if (!node) throw new Error(`block not found: ${blockId}`)
  const newParentId = newParentBlockId ? findBlockNode(docId, newParentBlockId)?.id : undefined
  tree.move(node.id, newParentId)
  knowledgeSync.flush(docId)
}

/** 删除 block（级联子 block 由 LoroTree.delete 自动处理） */
export async function deleteBlock(docId: string, blockId: string): Promise<void> {
  await knowledgeSync.ensureDoc(docId)
  const node = findBlockNode(docId, blockId)
  if (!node) throw new Error(`block not found: ${blockId}`)
  knowledgeSync.getDoc(docId).getTree(CONTENT_TREE).delete(node.id)
  knowledgeSync.flush(docId)
}

// ─── 副本生命周期（编辑器组件 mount 用）──────────────────────

export function ensureContent(docId: string): Promise<void> {
  return knowledgeSync.ensureDoc(docId)
}
export function subscribeContent(docId: string, cb: () => void): () => void {
  return knowledgeSync.subscribe(docId, cb)
}
