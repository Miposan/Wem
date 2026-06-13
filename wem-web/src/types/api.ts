/** wem-kernel 统一响应格式 */
export interface ApiResponse<T = unknown> {
  code: number
  msg: string
  data: T
}

// ─── BlockType tagged union ────────────────────────────────────

export interface DocumentBlockType { type: 'document' }
export interface HeadingBlockType { type: 'heading'; level: number }
export interface BlockquoteBlockType { type: 'blockquote' }
export interface ListBlockType { type: 'list'; ordered: boolean }
export interface ListItemBlockType { type: 'listItem' }
export interface CalloutBlockType { type: 'callout' }
export interface ParagraphBlockType { type: 'paragraph' }
export interface CodeBlockBlockType { type: 'codeBlock'; language: string }
export interface MathBlockBlockType { type: 'mathBlock' }
export interface ThematicBreakBlockType { type: 'thematicBreak' }
export interface TableBlockType { type: 'table' }
export interface ImageBlockType { type: 'image' }
export interface AudioBlockType { type: 'audio'; url: string }
export interface VideoBlockType { type: 'video'; url: string }
export interface IframeBlockType { type: 'iframe'; url: string }
export interface EmbedBlockType { type: 'embed' }
export interface AttributeViewBlockType { type: 'attributeView'; av_id: string }
export interface WidgetBlockType { type: 'widget' }

export type BlockType =
  | DocumentBlockType
  | HeadingBlockType
  | BlockquoteBlockType
  | ListBlockType
  | ListItemBlockType
  | CalloutBlockType
  | ParagraphBlockType
  | CodeBlockBlockType
  | MathBlockBlockType
  | ThematicBreakBlockType
  | TableBlockType
  | ImageBlockType
  | AudioBlockType
  | VideoBlockType
  | IframeBlockType
  | EmbedBlockType
  | AttributeViewBlockType
  | WidgetBlockType

// ─── BlockType factory functions ───────────────────────────────

export const makeParagraphType = (): ParagraphBlockType => ({ type: 'paragraph' })
export const makeHeadingType = (level: number): HeadingBlockType => ({ type: 'heading', level })
export const makeListType = (ordered: boolean): ListBlockType => ({ type: 'list', ordered })
export const makeListItemType = (): ListItemBlockType => ({ type: 'listItem' })
export const makeBlockquoteType = (): BlockquoteBlockType => ({ type: 'blockquote' })
export const makeCalloutType = (): CalloutBlockType => ({ type: 'callout' })
export const makeCodeBlockType = (language: string): CodeBlockBlockType => ({ type: 'codeBlock', language })
export const makeMathBlockType = (): MathBlockBlockType => ({ type: 'mathBlock' })
export const makeThematicBreakType = (): ThematicBreakBlockType => ({ type: 'thematicBreak' })
export const makeTableType = (): TableBlockType => ({ type: 'table' })

// ─── Block ─────────────────────────────────────────────────────

export interface Block {
  id: string
  parent_id: string
  document_id: string
  position: string
  block_type: BlockType
  content: string
  properties: Record<string, string>
  version: number
  status: 'normal' | 'deleted'
  schema_version: number
  encrypted: boolean
  created: string
  modified: string
  author: string
  owner_id?: string
}

export interface BlockNode extends Block {
  children: BlockNode[]
}

// ─── 属性更新模式（对应后端 PropertiesMode 枚举，serde lowercase） ──

export type PropertiesMode = 'merge' | 'replace'

// ─── Document 请求 ─────────────────────────────────────────────

export interface CreateDocumentReq {
  editor_id?: string
  title: string
  parent_id?: string
  after_id?: string
}

export interface GetDocumentReq {
  id: string
}

export interface GetChildrenReq {
  id: string
}

export interface DeleteDocumentReq {
  editor_id?: string
  id: string
}

// ─── Block CRUD 请求 ───────────────────────────────────────────

export interface CreateBlockReq {
  editor_id?: string
  parent_id: string
  block_type: BlockType
  content?: string
  properties?: Record<string, string>
  after_id?: string
}

export interface UpdateBlockReq {
  editor_id?: string
  id: string
  content?: string
  block_type?: BlockType
  properties?: Record<string, string>
  properties_mode?: PropertiesMode
}

export interface DeleteBlockReq {
  editor_id?: string
  id: string
}

export interface MoveBlockReq {
  editor_id?: string
  id: string
  target_parent_id?: string
  before_id?: string
  after_id?: string
}

export interface GetBlockReq {
  id: string
  include_deleted?: boolean
}

// ─── Split / Merge / Move-Tree 请求 ────────────────────────────

export interface SplitReq {
  editor_id?: string
  id: string
  content_before: string
  content_after: string
  new_block_type?: BlockType
  nest_under_parent?: boolean
}

export interface MergeReq {
  editor_id?: string
  id: string
}

/**
 * 移动 Heading 子树请求。
 * 对应后端 `MoveHeadingTreeReq`，端点 `POST /blocks/move-tree`。
 * 仅支持同文档内 before/after 定位，无 target_parent_id。
 */
export interface MoveTreeReq {
  editor_id?: string
  id: string
  before_id?: string
  after_id?: string
}

// ─── 批量操作 ──────────────────────────────────────────────────
//
// BatchOp 为标签联合，对应后端 `#[serde(tag = "action")]`，
// create 可带 temp_id 供后续操作引用（真实 ID 由内核映射）。

export type BatchOp =
  | { action: 'create'; temp_id: string; parent_id: string; block_type: BlockType; content?: string; properties?: Record<string, string>; after_id?: string }
  | { action: 'update'; block_id: string; content?: string; properties?: Record<string, string>; properties_mode?: PropertiesMode }
  | { action: 'delete'; block_id: string }
  | { action: 'move'; block_id: string; target_parent_id?: string; before_id?: string; after_id?: string }

export interface BatchReq {
  editor_id?: string
  operations: BatchOp[]
}

export interface BatchOpResult {
  action: string
  block_id: string
  version?: number
  error?: string
}

export interface BatchResult {
  id_map: Record<string, string>
  results: BatchOpResult[]
}

// ─── Response 类型 ─────────────────────────────────────────────

export interface DocumentContentResult {
  document: Block
  blocks: BlockNode[]
  has_more: boolean
}

export interface DocumentChildrenResult {
  children: Block[]
}

export interface DeleteResult {
  id: string
  document_id: string
  version: number
  cascade_count: number
}

export interface SplitResult {
  updated_block: Block
  new_block: Block
}

export interface MergeResult {
  merged_block: Block
  deleted_block_id: string
}

// ─── Breadcrumb ────────────────────────────────────────────────

export interface BreadcrumbItem {
  id: string
  title: string
  icon: string
}

export interface BreadcrumbResult {
  items: BreadcrumbItem[]
}
