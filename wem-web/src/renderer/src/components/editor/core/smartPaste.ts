/**
 * SmartPaste — 智能粘贴 Markdown
 *
 * 检测粘贴板中的 Markdown 块级语法，解析为物理块树，顺序 createBlock 落库，
 * 乐观更新 + refetch 同步。
 */
import type { Block, BlockType } from '@/types/knowledge'
import { createBlock, updateBlockContent } from '@/api/knowledge'
import { makeBlock } from './blockTree'
import type { CommandContext, SmartPasteParams } from './Commands'
import { pendingBlockId } from './Commands'
import { findBlockById, insertAfter, updateBlockInTree } from './BlockOperations'
import {
  focusBlock,
  findEditable,
  splitContentAtCursor,
  syncBlockContent,
} from './SelectionManager'

// ─── 判断粘贴文本是否为多块 Markdown ──────────────────────────

const BLOCK_PATTERN = /^(#{1,6}\s|[-*+]\s|\d+\.\s|>\s|```|~~~|\$\$|---|\*\*\*|___|\|.+\|)/

export function isMultiBlockMarkdown(text: string): boolean {
  if (!text.includes('\n')) return false
  return text.split('\n').some((line) => BLOCK_PATTERN.test(line.trim()))
}

// ─── 轻量 Markdown 解析 ──────────────────────────────────────

interface ParsedBlock {
  block_type: BlockType
  content: string
  /** 类型参数（heading.level / code_block.language / list.ordered） */
  properties?: Record<string, unknown>
  children?: ParsedBlock[]
}

function parseHeading(line: string): ParsedBlock | null {
  const match = line.match(/^(#{1,6})\s+(.+)$/)
  if (!match) return null
  return {
    block_type: 'heading',
    properties: { level: match[1].length },
    content: match[2].trim(),
  }
}

function parseCodeBlock(lines: string[], startIdx: number): { block: ParsedBlock; endIdx: number } {
  const fenceLine = lines[startIdx]
  const fenceChar = fenceLine.trimStart()[0]
  const lang = fenceLine.trimStart().replace(/^[`~]{3,}/, '').trim()
  const codeLines: string[] = []
  let i = startIdx + 1

  while (i < lines.length) {
    const trimmed = lines[i].trim()
    if (trimmed.length >= 3 && [...trimmed].every((c) => c === fenceChar)) {
      i++
      break
    }
    codeLines.push(lines[i])
    i++
  }

  return {
    block: {
      block_type: 'code_block',
      properties: { language: lang || 'text' },
      content: codeLines.join('\n'),
    },
    endIdx: i,
  }
}

function parseMathBlock(lines: string[], startIdx: number): { block: ParsedBlock; endIdx: number } {
  const mathLines: string[] = []
  let i = startIdx + 1
  while (i < lines.length) {
    if (lines[i].trim() === '$$') {
      i++
      break
    }
    mathLines.push(lines[i])
    i++
  }
  return { block: { block_type: 'math_block', content: mathLines.join('\n').trim() }, endIdx: i }
}

function isThematicBreak(line: string): boolean {
  const trimmed = line.trim()
  if (trimmed.length < 3) return false
  const first = trimmed[0]
  if (!['-', '*', '_'].includes(first)) return false
  return (
    [...trimmed].every((c) => c === first || c === ' ') &&
    [...trimmed].filter((c) => c === first).length >= 3
  )
}

function parseList(lines: string[], startIdx: number): { block: ParsedBlock; endIdx: number } {
  const ordered = /^\d+\.\s/.test(lines[startIdx].trim())
  const items: ParsedBlock[] = []
  let i = startIdx

  while (i < lines.length) {
    const trimmed = lines[i].trim()
    if (trimmed === '') break
    if (!/^[-*+]\s/.test(trimmed) && !/^\d+\.\s/.test(trimmed)) break
    const text = /^[-*+]\s/.test(trimmed)
      ? trimmed.slice(2)
      : trimmed.slice(trimmed.indexOf('.') + 2)
    // list_item 直接承载文本（见 ListItemBlock）
    items.push({ block_type: 'list_item', content: text })
    i++
  }

  return {
    block: { block_type: 'list', properties: { ordered }, content: '', children: items },
    endIdx: i,
  }
}

function parseBlockquote(lines: string[], startIdx: number): { block: ParsedBlock; endIdx: number } {
  const quoteLines: string[] = []
  let i = startIdx
  while (i < lines.length) {
    if (!lines[i].trimStart().startsWith('>')) break
    quoteLines.push(lines[i].trimStart().replace(/^>\s?/, ''))
    i++
  }
  // blockquote 直接承载文本（见 BlockquoteBlock，用 useTextBlock 渲染 content）
  return { block: { block_type: 'blockquote', content: quoteLines.join('\n') }, endIdx: i }
}

export function parseMarkdownBlocks(text: string): ParsedBlock[] {
  const lines = text.split('\n')
  const blocks: ParsedBlock[] = []
  let i = 0

  while (i < lines.length) {
    const trimmed = lines[i].trim()
    if (trimmed === '') {
      i++
      continue
    }

    if (/^```|~~~/.test(trimmed)) {
      const { block, endIdx } = parseCodeBlock(lines, i)
      blocks.push(block)
      i = endIdx
      continue
    }
    if (trimmed === '$$') {
      const { block, endIdx } = parseMathBlock(lines, i)
      blocks.push(block)
      i = endIdx
      continue
    }
    const heading = parseHeading(trimmed)
    if (heading) {
      blocks.push(heading)
      i++
      continue
    }
    if (isThematicBreak(trimmed)) {
      blocks.push({ block_type: 'thematic_break', content: '' })
      i++
      continue
    }
    if (trimmed.startsWith('>')) {
      const { block, endIdx } = parseBlockquote(lines, i)
      blocks.push(block)
      i = endIdx
      continue
    }
    if (/^[-*+]\s/.test(trimmed) || /^\d+\.\s/.test(trimmed)) {
      const { block, endIdx } = parseList(lines, i)
      blocks.push(block)
      i = endIdx
      continue
    }

    const paraLines: string[] = []
    while (i < lines.length && lines[i].trim() !== '' && !BLOCK_PATTERN.test(lines[i].trim())) {
      paraLines.push(lines[i])
      i++
    }
    if (paraLines.length > 0) {
      blocks.push({ block_type: 'paragraph', content: paraLines.join('\n') })
    }
  }
  return blocks
}

// ─── 占位树构建（乐观更新用）────────────────────────────────

function buildPlaceholderTree(
  parsed: ParsedBlock[],
  parentId: string | undefined,
  docId: string,
): Block[] {
  return parsed.map((p) =>
    makeBlock({
      block_id: pendingBlockId(),
      block_type: p.block_type,
      doc_id: docId,
      content: p.content,
      ...(p.properties ? { properties: p.properties } : {}),
      parent_block_id: parentId,
      children: p.children ? buildPlaceholderTree(p.children, undefined, docId) : [],
    }),
  )
}

/** 占位树 → 扁平的 pending id 列表（用于聚焦最后一个） */
function lastPendingId(nodes: Block[]): string | undefined {
  let last: string | undefined
  for (const n of nodes) {
    last = n.block_id
    if (n.children?.length) {
      const childLast = lastPendingId(n.children)
      if (childLast) last = childLast
    }
  }
  return last
}

// ─── 顺序落库（递归 createBlock）──────────────────────────────

/**
 * 递归创建 ParsedBlock 树。
 * - 同层兄弟用 `after` 串联，保证顺序
 * - 子块用 `parent` 挂到父块（append）
 * 返回最后一个创建的 block_id（用于聚焦）。
 */
async function createParsedTree(
  ctx: CommandContext,
  parsed: ParsedBlock[],
  parentId: string | undefined,
  afterId: string | undefined,
): Promise<string | undefined> {
  let prevId = afterId
  for (const p of parsed) {
    const created = await createBlock({
      doc_id: ctx.documentId,
      block_id: crypto.randomUUID(),
      block_type: p.block_type,
      content: p.content,
      ...(p.properties ? { properties: p.properties } : {}),
      ...(parentId ? { parent: parentId } : {}),
      ...(prevId ? { after: prevId } : {}),
    })
    if (p.children?.length) {
      await createParsedTree(ctx, p.children, created.block_id, undefined)
    }
    prevId = created.block_id
  }
  return prevId
}

// ─── 智能粘贴执行 ─────────────────────────────────────────────

export async function executeSmartPaste(
  ctx: CommandContext,
  params: SmartPasteParams,
): Promise<void> {
  const editEl = findEditable(params.blockId)
  if (!editEl) return

  const { before, after } = splitContentAtCursor(editEl)
  const parsedBlocks = parseMarkdownBlocks(params.text)
  if (parsedBlocks.length === 0) return

  const tree = ctx.getTree()
  const block = findBlockById(tree, params.blockId)
  if (!block) return

  ctx.cancelPendingSave(params.blockId)

  const firstBlock = parsedBlocks[0]
  let updatedContent = before
  if (firstBlock.block_type === 'paragraph') {
    updatedContent = before + firstBlock.content
  }
  const blocksToCreate =
    firstBlock.block_type === 'paragraph' ? parsedBlocks.slice(1) : parsedBlocks
  const parentId = block.parent_block_id

  const newNodes = buildPlaceholderTree(blocksToCreate, parentId, ctx.documentId)
  const hasTail = after.length > 0
  const tailNode = hasTail
    ? makeBlock({
        block_id: pendingBlockId(),
        block_type: 'paragraph',
        doc_id: ctx.documentId,
        content: after,
        parent_block_id: parentId,
      })
    : null

  // ── 乐观更新 UI ──
  ctx.setTreeSync((prev) => {
    let updated = updateBlockInTree(prev, params.blockId, { content: updatedContent })
    let afterId: string | null = params.blockId
    for (const node of newNodes) {
      updated = insertAfter(updated, afterId, node)
      afterId = node.block_id
    }
    if (tailNode) {
      updated = insertAfter(updated, afterId, tailNode)
    }
    return updated
  })

  syncBlockContent(params.blockId, updatedContent)
  const focusId =
    (tailNode?.block_id) ??
    lastPendingId(newNodes) ??
    params.blockId
  requestAnimationFrame(() => focusBlock(focusId, 0))

  // ── 后台 API ──
  try {
    await updateBlockContent(ctx.documentId, params.blockId, updatedContent)

    // 逐段创建新块：每段追加到上一段之后（after 链式定位）
    let prevId: string | undefined = params.blockId
    prevId = (await createParsedTree(ctx, blocksToCreate, parentId, prevId)) ?? prevId
    if (tailNode) {
      void (await createParsedTree(
        ctx,
        [{ block_type: 'paragraph', content: after }],
        parentId,
        prevId,
      ))
    }

    await ctx.refetchDocument()
  } catch (err) {
    console.error('[smart-paste] 智能粘贴失败，回滚:', err)
    ctx.refetchDocument()
  }
}
