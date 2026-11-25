/**
 * 智能粘贴：把剪贴板里的 Markdown 解析成块，接在光标后面。
 *
 * 第一段是普通段落时并进当前块，其余的各成一块按顺序排在后面，光标后面没写完的文字
 * 挪到最后。界面先改，落盘排进编辑器的队列。
 */
import type { BlockNode, BlockType } from '@/types/knowledge'
import * as api from '@/api/knowledge'
import type { CommandContext } from './Commands'
import { findBlockById, insertAfter, parentOf, updateBlockInTree } from './BlockOperations'
import { canHold, makeNode } from './node'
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
  type: BlockType
  content: string
  /** 类型参数（heading.level / code_block.language / list.ordered） */
  props?: Record<string, unknown>
  children?: ParsedBlock[]
}

function parseHeading(line: string): ParsedBlock | null {
  const match = line.match(/^(#{1,6})\s+(.+)$/)
  if (!match) return null
  return {
    type: 'heading',
    props: { level: match[1].length },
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
      type: 'code_block',
      props: { language: lang || 'text' },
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
  return { block: { type: 'math_block', content: mathLines.join('\n').trim() }, endIdx: i }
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
    items.push({ type: 'list_item', content: text })
    i++
  }

  return {
    block: { type: 'list', props: { ordered }, content: '', children: items },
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
  return { block: { type: 'blockquote', content: quoteLines.join('\n') }, endIdx: i }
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
      blocks.push({ type: 'thematic_break', content: '' })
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
      blocks.push({ type: 'paragraph', content: paraLines.join('\n') })
    }
  }
  return blocks
}

// ─── 解析结果变成块 ────────────────────────────────────────────

/** 把解析出来的块变成真正的块：带着子块，ID 都是最终的。 */
function toNodes(parsed: ParsedBlock[]): BlockNode[] {
  return parsed.map((block) => ({
    ...makeNode(block.type, { content: block.content, props: block.props }),
    children: block.children ? toNodes(block.children) : [],
  }))
}

/**
 * 往上找到能装这种块的那一层。光标在列表项里粘贴段落时，列表装不下段落，
 * 段落要排在那个列表的后面。
 */
function hostFor(
  tree: BlockNode[],
  blockId: string,
  type: BlockType,
): { anchor: string; parent: string | undefined } {
  let anchor = blockId
  for (let parent = parentOf(tree, anchor); parent && !canHold(parent, type); ) {
    anchor = parent.id
    parent = parentOf(tree, anchor)
  }
  return { anchor, parent: parentOf(tree, anchor)?.id }
}

// ─── 执行 ──────────────────────────────────────────────────────

export interface SmartPasteParams {
  blockId: string
  text: string
}

/**
 * 把一段 Markdown 接在光标后面。第一段是普通段落时并进当前块，其余的各成一块。
 * 光标后面没写完的文字挪到最后，光标停在那里。
 */
export function executeSmartPaste(ctx: CommandContext, params: SmartPasteParams): void {
  const editable = findEditable(params.blockId)
  const block = findBlockById(ctx.getTree(), params.blockId)
  if (!editable || !block) return

  const parsed = parseMarkdownBlocks(params.text)
  if (parsed.length === 0) return

  const { before, after } = splitContentAtCursor(editable)
  // 这一块的正文由这里写：待发的那份取走，后端有没有它就看取没取到
  const unsent = ctx.takePendingSave(params.blockId) !== null

  const leading = parsed[0].type === 'paragraph' ? parsed[0].content : ''
  const content = before + leading
  const rest = parsed[0].type === 'paragraph' ? parsed.slice(1) : parsed
  const nodes = toNodes(rest)
  const tail = after.length > 0 ? makeNode('paragraph', { content: after }) : null
  // 新块都是段落这一类的，找一个装得下它们的位置
  const host = hostFor(ctx.getTree(), params.blockId, 'paragraph')

  ctx.setTreeSync((prev) => {
    let next = updateBlockInTree(prev, params.blockId, { content })
    let anchor = host.anchor
    for (const node of nodes) {
      next = insertAfter(next, anchor, node)
      anchor = node.id
    }
    if (tail) next = insertAfter(next, anchor, tail)
    return next
  })
  syncBlockContent(params.blockId, content)

  if (unsent || content !== (block.content ?? '')) {
    ctx.commit(`update:${params.blockId}`, (version) =>
      api.updateBlock(ctx.workspace, ctx.documentId, params.blockId, { content }, version),
    )
  }
  // 顶层各块按先后串起来。嵌套的子块随它的父块一次插进去
  let anchor = host.anchor
  for (const node of nodes) {
    ctx.commit(`insert:${node.id}`, (version) =>
      api.insertBlock(ctx.workspace, ctx.documentId, { parent: host.parent, after: anchor }, node, version),
    )
    anchor = node.id
  }
  if (tail) {
    ctx.commit(`insert:${tail.id}`, (version) =>
      api.insertBlock(ctx.workspace, ctx.documentId, { parent: host.parent, after: anchor }, tail, version),
    )
  }

  const last = tail?.id ?? nodes.at(-1)?.id ?? params.blockId
  requestAnimationFrame(() => focusBlock(last, 0))
}
