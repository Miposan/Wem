/**
 * knowledge 类型 —— 后端 `wem-core/knowledge/model` 的前端投影。
 *
 * 后端权威架构：前端是薄客户端，直接用后端 JSON（serde snake_case），不转 camelCase。
 * 字段与后端 Document/Block 1:1 对齐。
 */

/** Document —— 文档树节点（后端 Document 的投影） */
export interface Document {
  doc_id: string
  title: string
  icon?: string
  file_ids: string[]
  tags: string[]
  parent_doc_id?: string
  created: string
  modified: string
  author: string
  /** 权限预留（当前 undefined=无限制） */
  permission?: string
}

/** BlockType（对齐后端枚举字符串：paragraph/heading/code_block/...） */
export type BlockType = string

/** Block —— 内容块（后端 Block 的投影） */
export interface Block {
  block_id: string
  block_type: BlockType
  properties: Record<string, unknown>
  content?: string
  ref_id?: string
  parent_block_id?: string
  doc_id: string
  created: string
  modified: string
  author: string
}
