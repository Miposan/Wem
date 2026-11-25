/**
 * 块树的纯操作：查找、插入、删除、更新、移动。
 *
 * 全部返回新的数组，没动过的子树保持原来的引用，React 靠这个跳过重渲染。
 * 插入和移动的定位规则和后端 ops.rs 是同一份：挂到哪个父块下、排在哪个锚点的前后。
 * 界面先按同一份规则算一遍，乐观更新出来的树才和落盘的一致。
 */
import type { BlockNode, Position } from '@/types/knowledge'
import { canHold, indexTree } from './node'

// ─── 查找 ────────────────────────────────────────────────────────

/** 深度优先排平，先序：父块在它的子块前面。 */
export function flattenTree(tree: BlockNode[]): BlockNode[] {
  const result: BlockNode[] = []
  const walk = (blocks: BlockNode[]) => {
    for (const block of blocks) {
      result.push(block)
      walk(block.children)
    }
  }
  walk(tree)
  return result
}

export function findBlockById(tree: BlockNode[], blockId: string): BlockNode | null {
  for (const block of tree) {
    if (block.id === blockId) return block
    const found = findBlockById(block.children, blockId)
    if (found) return found
  }
  return null
}

/** 深度优先顺序里的前一个块。 */
export function findPrevBlock(tree: BlockNode[], blockId: string): BlockNode | null {
  let previous: BlockNode | null = null
  const walk = (blocks: BlockNode[]): boolean => {
    for (const block of blocks) {
      if (block.id === blockId) return true
      previous = block
      if (walk(block.children)) return true
    }
    return false
  }
  walk(tree)
  return previous
}

/** 深度优先顺序里的后一个块。 */
export function findNextBlock(tree: BlockNode[], blockId: string): BlockNode | null {
  let found = false
  let result: BlockNode | null = null
  const walk = (blocks: BlockNode[]): boolean => {
    for (const block of blocks) {
      if (result) return true
      if (found) {
        result = block
        return true
      }
      if (block.id === blockId) found = true
      walk(block.children)
    }
    return false
  }
  walk(tree)
  return result
}

/** 一个块的父块。文档根下的块返回 null。 */
export function parentOf(tree: BlockNode[], blockId: string): BlockNode | null {
  return indexTree(tree).parent(blockId)
}

// ─── 遍历 ────────────────────────────────────────────────────────

/**
 * 对树里的每一个块调用一次 visit。visit 交回新块就换掉它，交回 null 就保持原样。
 * 子块先于父块被访问，所以父块拿到的 children 已经是处理过的。
 */
function mapTree(
  blocks: BlockNode[],
  visit: (block: BlockNode) => BlockNode | null,
): BlockNode[] {
  let changed = false
  const next = blocks.map((block) => {
    const children = mapTree(block.children, visit)
    const current = children === block.children ? block : { ...block, children }
    const replaced = visit(current)
    if (replaced && replaced !== current) {
      changed = true
      return replaced
    }
    if (current !== block) changed = true
    return current
  })
  return changed ? next : blocks
}

// ─── 定位 ────────────────────────────────────────────────────────

/**
 * 把一个块放进树里。放不了交回 null：父块不存在、父块装不了这种子块、
 * 或者锚点不是那个父块自己的孩子。
 *
 * 不给父块就是文档根。after 和 before 是同一层里的锚点，两个都给时 after 优先，
 * 都不给就排到最后。
 */
export function placeNode(tree: BlockNode[], node: BlockNode, at: Position): BlockNode[] | null {
  const index = indexTree(tree)
  const parent = at.parent ? index.node(at.parent) : null
  if (at.parent && !parent) return null
  if (!canHold(parent, node.type)) return null

  const anchor = at.after ?? at.before ?? null
  if (anchor && (index.parent(anchor)?.id ?? null) !== (at.parent ?? null)) return null

  const put = (siblings: BlockNode[]): BlockNode[] => {
    if (!anchor) return [...siblings, node]
    const position = siblings.findIndex((sibling) => sibling.id === anchor)
    if (position < 0) return siblings
    return at.after
      ? [...siblings.slice(0, position + 1), node, ...siblings.slice(position + 1)]
      : [...siblings.slice(0, position), node, ...siblings.slice(position)]
  }

  if (!at.parent) return put(tree)
  return mapTree(tree, (block) =>
    block.id === at.parent ? { ...block, children: put(block.children) } : null,
  )
}

/** 插到一个块的后面，和它做兄弟。放不了交回原来的树。 */
export function insertAfter(
  tree: BlockNode[],
  afterId: string,
  node: BlockNode,
): BlockNode[] {
  const parent = parentOf(tree, afterId)
  return placeNode(tree, node, { parent: parent?.id, after: afterId }) ?? tree
}

/** 插到一个块的前面。 */
export function insertBefore(tree: BlockNode[], beforeId: string, node: BlockNode): BlockNode[] {
  const parent = parentOf(tree, beforeId)
  return placeNode(tree, node, { parent: parent?.id, before: beforeId }) ?? tree
}

/** 成为某个块的最后一个子块。 */
export function insertAsLastChild(tree: BlockNode[], parentId: string, node: BlockNode): BlockNode[] {
  return placeNode(tree, node, { parent: parentId }) ?? tree
}

// ─── 删除 ────────────────────────────────────────────────────────

/** 移除一个块，连同它的子块。 */
export function removeBlock(tree: BlockNode[], blockId: string): BlockNode[] {
  return removeBlocks(tree, new Set([blockId]))
}

/** 一次移除多个块，连同它们各自的子块。 */
export function removeBlocks(tree: BlockNode[], ids: ReadonlySet<string>): BlockNode[] {
  const filter = (blocks: BlockNode[]): BlockNode[] => {
    let changed = false
    const next = blocks.map((block) => {
      if (ids.has(block.id)) {
        changed = true
        return null
      }
      const children = filter(block.children)
      if (children !== block.children) {
        changed = true
        return { ...block, children }
      }
      return block
    })
    if (!changed) return blocks
    return next.filter((block): block is BlockNode => block !== null)
  }
  return filter(tree)
}

// ─── 更新 ────────────────────────────────────────────────────────

export interface BlockPatch {
  content?: string | undefined
  ref?: string | undefined
  type?: string
  props?: Record<string, unknown>
}

/**
 * 改一个块。给了的键就改，content 和 ref 给 undefined 是去掉这个键。
 * 没找到这个块时交回原来的树。
 */
export function updateBlockInTree(
  tree: BlockNode[],
  blockId: string,
  patch: BlockPatch,
): BlockNode[] {
  return mapTree(tree, (block) => {
    if (block.id !== blockId) return null
    const next: BlockNode = { ...block }
    if ('content' in patch) {
      if (patch.content === undefined) delete next.content
      else next.content = patch.content
    }
    if ('ref' in patch) {
      if (patch.ref === undefined) delete next.ref
      else next.ref = patch.ref
    }
    if (patch.type !== undefined) next.type = patch.type
    if (patch.props !== undefined) next.props = patch.props
    return next
  })
}

/** 把一个块整个换成另一个块。 */
export function replaceBlockInTree(
  tree: BlockNode[],
  targetId: string,
  replacement: BlockNode,
): BlockNode[] {
  return mapTree(tree, (block) => (block.id === targetId ? replacement : null))
}

// ─── 移动 ────────────────────────────────────────────────────────

/**
 * 把一个块连同子树挪到别的位置。规则同 placeNode。挪不了交回 null，调用方保持原样：
 * 位置不成立，或者锚点是它自己、在它的子树里。
 */
export function moveSubtree(
  tree: BlockNode[],
  blockId: string,
  at: Position,
): BlockNode[] | null {
  const moving = findBlockById(tree, blockId)
  if (!moving) return null
  // 摘掉它之后，它子树里的块都不在了，不能再拿它们当锚点
  const anchor = at.after ?? at.before ?? null
  if (anchor && (anchor === blockId || findBlockById(moving.children, anchor))) return null
  return placeNode(removeBlock(tree, blockId), moving, at)
}
