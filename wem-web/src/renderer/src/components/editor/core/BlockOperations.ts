/**
 * Block 物理树的不可变操作 — 纯函数
 *
 * 所有函数接受 Block[] 并返回新的 Block[]，不修改原数组。
 * 利用 reference equality 检测子树是否变化，避免不必要的重渲染。
 *
 * Block.children 在编辑器内总是已组装（makeBlock / buildBlockTree 填充），
 * 但类型上为可选（后端扁平 Block 无此字段），故递归处用 kidsOf 兜底。
 */
import type { Block } from '@/types/knowledge'

/** 安全读取子块（children 在编辑器树中总是存在；兜底防御扁平 Block 误传） */
function kidsOf(block: Block): Block[] {
  return block.children ?? []
}

// ─── 查找 ───

/** 获取扁平化的深度优先列表（累加器模式，O(n)） */
export function flattenTree(tree: Block[]): Block[] {
  const result: Block[] = []
  function walk(blocks: Block[]) {
    for (const block of blocks) {
      result.push(block)
      walk(kidsOf(block))
    }
  }
  walk(tree)
  return result
}

/** 通过 ID 查找块（DFS，提前返回，不创建中间数组） */
export function findBlockById(tree: Block[], blockId: string): Block | null {
  for (const block of tree) {
    if (block.block_id === blockId) return block
    const found = findBlockById(kidsOf(block), blockId)
    if (found) return found
  }
  return null
}

/** 查找前一个块（深度优先前序，单趟遍历） */
export function findPrevBlock(tree: Block[], blockId: string): Block | null {
  let prev: Block | null = null
  function walk(blocks: Block[]): boolean {
    for (const block of blocks) {
      if (block.block_id === blockId) return true
      prev = block
      if (walk(kidsOf(block))) return true
    }
    return false
  }
  walk(tree)
  return prev
}

/** 查找后一个块（深度优先前序，单趟遍历） */
export function findNextBlock(tree: Block[], blockId: string): Block | null {
  let found = false
  let result: Block | null = null
  function walk(blocks: Block[]): boolean {
    for (const block of blocks) {
      if (result) return true
      if (found) {
        result = block
        return true
      }
      if (block.block_id === blockId) found = true
      walk(kidsOf(block))
    }
    return false
  }
  walk(tree)
  return result
}

// ─── 插入 ───

/** 在指定父块下插入为第一个子块 */
export function insertAsFirstChild(tree: Block[], parentId: string, newBlock: Block): Block[] {
  return tree.map((block) => {
    if (block.block_id === parentId) {
      return { ...block, children: [newBlock, ...kidsOf(block)] }
    }
    const updated = insertAsFirstChild(kidsOf(block), parentId, newBlock)
    if (updated !== kidsOf(block)) {
      return { ...block, children: updated }
    }
    return block
  })
}

/** 在指定块之后插入新块（顶层或嵌套） */
export function insertAfter(tree: Block[], afterId: string | null, newBlock: Block): Block[] {
  if (afterId === null) {
    return [newBlock, ...tree]
  }

  for (let i = 0; i < tree.length; i++) {
    if (tree[i].block_id === afterId) {
      return [...tree.slice(0, i + 1), newBlock, ...tree.slice(i + 1)]
    }
  }

  // 未在当前层级找到，递归搜索子节点
  return tree.map((block) => {
    const kids = kidsOf(block)
    const updated = insertAfter(kids, afterId, newBlock)
    if (updated !== kids) {
      return { ...block, children: updated }
    }
    return block
  })
}

// ─── 删除 ───

/** 从树中移除指定块（及其子块） */
export function removeBlock(tree: Block[], blockId: string): Block[] {
  const filtered = tree.filter((b) => b.block_id !== blockId)
  if (filtered.length !== tree.length) return filtered

  return tree.map((block) => {
    const kids = kidsOf(block)
    const updated = removeBlock(kids, blockId)
    if (updated !== kids) {
      return { ...block, children: updated }
    }
    return block
  })
}

/** 从树中批量移除多个块（一次遍历） */
export function removeBlocks(tree: Block[], ids: Set<string>): Block[] {
  const filtered = tree.filter((b) => !ids.has(b.block_id))
  if (filtered.length !== tree.length) {
    return filtered.map((block) => {
      const kids = kidsOf(block)
      const updated = removeBlocks(kids, ids)
      return updated !== kids ? { ...block, children: updated } : block
    })
  }

  return tree.map((block) => {
    const kids = kidsOf(block)
    const updated = removeBlocks(kids, ids)
    if (updated !== kids) {
      return { ...block, children: updated }
    }
    return block
  })
}

// ─── 更新 ───

/** 更新指定块的字段（content / block_type / properties / modified 等） */
export function updateBlockInTree(
  tree: Block[],
  blockId: string,
  updates: Partial<Pick<Block, 'content' | 'block_type' | 'properties' | 'modified'>>,
): Block[] {
  return tree.map((block) => {
    if (block.block_id === blockId) {
      return { ...block, ...updates }
    }
    const kids = kidsOf(block)
    const updatedChildren = updateBlockInTree(kids, blockId, updates)
    if (updatedChildren !== kids) {
      return { ...block, children: updatedChildren }
    }
    return block
  })
}

/** 替换指定 ID 的块为另一个块（保持子树或替换） */
export function replaceBlockInTree(tree: Block[], targetId: string, replacement: Block): Block[] {
  for (let i = 0; i < tree.length; i++) {
    if (tree[i].block_id === targetId) {
      return [...tree.slice(0, i), replacement, ...tree.slice(i + 1)]
    }
  }
  return tree.map((block) => {
    const kids = kidsOf(block)
    const updated = replaceBlockInTree(kids, targetId, replacement)
    if (updated !== kids) {
      return { ...block, children: updated }
    }
    return block
  })
}

// ─── 移动（拖拽乐观更新） ───

/** 在指定块之前插入新块（顶层或嵌套） */
export function insertBefore(tree: Block[], beforeId: string, newBlock: Block): Block[] {
  for (let i = 0; i < tree.length; i++) {
    if (tree[i].block_id === beforeId) {
      return [...tree.slice(0, i), newBlock, ...tree.slice(i)]
    }
  }
  return tree.map((block) => {
    const kids = kidsOf(block)
    const updated = insertBefore(kids, beforeId, newBlock)
    if (updated !== kids) {
      return { ...block, children: updated }
    }
    return block
  })
}

/** 将块替换为其子块列表（子块提升到父级） */
export function replaceWithChildren(tree: Block[], blockId: string): Block[] {
  for (let i = 0; i < tree.length; i++) {
    if (tree[i].block_id === blockId) {
      return [...tree.slice(0, i), ...kidsOf(tree[i]), ...tree.slice(i + 1)]
    }
  }
  return tree.map((block) => {
    const kids = kidsOf(block)
    const updated = replaceWithChildren(kids, blockId)
    if (updated !== kids) {
      return { ...block, children: updated }
    }
    return block
  })
}

/** 检查 targetId 是否是 ancestorId 的后代（递归） */
function isDescendantOf(block: Block, targetId: string): boolean {
  for (const child of kidsOf(block)) {
    if (child.block_id === targetId) return true
    if (isDescendantOf(child, targetId)) return true
  }
  return false
}

/**
 * 移动单个块（move-block 乐观更新）
 *
 * 对于有子块的 heading：子块留在原位（detach），heading 不带子块移到目标位置。
 * 对于其他块：直接移动（非 heading 通常无子块）。
 * 特殊情况：heading 拖入自身子树 → 只 detach 子块，heading 不动。
 */
export function moveBlockInTree(
  tree: Block[],
  blockId: string,
  target: { blockId: string; position: 'before' | 'after' | 'child' },
): Block[] {
  const block = findBlockById(tree, blockId)
  if (!block) return tree

  const targetBlock = findBlockById(tree, target.blockId)
  if (!targetBlock) return tree

  if (blockId === target.blockId) return tree

  const isHeading = block.block_type === 'heading'
  const blockParent = block.parent_block_id
  const targetParent = targetBlock.parent_block_id

  // heading 拖入自身子树：推导的 target_parent 是自身或自身后代 → 只 detach，不移动
  if (isHeading && kidsOf(block).length > 0) {
    const intoOwnSubtree =
      target.position === 'child'
        ? isDescendantOf(block, target.blockId) || target.blockId === blockId
        : isDescendantOf(block, target.blockId) ||
          targetParent === blockId ||
          (targetParent ? isDescendantOf(block, targetParent) : false)
    if (intoOwnSubtree) {
      // heading 不动，子块释放到 heading 的父级
      const detached: Block = { ...block, children: [] }
      return replaceBlockInTree(tree, blockId, detached)
    }
  }

  // 判断 heading 是否需要 detach 子块
  // 与后端一致：只有 parent 改变时才 detach（子块留在原父级）
  // target.position === 'child' → parent 一定改变（成为目标块的子节点）
  // before/after → 推导 parent = targetParent，与 block.parent_block_id 比较
  const parentChanged =
    target.position === 'child' ? true : blockParent !== targetParent

  const detachChildren = isHeading && kidsOf(block).length > 0 && parentChanged
  const movedBlock: Block = detachChildren ? { ...block, children: [] } : block

  // 从旧位置移除（heading detach 时用 replaceWithChildren 保留子块）
  const newTree = detachChildren
    ? replaceWithChildren(tree, blockId)
    : removeBlock(tree, blockId)

  // 插入到目标位置
  switch (target.position) {
    case 'before':
      return insertBefore(newTree, target.blockId, movedBlock)
    case 'after':
      return insertAfter(newTree, target.blockId, movedBlock)
    case 'child':
      return insertAsFirstChild(newTree, target.blockId, movedBlock)
  }
}

/**
 * 移动子树（move-heading-tree 乐观更新）
 *
 * heading 及其全部子块作为整体移动到目标位置。
 */
export function moveHeadingTreeInTree(
  tree: Block[],
  blockId: string,
  target: { blockId: string; position: 'before' | 'after' },
): Block[] {
  const block = findBlockById(tree, blockId)
  if (!block) return tree

  const targetBlock = findBlockById(tree, target.blockId)
  if (!targetBlock) return tree

  if (blockId === target.blockId) return tree

  // 移除整棵子树
  const newTree = removeBlock(tree, blockId)

  // 整棵子树插入到目标位置
  if (target.position === 'before') {
    return insertBefore(newTree, target.blockId, block)
  }
  return insertAfter(newTree, target.blockId, block)
}
