/**
 * knowledge 视图类型 —— kernel `wem-core/knowledge/model` 在 renderer 的投影。
 *
 * kernel 是领域主体（Document/Block/BlockType，纯领域 struct）；这里是 CRDT 副本
 * 读出来的快照，供 React 渲染。字段名 camelCase（前端习惯），与 kernel 的
 * snake_case 通过 `lib/loro/indexModel`/`contentModel` 转换。
 *
 * block_type 用 string（对齐 kernel LoroMap 的 `block_type` 字符串字段），
 * kernel 对未知类型宽容（fallback paragraph），前端同理。
 */

export type BlockType =
  | 'paragraph'
  | 'heading'
  | 'code_block'
  | 'quote'
  | 'list'
  | 'numbered_list'
  | 'todo'
  | 'table'
  | 'image'
  | 'audio'
  | 'video'
  | 'file'
  | 'divider'
  | 'callout'
  | 'document_ref'
  | (string & {})

/** 结构属性（heading level / code language 等）—— 与 kernel BlockProperties 对齐 */
export type BlockProperties = Record<string, unknown>

/** Document —— 文档树节点（知识库的组织单元 + 文件挂载点） */
export interface DocumentView {
  docId: string
  title: string
  icon?: string
  /** 挂载的文件 id 列表（document 作为"文件夹/挂载点"） */
  fileIds: string[]
  /** 标签（分类/检索） */
  tags: string[]
  /** 父 doc_id（根文档为 undefined） */
  parentDocId?: string
  created: string
  modified: string
  author: string
  /** 权限预留（当前 undefined=无限制；未来 daemon 仲裁） */
  permission?: string
}
export interface BlockView {
  blockId: string
  blockType: BlockType
  properties: BlockProperties
  /** 叶子文本（段落/标题/代码块的源文） */
  content?: string
  /** 资源引用（image/audio/video → asset；file → file_id；document_ref → doc_id） */
  refId?: string
  /** 父 block_id（内容树根 block 为 undefined） */
  parentBlockId?: string
  /** 所属 doc_id */
  docId: string
  created: string
  modified: string
  author: string
}
