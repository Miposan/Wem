/**
 * 块的构造、属性读取和父子规则。
 *
 * 块的形状来自协议：id、type、content、ref、props、children。这里不另造一套，只做三件事：
 * 造一个新块并按协议的格式生成 ID，把动态的属性读成确定的类型，判断一个父块能不能装
 * 某种子块。最后一条和后端 rules.rs 的规则是同一份，界面靠它提前拦住会被拒绝的拖放。
 */
import type { BlockNode, BlockType } from '@/types/knowledge'

// ─── ID ──────────────────────────────────────────────────────────

// 和后端 new_id 一致：时间在前，按字典序排就是按创建先后排
const ALPHABET = '0123456789abcdefghijklmnopqrstuvwxyz'
const RANDOM_LEN = 7

function two(value: number): string {
  return value < 10 ? `0${value}` : String(value)
}

/** 生成一个块的 ID：创建时间（世界时，精确到秒）、横线、七个随机字符。 */
export function newBlockId(at: Date = new Date()): string {
  const time =
    String(at.getUTCFullYear()) +
    two(at.getUTCMonth() + 1) +
    two(at.getUTCDate()) +
    two(at.getUTCHours()) +
    two(at.getUTCMinutes()) +
    two(at.getUTCSeconds())
  const random = new Uint8Array(RANDOM_LEN)
  crypto.getRandomValues(random)
  let tail = ''
  for (const byte of random) {
    tail += ALPHABET[byte % ALPHABET.length]
  }
  return `${time}-${tail}`
}

// ─── 构造 ────────────────────────────────────────────────────────

/** 造一个新块。没有正文、没有引用的时候不写这两个键，和协议的约定一致。 */
export function makeNode(
  type: BlockType,
  fields: { content?: string; ref?: string; props?: Record<string, unknown> } = {},
): BlockNode {
  const node: BlockNode = { id: newBlockId(), type, props: fields.props ?? {}, children: [] }
  if (fields.content !== undefined) node.content = fields.content
  if (fields.ref !== undefined) node.ref = fields.ref
  return node
}

/** 复制一棵子树，每一块都换新的 ID。 */
export function cloneSubtree(node: BlockNode): BlockNode {
  return {
    ...node,
    id: newBlockId(),
    props: { ...node.props },
    children: node.children.map(cloneSubtree),
  }
}

// ─── 属性读取 ────────────────────────────────────────────────────

/** 标题的级别，1 到 6。没写按一级。 */
export function headingLevel(block: BlockNode): number {
  const level = block.props.level
  return typeof level === 'number' && level >= 1 && level <= 6 ? level : 1
}

/** 列表是不是有序的。没写按无序。 */
export function listOrdered(block: BlockNode): boolean {
  return block.props.ordered === true
}

/** 代码块的语言。没写按纯文本。 */
export function codeLanguage(block: BlockNode): string {
  const language = block.props.language
  return typeof language === 'string' && language.length > 0 ? language : 'plaintext'
}

/** 提示块的图标。没写用默认的那个。 */
export function calloutEmoji(block: BlockNode): string {
  const emoji = block.props.emoji
  return typeof emoji === 'string' && emoji.length > 0 ? emoji : '💡'
}

// ─── 父子规则 ────────────────────────────────────────────────────

// 能装任意子块的块。文档根也装任意块。list 只装 list_item，其余的块不装子块。
const HOLDS_ANY: ReadonlySet<string> = new Set(['list_item', 'blockquote', 'callout'])

/** 父块能不能装这种子块。parent 为 null 指文档根。 */
export function canHold(parent: BlockNode | null, childType: BlockType): boolean {
  if (!parent) return true
  if (parent.type === 'list') return childType === 'list_item'
  return HOLDS_ANY.has(parent.type)
}

/** 这种块能装子块。 */
export function isContainer(type: BlockType): boolean {
  return type === 'list' || HOLDS_ANY.has(type)
}

/** 正文是行内 Markdown、用户直接打字输入的块。 */
export function isTextBlock(type: BlockType): boolean {
  return (
    type === 'paragraph' ||
    type === 'heading' ||
    type === 'list_item' ||
    type === 'callout'
  )
}

// ─── 找路 ────────────────────────────────────────────────────────

/** 一棵树里按 ID 找块、找父块的索引。建一次，查多少次都是常数。 */
export interface TreeIndex {
  node: (id: string) => BlockNode | null
  parent: (id: string) => BlockNode | null
}

export function indexTree(tree: BlockNode[]): TreeIndex {
  const nodes = new Map<string, BlockNode>()
  const parents = new Map<string, BlockNode>()
  const walk = (blocks: BlockNode[], parent: BlockNode | null) => {
    for (const block of blocks) {
      nodes.set(block.id, block)
      if (parent) parents.set(block.id, parent)
      walk(block.children, block)
    }
  }
  walk(tree, null)
  return {
    node: (id) => nodes.get(id) ?? null,
    parent: (id) => parents.get(id) ?? null,
  }
}

/** 一个块是不是另一个块自己，或者在它的子树里。 */
export function isWithin(ancestorId: string, block: BlockNode): boolean {
  if (block.id === ancestorId) return true
  return block.children.some((child) => isWithin(ancestorId, child))
}

/** 一棵子树里第一段有文字的内容。预览一个块时用。 */
export function textOf(node: BlockNode): string {
  if (node.content) return node.content
  for (const child of node.children) {
    const found = textOf(child)
    if (found) return found
  }
  return ''
}
