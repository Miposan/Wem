/**
 * 编辑器 Command 模块
 *
 * 每个 Command 封装一个"用户意图"（split/merge/delete），返回 Promise。
 * 所有 Command 通过 OperationQueue 串行执行，保证操作有序。
 *
 * 乐观更新策略：先更新 UI（零延迟），后台发 API，用后端返回的真实数据做最终同步。
 * - 不在前端生成 ID：split 用临时占位块，API 返回后替换为真实数据
 * - 失败时通过 refetchDocument 回滚到后端真实状态
 * - 后端是唯一真相源，前端 UI 仅用于即时反馈
 */
import type { Block, BlockType } from '@/types/knowledge'
import {
  createBlock,
  deleteBlock,
  updateBlock,
  updateBlockContent,
  moveBlock,
} from '@/api/knowledge'
import { makeBlock, listOrdered } from './blockTree'
import {
  flattenTree,
  findBlockById,
  insertAfter,
  insertAsFirstChild,
  insertBefore,
  removeBlock,
  removeBlocks,
  updateBlockInTree,
  replaceBlockInTree,
  findPrevBlock,
  findNextBlock,
  moveBlockInTree,
  moveHeadingTreeInTree,
} from './BlockOperations'
import {
  focusBlock,
  focusBlockEnd,
  getCursorPosition,
  syncBlockContent,
  splitContentAtCursor,
  findEditable,
} from './SelectionManager'

/** 占位块 ID 前缀（仅本地，不发送后端；API 返回后替换为真实 Block） */
export function pendingBlockId(): string {
  return `_pending:${crypto.randomUUID()}`
}

// ─── Types ───

/** Command 执行上下文 */
export interface CommandContext {
  documentId: string
  /** 获取当前块树快照 */
  getTree: () => Block[]
  /** 同步更新块树（内部用 flushSync，确保 DOM 立即更新） */
  setTreeSync: (updater: (prev: Block[]) => Block[]) => void
  /**
   * 取消指定块的待处理内容保存（debounce 定时器）
   *
   * 结构变更（split/merge/delete）前调用，防止旧的 debounce 定时器
   * 在操作完成后触发，覆盖服务端已更新的内容。
   */
  cancelPendingSave: (blockId: string) => void
  /**
   * 从服务端重新拉取整棵块树并同步到 UI
   *
   * 用于结构变更（如 heading 自动嵌套导致多块 reparent），
   * 局部 updateBlockInTree 无法反映父级变化的情况。
   */
  refetchDocument: () => Promise<void>
}

/** Delete 参数 */
export interface DeleteParams {
  blockId: string
}

/** SmartPaste 参数 */
export interface SmartPasteParams {
  blockId: string
  text: string
}

/** Merge 参数 */
export interface MergeParams {
  blockId: string
}

/** Convert 参数（Markdown 快捷键 / 斜杠菜单转换块类型） */
export interface ConvertParams {
  blockId: string
  content: string
  blockType: BlockType
  /** 类型参数（heading.level / code_block.language / list.ordered / ...） */
  properties?: Record<string, unknown>
}

/** Move 参数（块拖拽移动） */
export interface MoveParams {
  blockId: string
  target: { blockId: string; position: 'before' | 'after' }
}

// ─── 合并安全检查 ───

/** 可以通过 Backspace/Delete 合并内容的块类型 */
const TEXT_MERGEABLE = new Set(['paragraph', 'heading', 'blockquote', 'list_item', 'callout'])

function isTextMergeable(blockType: string): boolean {
  return TEXT_MERGEABLE.has(blockType)
}

// ─── Commands ───

/**
 * Split — 在光标处拆分段落
 *
 * 乐观更新：先更新 UI（当前块截断 + 占位块），后台调 API，用真实数据替换。
 * 占位块使用临时 ID（`_pending:xxx`），不发送给后端。
 */
export async function executeSplit(ctx: CommandContext): Promise<void> {
  // ── 从 DOM 读取真实光标位置 ──
  const cursor = getCursorPosition()
  if (!cursor) return

  const { blockId: targetId, offset } = cursor

  const tree = ctx.getTree()
  const block = findBlockById(tree, targetId)
  if (!block) return

  // 使用 DOM 直接拆分行内格式内容（避免 markdown 偏移错位）
  const editEl = findEditable(targetId)
  const { before: contentBefore, after: contentAfter } = editEl
    ? splitContentAtCursor(editEl)
    : { before: block.content ?? '', after: '' }

  ctx.cancelPendingSave(targetId)

  const isHeading = block.block_type === 'heading'
  const isListItem = block.block_type === 'list_item'

  // ── 确定新块的类型和插入策略 ──
  // ListItem split → 新块也是 ListItem（同列表内的兄弟）
  // Heading split → 新块是 Paragraph，作为 heading 的子块
  // 其他 → 同类型兄弟块
  const newBlockType: BlockType = isHeading ? 'paragraph' : block.block_type

  // 空的 ListItem split → 退出列表（不创建新 ListItem）
  // 在空 ListItem 里按 Enter 的语义是"结束列表"
  if (isListItem && contentBefore.length === 0 && contentAfter.length === 0) {
    // 删除当前空 ListItem，在 List 后面创建一个 Paragraph
    const prev = findPrevBlock(tree, targetId)
    ctx.setTreeSync((prevTree) => removeBlock(prevTree, targetId))
    if (prev) focusBlockEnd(prev.block_id)

    try {
      await deleteBlock(ctx.documentId, targetId)
      // refetch 以处理"List 变空后应自动删除"等后端逻辑
      await ctx.refetchDocument()
    } catch (err) {
      console.error('[split] 退出列表失败，回滚:', err)
      ctx.refetchDocument()
    }
    return
  }

  // ── Heading at offset 0: 在标题前插入空段落（Notion 行为）──
  // 光标在标题开头按 Enter → 在标题上方创建空段落，标题内容不变
  if (isHeading && offset === 0 && contentBefore.length === 0 && contentAfter.length > 0) {
    const placeholderId = pendingBlockId()
    const placeholder = makeBlock({
      block_id: placeholderId,
      block_type: 'paragraph',
      doc_id: ctx.documentId,
      content: '',
      parent_block_id: block.parent_block_id,
    })

    ctx.setTreeSync((prev) => insertBefore(prev, targetId, placeholder))
    requestAnimationFrame(() => focusBlock(placeholderId))

    try {
      const paragraph = await createBlock({
        doc_id: ctx.documentId,
        block_id: crypto.randomUUID(),
        block_type: 'paragraph',
        content: '',
        parent: block.parent_block_id,
        before: targetId,
      })
      ctx.setTreeSync((prev) => replaceBlockInTree(prev, placeholderId, { ...paragraph, children: [] }))
      focusBlock(paragraph.block_id)
    } catch (err) {
      console.error('[split] 在标题前插入段落失败，回滚:', err)
      ctx.refetchDocument()
    }
    return
  }

  // ── 乐观更新：立即更新 UI ──
  const placeholderId = pendingBlockId()
  const placeholder = makeBlock({
    block_id: placeholderId,
    block_type: newBlockType,
    doc_id: ctx.documentId,
    content: contentAfter,
    parent_block_id: isHeading ? targetId : block.parent_block_id,
  })

  ctx.setTreeSync((prev) => {
    const updated = updateBlockInTree(prev, targetId, { content: contentBefore })
    if (isHeading) {
      return insertAsFirstChild(updated, targetId, placeholder)
    }
    return insertAfter(updated, targetId, placeholder)
  })

  syncBlockContent(targetId, contentBefore)
  // 光标移到占位块开头
  requestAnimationFrame(() => focusBlock(placeholderId))

  // ── 后台 API：update + create 组合（替代显式 split）──
  try {
    // 1. 更新当前块内容（截断为前半段）
    await updateBlockContent(ctx.documentId, targetId, contentBefore)

    // 2. 创建新块
    //    Heading → parent=targetId（子块，定位为首个子块）
    //    ListItem → parent=同 List（兄弟，排在当前项之后）
    //    其他 → parent=同父（兄弟，排在当前块之后）
    if (isHeading) {
      const firstChildId = block.children?.[0]?.block_id
      const newBlock = await createBlock({
        doc_id: ctx.documentId,
        block_id: crypto.randomUUID(),
        block_type: newBlockType,
        content: contentAfter,
        parent: targetId,
        ...(firstChildId ? { before: firstChildId } : {}),
      })
      ctx.setTreeSync((prev) => replaceBlockInTree(prev, placeholderId, { ...newBlock, children: [] }))
      focusBlock(newBlock.block_id)
    } else {
      const newBlock = await createBlock({
        doc_id: ctx.documentId,
        block_id: crypto.randomUUID(),
        block_type: newBlockType,
        content: contentAfter,
        parent: block.parent_block_id,
        after: targetId,
      })
      ctx.setTreeSync((prev) => replaceBlockInTree(prev, placeholderId, { ...newBlock, children: [] }))
      focusBlock(newBlock.block_id)
    }
  } catch (err) {
    console.error('[split] 拆分块失败，回滚:', err)
    ctx.refetchDocument()
  }
}

/**
 * Delete — 删除空块
 *
 * 乐观更新：立即从 UI 树中移除块，后台调 API，失败则 refetch 回滚。
 */
export async function executeDelete(ctx: CommandContext, params: DeleteParams): Promise<void> {
  const tree = ctx.getTree()
  const flat = flattenTree(tree)
  if (flat.length <= 1) return

  const block = flat.find((b) => b.block_id === params.blockId)
  if (!block) return

  const prev = findPrevBlock(tree, params.blockId)

  ctx.cancelPendingSave(params.blockId)

  // ── 乐观更新：立即移除块 ──
  ctx.setTreeSync((prevTree) => removeBlock(prevTree, params.blockId))
  if (prev) focusBlockEnd(prev.block_id)

  // ── 后台 API ──
  try {
    await deleteBlock(ctx.documentId, params.blockId)
  } catch (err) {
    console.error('[delete] 删除块失败，回滚:', err)
    ctx.refetchDocument()
  }
}

/**
 * Merge — 将当前块内容合并到前一个块
 *
 * 乐观更新：先在 UI 中合并内容并移除当前块，后台 update+delete 组合持久化，失败则 refetch 回滚。
 */
export async function executeMerge(ctx: CommandContext, params: MergeParams): Promise<void> {
  const tree = ctx.getTree()
  const block = findBlockById(tree, params.blockId)
  if (!block) return

  const prev = findPrevBlock(tree, params.blockId)
  if (!prev) return

  // 前一块是非文本类型时不可合并（代码块、表格、图片等）
  if (!isTextMergeable(prev.block_type)) {
    focusBlockEnd(prev.block_id)
    return
  }

  const mergePoint = (prev.content ?? '').length
  const mergedContent = (prev.content ?? '') + (block.content ?? '')

  // 取消两个块的 debounce 定时器，防止旧内容覆盖合并结果
  ctx.cancelPendingSave(prev.block_id)
  ctx.cancelPendingSave(params.blockId)

  // ── 乐观更新：立即合并 UI ──
  ctx.setTreeSync((prevTree) => {
    const updated = updateBlockInTree(prevTree, prev.block_id, { content: mergedContent })
    return removeBlock(updated, params.blockId)
  })
  syncBlockContent(prev.block_id, mergedContent)
  focusBlock(prev.block_id, mergePoint)

  // ── 后台 API：前块追加上一块内容 + 删除当前块 ──
  try {
    await updateBlockContent(ctx.documentId, prev.block_id, mergedContent)
    await deleteBlock(ctx.documentId, params.blockId)
  } catch (err) {
    console.error('[merge] 合并块失败，回滚:', err)
    ctx.refetchDocument()
  }
}

/**
 * MergeNext — 将下一个块的内容合并到当前块（Delete 键在末尾触发）
 *
 * 与 executeMerge 方向相反：当前块保留，下一个块的内容追加到末尾。
 */
export async function executeMergeNext(ctx: CommandContext, params: MergeParams): Promise<void> {
  const tree = ctx.getTree()
  const block = findBlockById(tree, params.blockId)
  if (!block) return

  const next = findNextBlock(tree, params.blockId)
  if (!next) return

  // 下一块有子块时不可合并 — 否则子块会被静默删除
  if ((next.children ?? []).length > 0) return

  // 下一块是非文本类型时不可合并（代码块、表格、图片等）
  if (!isTextMergeable(next.block_type)) return

  const mergedContent = (block.content ?? '') + (next.content ?? '')
  const mergePoint = (block.content ?? '').length

  ctx.cancelPendingSave(params.blockId)
  ctx.cancelPendingSave(next.block_id)

  // ── 乐观更新：立即合并 UI ──
  ctx.setTreeSync((prevTree) => {
    const updated = updateBlockInTree(prevTree, params.blockId, { content: mergedContent })
    return removeBlock(updated, next.block_id)
  })
  syncBlockContent(params.blockId, mergedContent)
  focusBlock(params.blockId, mergePoint)

  // ── 后台 API ──
  try {
    await updateBlockContent(ctx.documentId, params.blockId, mergedContent)
    await deleteBlock(ctx.documentId, next.block_id)
  } catch (err) {
    console.error('[merge-next] 合并下一块失败，回滚:', err)
    ctx.refetchDocument()
  }
}

/**
 * Focus Previous — 聚焦前一个块末尾
 */
export function executeFocusPrevious(ctx: CommandContext, blockId: string): void {
  const prev = findPrevBlock(ctx.getTree(), blockId)
  if (prev) focusBlockEnd(prev.block_id)
}

/**
 * Focus Next — 聚焦下一个块开头
 */
export function executeFocusNext(ctx: CommandContext, blockId: string): void {
  const next = findNextBlock(ctx.getTree(), blockId)
  if (next) focusBlock(next.block_id, 0)
}

/**
 * Convert — Markdown 快捷键 / 斜杠菜单转换块类型
 *
 * 乐观更新：先在 UI 中更新 block_type + content + properties，后台调 updateBlock，失败则 refetch 回滚。
 * heading 相关的类型变化会触发后端位置调整（reparent），此时 refetch 整棵树。
 * list 转换需要创建 list_item 子块，也需 refetch。
 */
export async function executeConvertBlock(
  ctx: CommandContext,
  params: ConvertParams,
): Promise<void> {
  ctx.cancelPendingSave(params.blockId)

  // 检查旧类型（用于判断是否需要 refetch 整棵树）
  const oldBlock = findBlockById(ctx.getTree(), params.blockId)
  if (!oldBlock) return

  const wasHeading = oldBlock.block_type === 'heading'
  const becomesHeading = params.blockType === 'heading'
  const becomesList = params.blockType === 'list'
  const becomesThematicBreak = params.blockType === 'thematic_break'
  // heading / list 变化涉及结构性改动，需要 refetch 整棵树
  const needsRefetch = wasHeading || becomesHeading || becomesList

  // ── List 转换特殊处理 ──
  // Paragraph → List：当前块变为空 List 容器，创建一个 list_item 子块承载 content。
  if (becomesList) {
    const listContent = params.content
    const ordered = params.properties?.ordered === true

    // 1. 乐观更新：当前块 → 空 List，插入 placeholder list_item
    const placeholderId = pendingBlockId()
    const placeholder = makeBlock({
      block_id: placeholderId,
      block_type: 'list_item',
      doc_id: ctx.documentId,
      content: listContent,
      parent_block_id: params.blockId,
    })

    ctx.setTreeSync((prev) => {
      const updated = updateBlockInTree(prev, params.blockId, {
        content: '',
        block_type: 'list',
        properties: { ordered },
      })
      return insertAsFirstChild(updated, params.blockId, placeholder)
    })

    requestAnimationFrame(() => focusBlock(placeholderId, listContent.length))

    // 2. 后台 API：当前块 → list + 创建 list_item 子块
    try {
      await updateBlock(ctx.documentId, params.blockId, {
        block_type: 'list',
        content: '',
        properties: { ordered },
      })
      await createBlock({
        doc_id: ctx.documentId,
        block_id: crypto.randomUUID(),
        block_type: 'list_item',
        content: listContent,
        parent: params.blockId,
      })

      // refetch 获取后端真实的 list_item，替换 placeholder
      await ctx.refetchDocument()

      const tree = ctx.getTree()
      const listBlock = findBlockById(tree, params.blockId)
      if (listBlock && (listBlock.children ?? []).length > 0) {
        focusBlock(listBlock.children![0].block_id, listContent.length)
      }
    } catch (err) {
      console.error('[convert] 转换列表失败，回滚:', err)
      ctx.refetchDocument()
    }
    return
  }

  // ── ThematicBreak 转换特殊处理 ──
  // 分割线不可编辑，转换后立即在其后创建一个 Paragraph，保持连续输入体验。
  if (becomesThematicBreak) {
    const placeholderId = pendingBlockId()
    const placeholder = makeBlock({
      block_id: placeholderId,
      block_type: 'paragraph',
      doc_id: ctx.documentId,
      content: '',
      parent_block_id: oldBlock.parent_block_id,
    })

    ctx.setTreeSync((prev) => {
      const updated = updateBlockInTree(prev, params.blockId, {
        content: '',
        block_type: 'thematic_break',
      })
      return insertAfter(updated, params.blockId, placeholder)
    })
    requestAnimationFrame(() => focusBlock(placeholderId))

    try {
      await updateBlock(ctx.documentId, params.blockId, {
        block_type: 'thematic_break',
        content: '',
      })
      const paragraph = await createBlock({
        doc_id: ctx.documentId,
        block_id: crypto.randomUUID(),
        block_type: 'paragraph',
        content: '',
        parent: oldBlock.parent_block_id,
        after: params.blockId,
      })
      ctx.setTreeSync((prev) => replaceBlockInTree(prev, placeholderId, { ...paragraph, children: [] }))
      focusBlock(paragraph.block_id)
    } catch (err) {
      console.error('[convert] 转换分割线失败，回滚:', err)
      ctx.refetchDocument()
    }
    return
  }

  // ── CodeBlock / Heading / 其他普通转换 ──
  // ── 乐观更新：立即更新 UI ──
  ctx.setTreeSync((prev) =>
    updateBlockInTree(prev, params.blockId, {
      content: params.content,
      block_type: params.blockType,
      ...(params.properties ? { properties: params.properties } : {}),
    }),
  )
  // 块类型变更后 React 会卸载旧组件、挂载新组件
  requestAnimationFrame(() => focusBlock(params.blockId, params.content.length))

  // ── 后台 API ──
  try {
    await updateBlock(ctx.documentId, params.blockId, {
      block_type: params.blockType,
      content: params.content,
      ...(params.properties ? { properties: params.properties } : {}),
    })

    if (needsRefetch) {
      await ctx.refetchDocument()
    }
  } catch (err) {
    console.error('[convert] 转换块类型失败，回滚:', err)
    ctx.refetchDocument()
  }
}

/**
 * Move — 块拖拽移动
 *
 * 乐观更新：先在 UI 中移动块（纯前端树操作），后台调 moveBlock，失败则 refetch 回滚。
 * heading 有子块时前端先 detach 子块再移动 heading 本体，与后端语义一致。
 */
export async function executeMove(ctx: CommandContext, params: MoveParams): Promise<void> {
  const { blockId, target } = params
  const tree = ctx.getTree()

  const movingBlock = findBlockById(tree, blockId)
  if (!movingBlock) return

  const targetBlock = findBlockById(tree, target.blockId)
  if (!targetBlock) return

  if (blockId === target.blockId) return

  ctx.cancelPendingSave(blockId)

  // ── 乐观更新：立即在 UI 中移动块 ──
  ctx.setTreeSync((prev) => moveBlockInTree(prev, blockId, target))
  focusBlock(blockId)

  // ── 后台 API + refetch 修正 ──
  const moveTarget =
    target.position === 'before'
      ? { before: target.blockId }
      : { after: target.blockId }
  try {
    await moveBlock(ctx.documentId, blockId, moveTarget)
    await ctx.refetchDocument()
    focusBlock(blockId)
  } catch (err) {
    console.error('[move] 移动块失败，回滚:', err)
    ctx.refetchDocument()
  }
}

/**
 * MoveHeadingTree — 折叠 heading / list 子树整体拖拽移动
 *
 * 乐观更新：先在 UI 中移动整棵子树（纯前端树操作），后台调 moveBlock，失败则 refetch 回滚。
 * 后端的吸收逻辑（heading 移动后自动吸收后续同级节点）由 refetch 修正。
 */
export async function executeMoveHeadingTree(
  ctx: CommandContext,
  params: MoveParams,
): Promise<void> {
  const { blockId, target } = params
  const tree = ctx.getTree()

  const movingBlock = findBlockById(tree, blockId)
  if (!movingBlock) return

  const targetBlock = findBlockById(tree, target.blockId)
  if (!targetBlock) return

  if (blockId === target.blockId) return

  ctx.cancelPendingSave(blockId)

  // ── 乐观更新：立即在 UI 中移动子树 ──
  ctx.setTreeSync((prev) => moveHeadingTreeInTree(prev, blockId, target))
  focusBlock(blockId)

  // ── 后台 API + refetch 修正 ──
  const moveTarget =
    target.position === 'before'
      ? { before: target.blockId }
      : { after: target.blockId }
  try {
    await moveBlock(ctx.documentId, blockId, moveTarget)
    await ctx.refetchDocument()
    focusBlock(blockId)
  } catch (err) {
    console.error('[move-tree] 移动子树失败，回滚:', err)
    ctx.refetchDocument()
  }
}

/**
 * ToggleListType — 切换 List 块的有序/无序类型
 */
export async function executeToggleListType(
  ctx: CommandContext,
  blockId: string,
): Promise<void> {
  const tree = ctx.getTree()
  const block = findBlockById(tree, blockId)
  if (!block || block.block_type !== 'list') return

  const newOrdered = !listOrdered(block)

  ctx.cancelPendingSave(blockId)

  // 乐观更新
  ctx.setTreeSync((prev) =>
    updateBlockInTree(prev, blockId, {
      block_type: 'list',
      properties: { ordered: newOrdered },
    }),
  )

  try {
    await updateBlock(ctx.documentId, blockId, {
      block_type: 'list',
      properties: { ordered: newOrdered },
    })
  } catch (err) {
    console.error('[toggle-list-type] 切换列表类型失败，回滚:', err)
    ctx.refetchDocument()
  }
}

/**
 * IndentListItem — 将当前 ListItem 缩进到前一个 ListItem 的子列表下。
 */
export async function executeIndentListItem(
  ctx: CommandContext,
  blockId: string,
): Promise<void> {
  const tree = ctx.getTree()
  const block = findBlockById(tree, blockId)
  if (!block || block.block_type !== 'list_item') return

  const parentList = findParentList(tree, blockId)
  if (!parentList || parentList.block_type !== 'list') return

  const index = (parentList.children ?? []).findIndex((child) => child.block_id === blockId)
  if (index <= 0) return

  const previousItem = parentList.children![index - 1]
  const existingChildList = (previousItem.children ?? []).find(
    (child) => child.block_type === 'list',
  )
  const ordered = listOrdered(parentList)

  ctx.cancelPendingSave(blockId)

  try {
    let targetListId = existingChildList?.block_id
    if (!targetListId) {
      const childList = await createBlock({
        doc_id: ctx.documentId,
        block_id: crypto.randomUUID(),
        block_type: 'list',
        content: '',
        properties: { ordered },
        parent: previousItem.block_id,
      })
      targetListId = childList.block_id
    }

    // 移到目标子列表下（append）
    await moveBlock(ctx.documentId, blockId, { parent: targetListId })

    await ctx.refetchDocument()
    focusBlock(blockId)
  } catch (err) {
    console.error('[indent-list-item] 缩进列表项失败，回滚:', err)
    ctx.refetchDocument()
  }
}

/**
 * OutdentListItem — 将当前 ListItem 提升到父级 ListItem 之后。
 */
export async function executeOutdentListItem(
  ctx: CommandContext,
  blockId: string,
): Promise<void> {
  const tree = ctx.getTree()
  const block = findBlockById(tree, blockId)
  if (!block || block.block_type !== 'list_item') return

  const parentList = findParentList(tree, blockId)
  if (!parentList) return

  const parentItem = findParentListItem(tree, parentList.block_id)
  ctx.cancelPendingSave(blockId)

  try {
    if (parentItem) {
      await moveBlock(ctx.documentId, blockId, { after: parentItem.block_id })
    } else {
      await executeExitList(ctx, blockId)
      return
    }

    await ctx.refetchDocument()
    focusBlock(blockId)
  } catch (err) {
    console.error('[outdent-list-item] 反缩进列表项失败，回滚:', err)
    ctx.refetchDocument()
  }
}

/**
 * ExitList — 空 ListItem 按 Enter：删除该项并在外层 List 后创建 Paragraph。
 */
export async function executeExitList(
  ctx: CommandContext,
  blockId: string,
): Promise<void> {
  const tree = ctx.getTree()
  const block = findBlockById(tree, blockId)
  if (!block || block.block_type !== 'list_item') return

  const parentList = findParentList(tree, blockId)
  if (!parentList) return

  ctx.cancelPendingSave(blockId)

  try {
    await deleteBlock(ctx.documentId, blockId)
    const paragraph = await createBlock({
      doc_id: ctx.documentId,
      block_id: crypto.randomUUID(),
      block_type: 'paragraph',
      content: '',
      parent: parentList.parent_block_id,
      after: parentList.block_id,
    })

    await ctx.refetchDocument()
    focusBlock(paragraph.block_id)
  } catch (err) {
    console.error('[exit-list] 退出列表失败，回滚:', err)
    ctx.refetchDocument()
  }
}

/**
 * ExitCodeBlock — Ctrl/Cmd+Enter：在代码块后创建一个 Paragraph。
 */
export async function executeExitCodeBlock(
  ctx: CommandContext,
  blockId: string,
  content: string,
): Promise<void> {
  const tree = ctx.getTree()
  const block = findBlockById(tree, blockId)
  if (!block || block.block_type !== 'code_block') return

  ctx.cancelPendingSave(blockId)

  const placeholderId = pendingBlockId()
  const placeholder = makeBlock({
    block_id: placeholderId,
    block_type: 'paragraph',
    doc_id: ctx.documentId,
    content: '',
    parent_block_id: block.parent_block_id,
  })

  ctx.setTreeSync((prev) => {
    const updated = updateBlockInTree(prev, blockId, { content })
    return insertAfter(updated, blockId, placeholder)
  })
  requestAnimationFrame(() => focusBlock(placeholderId))

  try {
    await updateBlockContent(ctx.documentId, blockId, content)
    const paragraph = await createBlock({
      doc_id: ctx.documentId,
      block_id: crypto.randomUUID(),
      block_type: 'paragraph',
      content: '',
      parent: block.parent_block_id,
      after: blockId,
    })
    ctx.setTreeSync((prev) => replaceBlockInTree(prev, placeholderId, { ...paragraph, children: [] }))
    focusBlock(paragraph.block_id)
  } catch (err) {
    console.error('[exit-code-block] 退出代码块失败，回滚:', err)
    ctx.refetchDocument()
  }
}

/**
 * DeleteRange — 批量删除选区中的多个块
 *
 * 先乐观更新 UI（立即消失），再并行发 API 删除。
 * 聚焦到被删范围之前的块。
 */
export async function executeDeleteRange(
  ctx: CommandContext,
  params: { blockIds: string[] },
): Promise<void> {
  const { blockIds } = params
  if (blockIds.length === 0) return

  const flatBefore = flattenTree(ctx.getTree())

  // 防止删除全部块 — 至少保留一个
  if (blockIds.length >= flatBefore.length) return

  // 记录删除范围之前的块
  const firstDeletedIdx = flatBefore.findIndex((b) => b.block_id === blockIds[0])
  const blockBeforeRange = firstDeletedIdx > 0 ? flatBefore[firstDeletedIdx - 1] : null

  for (const id of blockIds) {
    ctx.cancelPendingSave(id)
  }

  // 乐观更新：立即从 UI 移除
  ctx.setTreeSync((prev) => removeBlocks(prev, new Set(blockIds)))

  // 聚焦到被删范围之前的块
  if (blockBeforeRange) {
    const afterDelete = findBlockById(ctx.getTree(), blockBeforeRange.block_id)
    if (afterDelete) {
      focusBlock(afterDelete.block_id, (afterDelete.content ?? '').length)
    } else {
      const flat = flattenTree(ctx.getTree())
      if (flat.length > 0) focusBlock(flat[0].block_id, 0)
    }
  } else {
    const flat = flattenTree(ctx.getTree())
    if (flat.length > 0) focusBlock(flat[0].block_id, 0)
  }

  // 后台并行删除
  await Promise.all(
    blockIds.map((id) => deleteBlock(ctx.documentId, id).catch(() => {})),
  )
}

/**
 * AddBlockAfter — 在指定块之后插入新段落（gutter "+" 按钮触发）
 */
export async function executeAddBlockAfter(
  ctx: CommandContext,
  params: { afterBlockId: string; documentId: string },
): Promise<void> {
  const created = await createBlock({
    doc_id: params.documentId,
    block_id: crypto.randomUUID(),
    block_type: 'paragraph',
    content: '',
    parent: null,
    after: params.afterBlockId,
  })
  ctx.setTreeSync((prev) =>
    insertAfter(prev, params.afterBlockId, { ...created, children: [] }),
  )
  requestAnimationFrame(() => focusBlock(created.block_id))
}

// ─── 树遍历辅助 ───

function findParentList(tree: Block[], listItemBlockId: string): Block | null {
  for (const node of tree) {
    const found = findListParentOfChild(node, listItemBlockId)
    if (found) return found
  }
  return null
}

function findListParentOfChild(parent: Block, targetId: string): Block | null {
  for (const child of parent.children ?? []) {
    if (child.block_id === targetId && parent.block_type === 'list') {
      return parent
    }
    const found = findListParentOfChild(child, targetId)
    if (found) return found
  }
  return null
}

/** 查找指定块的直接父块 */
function findParentBlock(tree: Block[], childId: string): Block | null {
  for (const node of tree) {
    if ((node.children ?? []).some((child) => child.block_id === childId)) return node
    const found = findParentBlock(node.children ?? [], childId)
    if (found) return found
  }
  return null
}

function findParentListItem(tree: Block[], listBlockId: string): Block | null {
  const parent = findParentBlock(tree, listBlockId)
  return parent?.block_type === 'list_item' ? parent : null
}
