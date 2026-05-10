/** wem-kernel 统一响应格式 */
export interface ApiResponse<T = unknown> {
  code: number
  msg: string
  data: T
}

// ─── Block ───────────────────────────────────────────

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

// ─── Document ────────────────────────────────────────

export interface CreateDocumentReq {
  title: string
  parent_id?: string
  after_id?: string
}

export interface DocumentContentResult {
  document: Block
  blocks: BlockNode[]
  has_more: boolean
}

// ─── Block CRUD ──────────────────────────────────────

export interface UpdateBlockReq {
  id: string
  content?: string
  block_type?: BlockType
  properties?: Record<string, string>
  properties_mode?: 'merge' | 'replace'
  editor_id?: string
}

export interface DeleteBlockReq {
  id: string
  editor_id?: string
}

export interface MoveBlockReq {
  id: string
  target_parent_id?: string
  before_id?: string
  after_id?: string
  editor_id?: string
}
