/**
 * knowledge CRDT 字段常量 —— 与 kernel `wem-core/knowledge/storage/loro_backend.rs` 1:1 对齐。
 *
 * 文档树 = LoroMap（`"documents"`，doc_id → 字段子 map via ensureMergeableMap）
 * 内容树 = LoroTree（`"blocks"`，block 节点，meta 是 LoroMap 存 block 字段）
 */

export const INDEX_MAP = 'documents'
export const CONTENT_TREE = 'blocks'

/** doc_id 特殊值：同步文档树索引（其余同步该文档内容） */
export const INDEX_DOC_ID = 'index'

/**
 * 字段名（snake_case，对齐 kernel）。
 * document 字段存在字段子 LoroMap（ensureMergeableMap）；
 * file_ids/tags 是子 LoroMap 内的 ensureMergeableList。
 */
export const F = {
  // document 字段
  docId: 'doc_id',
  parent: 'parent_doc_id',
  title: 'title',
  icon: 'icon',
  fileIds: 'file_ids',
  tags: 'tags',
  created: 'created',
  modified: 'modified',
  author: 'author',
  permission: 'permission',
  // block 字段（内容树节点 meta）
  blockId: 'block_id',
  blockType: 'block_type',
  content: 'content',
  refId: 'ref_id',
  properties: 'properties',
} as const
