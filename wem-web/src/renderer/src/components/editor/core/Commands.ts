/**
 * 编辑器的命令：一个用户意图对应一个函数。
 *
 * 每个命令都是同步的。按下键的那一下就读光标、改本地的树，界面立刻是改完的样子；
 * 落盘通过 ctx.commit 排进队列，按顺序发给后端并带上版本号。后端只做校验和落盘，
 * 不替用户改数据，所以本地的树和落盘的树一致，不需要等回包再整篇重拉。
 *
 * 块的 ID 由前端按协议的格式生成，乐观更新时放进树里的块就是最终的那个块。
 */
import type {
  BlockChange,
  BlockNode,
  BlockType,
  DocumentSnapshot,
  Position,
} from '@/types/knowledge'
import * as api from '@/api/knowledge'
import {
  findBlockById,
  findNextBlock,
  findPrevBlock,
  flattenTree,
  insertAfter,
  insertAsLastChild,
  insertBefore,
  moveSubtree,
  parentOf,
  placeNode,
  removeBlock,
  removeBlocks,
  replaceBlockInTree,
  updateBlockInTree,
  type BlockPatch,
} from './BlockOperations'
import { canHold, cloneSubtree, makeNode } from './node'
import {
  focusBlock,
  focusBlockEnd,
  getCursorPosition,
  syncBlockContent,
  splitContentAtCursor,
  findEditable,
} from './SelectionManager'

/** 命令执行时要用到的东西。 */
export interface CommandContext {
  workspace: string
  documentId: string
  getTree: () => BlockNode[]
  setTreeSync: (updater: (prev: BlockNode[]) => BlockNode[]) => void
  /** 丢掉一个块还没发出去的正文保存。块要被删掉的时候用。 */
  cancelPendingSave: (blockId: string) => void
  /**
   * 取走一个块还没发出去的正文。命令要自己写这个块的正文时先调它：交回的不是 null，
   * 后端就还没有这份正文，命令写的必须发出去，不能因为和树里的一样就省掉。
   */
  takePendingSave: (blockId: string) => string | null
  /** 把一个块还没发出去的正文先发出去。块要被挪动、属性要被改的时候用。 */
  flushPendingSave: (blockId: string) => void
  /**
   * 把一步落盘排进队列。按调用的先后顺序执行，每一步带上前一步交回的版本号。
   * 界面不靠它更新，失败由编辑器统一处理。
   */
  commit: (label: string, send: (version: string | null) => Promise<DocumentSnapshot>) => void
}

// ─── 参数 ────────────────────────────────────────────────────────

export interface ConvertParams {
  blockId: string
  content: string
  blockType: BlockType
  /** 新类型的属性。换了类型，旧类型的属性不保留。 */
  props?: Record<string, unknown>
}

export interface UpdateBlockParams {
  blockId: string
  /** 给字符串是改，给 null 是清掉，不给是不动。 */
  content?: string | null
  /** 给字符串是改，给 null 是清掉，不给是不动。 */
  ref?: string | null
  /** 设进去的属性，同名覆盖。 */
  props?: Record<string, unknown>
  /** 删掉的属性。 */
  removeProps?: string[]
}

export interface MoveParams {
  blockId: string
  /** 放到目标块的前面还是后面，和它做兄弟。 */
  target: { blockId: string; position: 'before' | 'after' }
}

// ─── 发给后端 ────────────────────────────────────────────────────

function sendUpdate(ctx: CommandContext, blockId: string, change: BlockChange): void {
  ctx.commit(`update:${blockId}`, (version) =>
    api.updateBlock(ctx.workspace, ctx.documentId, blockId, change, version),
  )
}

function sendInsert(ctx: CommandContext, at: Position, block: BlockNode): void {
  ctx.commit(`insert:${block.id}`, (version) =>
    api.insertBlock(ctx.workspace, ctx.documentId, at, block, version),
  )
}

function sendMove(ctx: CommandContext, blockId: string, to: Position): void {
  ctx.commit(`move:${blockId}`, (version) =>
    api.moveBlock(ctx.workspace, ctx.documentId, blockId, to, version),
  )
}

function sendDelete(ctx: CommandContext, blockId: string): void {
  ctx.commit(`delete:${blockId}`, (version) =>
    api.deleteBlock(ctx.workspace, ctx.documentId, blockId, version),
  )
}

/** 要删掉一个块时，该发给后端的那个 ID：它是列表里唯一的一项时，空列表跟着一起删。 */
function goneWithList(tree: BlockNode[], blockId: string): string {
  const parent = parentOf(tree, blockId)
  return parent?.type === 'list' && parent.children.length === 1 ? parent.id : blockId
}

/** 一个块现在占的位置：排在前一个兄弟之后；它排在最前时是后一个兄弟之前。 */
function slotOf(tree: BlockNode[], blockId: string): Position {
  const parent = parentOf(tree, blockId)
  const siblings = parent?.children ?? tree
  const index = siblings.findIndex((sibling) => sibling.id === blockId)
  const parentId = parent?.id
  const previous = index > 0 ? siblings[index - 1] : undefined
  if (previous) return { parent: parentId, after: previous.id }
  const next = siblings[index + 1]
  if (next) return { parent: parentId, before: next.id }
  return { parent: parentId }
}

/** 刚删过一批块，把因此空掉的列表删掉。before 是删之前的树。 */
function dropEmptyLists(ctx: CommandContext, before: BlockNode[]): void {
  for (const list of flattenTree(before)) {
    if (list.type !== 'list' || list.children.length === 0) continue
    const still = findBlockById(ctx.getTree(), list.id)
    if (still && still.children.length === 0) {
      ctx.setTreeSync((prev) => removeBlock(prev, list.id))
      sendDelete(ctx, list.id)
    }
  }
}

// ─── 光标 ────────────────────────────────────────────────────────

// 类型换了之后 React 会卸载旧组件、挂上新组件，要等一帧才能聚焦
function focusSoon(blockId: string, offset: number): void {
  requestAnimationFrame(() => focusBlock(blockId, offset))
}

// ─── 回车 ────────────────────────────────────────────────────────

/**
 * 在光标处把块分成两个。当前块留前半段，新块是它的下一个兄弟，装后半段。
 *
 * 标题是叶子，不装子块，所以标题里按回车，新块是它下面的一个段落。
 * 空的列表项里按回车是结束列表：列表后面起一个段落。
 */
export function executeSplit(ctx: CommandContext): void {
  const cursor = getCursorPosition()
  if (!cursor) return
  const { blockId, offset } = cursor

  const tree = ctx.getTree()
  const block = findBlockById(tree, blockId)
  if (!block) return

  const editable = findEditable(blockId)
  const { before, after } = editable
    ? splitContentAtCursor(editable)
    : { before: block.content ?? '', after: '' }

  const parent = parentOf(tree, blockId)?.id

  if (block.type === 'list_item' && before.length === 0 && after.length === 0) {
    executeExitList(ctx, blockId)
    return
  }

  // 光标在标题的开头：标题不动，在它上面起一个空段落
  if (block.type === 'heading' && offset === 0 && after.length > 0) {
    const paragraph = makeNode('paragraph', { content: '' })
    ctx.setTreeSync((prev) => insertBefore(prev, blockId, paragraph))
    sendInsert(ctx, { parent, before: blockId }, paragraph)
    focusSoon(paragraph.id, 0)
    return
  }

  // 这一块的正文由这里写：待发的那份取走，后端有没有它就看取没取到
  const unsent = ctx.takePendingSave(blockId) !== null
  const type = block.type === 'heading' ? 'paragraph' : block.type
  // 同类的块带上原来的属性。新的列表项不打勾
  const props: Record<string, unknown> = type === block.type ? { ...block.props } : {}
  if (type === 'list_item') delete props.checked
  const fresh = makeNode(type, { content: after, props })

  ctx.setTreeSync((prev) =>
    insertAfter(updateBlockInTree(prev, blockId, { content: before }), blockId, fresh),
  )
  syncBlockContent(blockId, before)
  if (unsent || before !== (block.content ?? '')) sendUpdate(ctx, blockId, { content: before })
  sendInsert(ctx, { parent, after: blockId }, fresh)
  focusSoon(fresh.id, 0)
}

/**
 * 结束列表：删掉这一项，在列表后面起一个段落，光标落在段落里。
 * 这一项是列表里唯一的一项时，整个列表一起删，段落顶替列表原来的位置。
 */
export function executeExitList(ctx: CommandContext, blockId: string): void {
  const tree = ctx.getTree()
  const item = findBlockById(tree, blockId)
  if (!item || item.type !== 'list_item') return
  const list = parentOf(tree, blockId)
  if (!list || list.type !== 'list') return

  ctx.cancelPendingSave(blockId)
  const gone = goneWithList(tree, blockId)
  const at = slotOf(tree, list.id)
  const text = item.content ?? ''
  const paragraph = makeNode('paragraph', { content: text })

  ctx.setTreeSync((prev) => placeNode(removeBlock(prev, gone), paragraph, at) ?? prev)
  // 段落要排在列表后面，所以先插段落、后删列表，锚点才在
  sendInsert(ctx, at, paragraph)
  sendDelete(ctx, gone)
  focusSoon(paragraph.id, text.length)
}

// ─── 删除 ────────────────────────────────────────────────────────

/** 删掉一个块，光标落到前一块的末尾。文档里只剩它一个时不删。 */
export function executeDelete(ctx: CommandContext, blockId: string): void {
  const tree = ctx.getTree()
  if (flattenTree(tree).length <= 1 || !findBlockById(tree, blockId)) return

  const previous = findPrevBlock(tree, blockId)
  const gone = goneWithList(tree, blockId)
  ctx.cancelPendingSave(blockId)
  ctx.setTreeSync((prev) => removeBlock(prev, gone))
  sendDelete(ctx, gone)
  if (previous && previous.id !== gone) {
    requestAnimationFrame(() => focusBlockEnd(previous.id))
  }
}

/** 删掉跨块选区里的块。选区里既有父块又有它的子块时，只删父块。 */
export function executeDeleteRange(ctx: CommandContext, blockIds: string[]): void {
  if (blockIds.length === 0) return
  const tree = ctx.getTree()
  const flat = flattenTree(tree)
  // 至少留一个块
  if (blockIds.length >= flat.length) return

  const chosen = new Set(blockIds)
  const outermost = blockIds.filter((id) => {
    for (let node = parentOf(tree, id); node; node = parentOf(tree, node.id)) {
      if (chosen.has(node.id)) return false
    }
    return true
  })

  const first = flat.findIndex((block) => block.id === outermost[0])
  const before = first > 0 ? flat[first - 1] : null

  for (const id of blockIds) ctx.cancelPendingSave(id)
  ctx.setTreeSync((prev) => removeBlocks(prev, new Set(outermost)))
  for (const id of outermost) sendDelete(ctx, id)
  dropEmptyLists(ctx, tree)

  requestAnimationFrame(() => {
    const still = before && findBlockById(ctx.getTree(), before.id)
    if (still) focusBlock(still.id, (still.content ?? '').length)
  })
}

// ─── 退格和 Delete：把两个块并成一个 ──────────────────────────────

// 正文能直接拼在一起的块。blockquote 自己没有正文，不在此列
const MERGEABLE: ReadonlySet<string> = new Set(['paragraph', 'heading', 'list_item', 'callout'])

/** 把当前块并进前一个块，光标停在拼接处。前一个块不是文本块时只把光标移过去。 */
export function executeMerge(ctx: CommandContext, blockId: string): void {
  const tree = ctx.getTree()
  const block = findBlockById(tree, blockId)
  if (!block) return
  const previous = findPrevBlock(tree, blockId)
  if (!previous) return

  if (!MERGEABLE.has(previous.type)) {
    focusBlockEnd(previous.id)
    return
  }

  const merged = (previous.content ?? '') + (block.content ?? '')
  const point = (previous.content ?? '').length
  const gone = goneWithList(tree, blockId)

  ctx.cancelPendingSave(previous.id)
  ctx.cancelPendingSave(blockId)
  ctx.setTreeSync((prev) =>
    removeBlock(updateBlockInTree(prev, previous.id, { content: merged }), gone),
  )
  syncBlockContent(previous.id, merged)
  sendUpdate(ctx, previous.id, { content: merged })
  sendDelete(ctx, gone)
  focusBlock(previous.id, point)
}

/** 把下一个块并进当前块。下一个块带子块时不并，免得子块被丢。 */
export function executeMergeNext(ctx: CommandContext, blockId: string): void {
  const tree = ctx.getTree()
  const block = findBlockById(tree, blockId)
  if (!block) return
  const next = findNextBlock(tree, blockId)
  if (!next || next.children.length > 0 || !MERGEABLE.has(next.type)) return

  const merged = (block.content ?? '') + (next.content ?? '')
  const point = (block.content ?? '').length
  const gone = goneWithList(tree, next.id)

  ctx.cancelPendingSave(blockId)
  ctx.cancelPendingSave(next.id)
  ctx.setTreeSync((prev) =>
    removeBlock(updateBlockInTree(prev, blockId, { content: merged }), gone),
  )
  syncBlockContent(blockId, merged)
  sendUpdate(ctx, blockId, { content: merged })
  sendDelete(ctx, gone)
  focusBlock(blockId, point)
}

// ─── 光标上下移动 ────────────────────────────────────────────────

export function executeFocusPrevious(ctx: CommandContext, blockId: string): void {
  const previous = findPrevBlock(ctx.getTree(), blockId)
  if (previous) focusBlockEnd(previous.id)
}

export function executeFocusNext(ctx: CommandContext, blockId: string): void {
  const next = findNextBlock(ctx.getTree(), blockId)
  if (next) focusBlock(next.id, 0)
}

// ─── 改类型和属性 ────────────────────────────────────────────────

/**
 * 换一个块的类型。Markdown 快捷输入和斜杠菜单走这里。
 *
 * 换成列表：这一块变成列表，正文放进它唯一的列表项。
 * 换成分割线：分割线不能输入，紧跟一个空段落接着写。
 * 其余：类型、正文、属性一起换，旧类型的属性不保留。
 */
export function executeConvertBlock(ctx: CommandContext, params: ConvertParams): void {
  const tree = ctx.getTree()
  const block = findBlockById(tree, params.blockId)
  if (!block) return

  // 新类型装不下现有的子块时不转
  const firstChild = block.children[0]
  if (firstChild && !canHold({ ...block, type: params.blockType }, firstChild.type)) return

  ctx.cancelPendingSave(params.blockId)
  const at = slotOf(tree, block.id)

  if (params.blockType === 'list') {
    const props = { ordered: params.props?.ordered === true }
    const item = makeNode('list_item', { content: params.content })
    const list: BlockNode = { id: block.id, type: 'list', props, children: [item] }
    ctx.setTreeSync((prev) => replaceBlockInTree(prev, block.id, list))
    sendUpdate(ctx, block.id, {
      block_type: 'list',
      content: null,
      set_props: props,
      remove_props: Object.keys(block.props).filter((key) => !(key in props)),
    })
    sendInsert(ctx, { parent: block.id }, item)
    focusSoon(item.id, params.content.length)
    return
  }

  if (params.blockType === 'thematic_break') {
    const paragraph = makeNode('paragraph', { content: '' })
    const rule: BlockNode = { id: block.id, type: 'thematic_break', props: {}, children: [] }
    ctx.setTreeSync((prev) => insertAfter(replaceBlockInTree(prev, block.id, rule), block.id, paragraph))
    sendUpdate(ctx, block.id, {
      block_type: 'thematic_break',
      content: null,
      set_props: {},
      remove_props: Object.keys(block.props),
    })
    sendInsert(ctx, { parent: at.parent, after: block.id }, paragraph)
    focusSoon(paragraph.id, 0)
    return
  }

  const props = params.props ?? {}
  ctx.setTreeSync((prev) =>
    updateBlockInTree(prev, block.id, {
      type: params.blockType,
      content: params.content,
      props,
    }),
  )
  sendUpdate(ctx, block.id, {
    block_type: params.blockType,
    content: params.content,
    set_props: props,
    remove_props: Object.keys(block.props).filter((key) => !(key in props)),
  })
  focusSoon(block.id, params.content.length)
}

/**
 * 改一个块的正文、引用或属性。块组件改自己的时候走这里，不直接调接口：
 * 界面先改，落盘排进同一个队列。
 */
export function executeUpdateBlock(ctx: CommandContext, params: UpdateBlockParams): void {
  const tree = ctx.getTree()
  const block = findBlockById(tree, params.blockId)
  if (!block) return

  const patch: BlockPatch = {}
  const change: BlockChange = {}

  // 键可能带着值 undefined 过来，那是不动；给了 null 才是清掉
  if (params.content !== undefined) {
    patch.content = params.content ?? undefined
    change.content = params.content
  }
  if (params.ref !== undefined) {
    patch.ref = params.ref ?? undefined
    change.reference = params.ref
  }
  if (params.props) {
    patch.props = { ...block.props, ...params.props }
    change.set_props = params.props
  }
  if (params.removeProps && params.removeProps.length > 0) {
    const removed = new Set(params.removeProps)
    patch.props = Object.fromEntries(
      Object.entries(patch.props ?? block.props).filter(([key]) => !removed.has(key)),
    )
    change.remove_props = params.removeProps
  }
  ctx.flushPendingSave(params.blockId)
  ctx.setTreeSync((prev) => updateBlockInTree(prev, params.blockId, patch))
  sendUpdate(ctx, params.blockId, change)
}

/** 切换列表的有序和无序。 */
export function executeToggleListType(ctx: CommandContext, blockId: string): void {
  const block = findBlockById(ctx.getTree(), blockId)
  if (!block || block.type !== 'list') return
  executeUpdateBlock(ctx, { blockId, props: { ordered: block.props.ordered !== true } })
}

// ─── 移动 ────────────────────────────────────────────────────────

/** 拖拽：把一个块连同子树放到目标块的前面或后面，和它做兄弟。放不了就不动。 */
export function executeMove(ctx: CommandContext, params: MoveParams): void {
  const tree = ctx.getTree()
  const { blockId, target } = params
  if (blockId === target.blockId) return

  const parent = parentOf(tree, target.blockId)?.id
  const to: Position =
    target.position === 'before'
      ? { parent, before: target.blockId }
      : { parent, after: target.blockId }

  const next = moveSubtree(tree, blockId, to)
  if (!next) return

  ctx.flushPendingSave(blockId)
  ctx.setTreeSync(() => next)
  sendMove(ctx, blockId, to)
  focusSoon(blockId, 0)
}

/** Tab：把一个列表项缩进到前一个列表项下面。前一项下面没有子列表就建一个。 */
export function executeIndentListItem(ctx: CommandContext, blockId: string): void {
  const tree = ctx.getTree()
  const item = findBlockById(tree, blockId)
  if (!item || item.type !== 'list_item') return
  const list = parentOf(tree, blockId)
  if (!list || list.type !== 'list') return

  const index = list.children.findIndex((child) => child.id === blockId)
  if (index <= 0) return
  const previous = list.children[index]

  ctx.flushPendingSave(blockId)
  const existing = previous.children.find((child) => child.type === 'list')
  if (existing) {
    const next = moveSubtree(tree, blockId, { parent: existing.id })
    if (!next) return
    ctx.setTreeSync(() => next)
    sendMove(ctx, blockId, { parent: existing.id })
  } else {
    const childList = makeNode('list', { props: { ...list.props } })
    const next = moveSubtree(insertAsLastChild(tree, previous.id, childList), blockId, {
      parent: childList.id,
    })
    if (!next) return
    ctx.setTreeSync(() => next)
    sendInsert(ctx, { parent: previous.id }, childList)
    sendMove(ctx, blockId, { parent: childList.id })
  }
  focusSoon(blockId, (item.content ?? '').length)
}

/** Shift+Tab：把一个列表项提到上一层，排在它所在列表的后面。已经在最外层就退出列表。 */
export function executeOutdentListItem(ctx: CommandContext, blockId: string): void {
  const tree = ctx.getTree()
  const item = findBlockById(tree, blockId)
  if (!item || item.type !== 'list_item') return
  const list = parentOf(tree, blockId)
  if (!list) return

  const outerItem = parentOf(tree, list.id)
  if (!outerItem || outerItem.type !== 'list_item') {
    executeExitList(ctx, blockId)
    return
  }

  const to: Position = { parent: parentOf(tree, outerItem.id)?.id, after: outerItem.id }
  const next = moveSubtree(tree, blockId, to)
  if (!next) return

  ctx.flushPendingSave(blockId)
  ctx.setTreeSync(() => next)
  sendMove(ctx, blockId, to)
  focusSoon(blockId, (item.content ?? '').length)
}

// ─── 新建 ────────────────────────────────────────────────────────

/** 在一个块后面加一个空段落，和它做兄弟。块左边的加号走这里。 */
export function executeAddBlockAfter(ctx: CommandContext, afterBlockId: string): void {
  const tree = ctx.getTree()
  if (!findBlockById(tree, afterBlockId)) return
  const parent = parentOf(tree, afterBlockId)?.id
  const paragraph = makeNode('paragraph', { content: '' })
  ctx.setTreeSync((prev) => insertAfter(prev, afterBlockId, paragraph))
  sendInsert(ctx, { parent, after: afterBlockId }, paragraph)
  focusSoon(paragraph.id, 0)
}

/** 代码块里按 Ctrl+Enter：存下现在的内容，在代码块后面起一个段落。 */
export function executeExitCodeBlock(ctx: CommandContext, blockId: string, content: string): void {
  const block = findBlockById(ctx.getTree(), blockId)
  if (!block || block.type !== 'code_block') return
  const unsent = ctx.takePendingSave(blockId) !== null
  if (unsent || content !== (block.content ?? '')) {
    ctx.setTreeSync((prev) => updateBlockInTree(prev, blockId, { content }))
    sendUpdate(ctx, blockId, { content })
  }
  executeAddBlockAfter(ctx, blockId)
}

/** 复制一个块连同子块，新的排在它后面。 */
export function executeDuplicate(ctx: CommandContext, blockId: string): void {
  const tree = ctx.getTree()
  const block = findBlockById(tree, blockId)
  if (!block) return
  const parent = parentOf(tree, blockId)?.id
  const copy = cloneSubtree(block)
  ctx.setTreeSync((prev) => insertAfter(prev, blockId, copy))
  sendInsert(ctx, { parent, after: blockId }, copy)
}
