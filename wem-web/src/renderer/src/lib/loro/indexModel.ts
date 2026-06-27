/**
 * indexModel — 文档树索引副本（"index" doc）的读写
 *
 * 文档树 = LoroMap "documents"，key = doc_id → 字段子 LoroMap（ensureMergeableMap）。
 * - 标量字段（title/icon/parent/...）：字段级 LWW（agent 改某字段不覆盖用户改的另一字段）
 * - file_ids/tags：子 LoroMap 内的 ensureMergeableList（元素级 CRDT）
 * - parent_doc_id 字段引用组装层级（文件夹式）；删除级联子孙
 *
 * 与 kernel Document（snake_case）的字段一一对应，前端 DocumentView 用 camelCase。
 */

import { F, INDEX_DOC_ID, INDEX_MAP } from './constants'
import { knowledgeSync } from './sync'
import type { DocumentView } from '@/types/knowledge'

/** documents LoroMap（副本须已就绪） */
function documents() {
  return knowledgeSync.getDoc(INDEX_DOC_ID).getMap(INDEX_MAP)
}

/** document 的字段子 LoroMap（ensureMergeableMap，doc 须已存在） */
function docFields(docId: string) {
  return documents().ensureMergeableMap(docId)
}

type Fields = ReturnType<typeof docFields>

function mapStr(m: Fields, key: string): string {
  const v = m.get(key)
  return typeof v === 'string' ? v : ''
}
function mapStrOpt(m: Fields, key: string): string | undefined {
  const v = m.get(key)
  return typeof v === 'string' ? v : undefined
}

/** ensureMergeableList 字段 → string[] */
function listStrings(m: Fields, key: string): string[] {
  const list = m.ensureMergeableList(key)
  const out: string[] = []
  for (let i = 0; i < list.length; i++) {
    const v = list.get(i)
    if (typeof v === 'string') out.push(v)
  }
  return out
}

/** 字段子 map → DocumentView（doc_id 缺失返回 null） */
function fieldsToView(m: Fields): DocumentView | null {
  const docId = mapStr(m, F.docId)
  if (!docId) return null
  return {
    docId,
    title: mapStr(m, F.title),
    icon: mapStrOpt(m, F.icon),
    fileIds: listStrings(m, F.fileIds),
    tags: listStrings(m, F.tags),
    parentDocId: mapStrOpt(m, F.parent),
    created: mapStr(m, F.created),
    modified: mapStr(m, F.modified),
    author: mapStr(m, F.author) || 'system',
    permission: mapStrOpt(m, F.permission),
  }
}

// ─── 读取（React 渲染用）─────────────────────────────────────

/** 所有文档（扁平，含 parentDocId 层级信息） */
export function readAllDocuments(): DocumentView[] {
  const all = documents().getShallowValue() as Record<string, unknown>
  const out: DocumentView[] = []
  for (const docId of Object.keys(all)) {
    const v = fieldsToView(docFields(docId))
    if (v) out.push(v)
  }
  return out
}

export function readRootDocuments(): DocumentView[] {
  return readAllDocuments().filter((d) => !d.parentDocId)
}

export function readChildDocuments(parentDocId?: string): DocumentView[] {
  if (!parentDocId) return readRootDocuments()
  return readAllDocuments().filter((d) => d.parentDocId === parentDocId)
}

// ─── 操作（ensureDoc + flush 自动推同步）──────────────────────

function newId(): string {
  return crypto.randomUUID()
}
function now(): string {
  return new Date().toISOString()
}

export interface CreateDocumentOpts {
  title: string
  parentDocId?: string
  icon?: string
}

export async function createDocument(opts: CreateDocumentOpts): Promise<DocumentView> {
  await knowledgeSync.ensureDoc(INDEX_DOC_ID)
  const ts = now()
  const docId = newId()
  const f = docFields(docId)
  f.set(F.docId, docId)
  f.set(F.title, opts.title)
  if (opts.icon) f.set(F.icon, opts.icon)
  if (opts.parentDocId) f.set(F.parent, opts.parentDocId)
  f.set(F.created, ts)
  f.set(F.modified, ts)
  f.set(F.author, 'user:local')
  knowledgeSync.flush(INDEX_DOC_ID)
  return {
    docId,
    title: opts.title,
    icon: opts.icon,
    fileIds: [],
    tags: [],
    parentDocId: opts.parentDocId,
    created: ts,
    modified: ts,
    author: 'user:local',
  }
}

export async function renameDocument(docId: string, title: string): Promise<void> {
  await knowledgeSync.ensureDoc(INDEX_DOC_ID)
  docFields(docId).set(F.title, title)
  knowledgeSync.flush(INDEX_DOC_ID)
}

export async function moveDocument(docId: string, newParentDocId?: string): Promise<void> {
  await knowledgeSync.ensureDoc(INDEX_DOC_ID)
  const f = docFields(docId)
  if (newParentDocId) f.set(F.parent, newParentDocId)
  else f.delete(F.parent)
  knowledgeSync.flush(INDEX_DOC_ID)
}

export async function deleteDocument(docId: string): Promise<void> {
  await knowledgeSync.ensureDoc(INDEX_DOC_ID)
  documents().delete(docId)
  knowledgeSync.flush(INDEX_DOC_ID)
}

// ─── 副本生命周期（组件 mount 用）────────────────────────────

export function ensureIndex(): Promise<void> {
  return knowledgeSync.ensureDoc(INDEX_DOC_ID)
}
export function subscribeIndex(cb: () => void): () => void {
  return knowledgeSync.subscribe(INDEX_DOC_ID, cb)
}
