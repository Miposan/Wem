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

/** BlockType（对齐后端 BlockType 枚举 snake_case） */
export type BlockType =
  | 'paragraph'
  | 'heading'
  | 'list'
  | 'list_item'
  | 'blockquote'
  | 'callout'
  | 'table'
  | 'code_block'
  | 'math_block'
  | 'thematic_break'
  | 'image'
  | 'audio'
  | 'video'
  | 'iframe'
  | 'embed'
  | 'file'
  | 'document_ref'
  | 'database_ref'
  | (string & {}) // 允许未来扩展的未知类型

/** Block —— 内容块（后端 Block 的投影 + 前端组装的物理树子块） */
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
  /**
   * 前端组装：物理树子块。
   *
   * 后端 `blocks.list` 返回扁平数组（仅 `parent_block_id` 表达层级）；
   * 前端 `buildBlockTree` 按父链组装为物理树后填充此字段。编辑器内部
   * 的所有树操作（插入/删除/移动/折叠）都基于 `children` 递归进行。
   */
  children?: Block[]
}
