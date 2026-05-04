/**
 * SmartPaste — 智能粘贴 Markdown
 *
 * 检测粘贴板中的 Markdown 块级语法，自动解析为多个块。
 * 通过 batch API 一次性创建，乐观更新 + refetch 同步。
 */

import type { BlockNode, BlockType, BatchOp } from '@/types/api'
import { batchBlocks, updateBlock } from '@/api/client'
import type { CommandContext, SmartPasteParams } from './Commands'
import { pendingBlockId } from './Commands'
import { findBlockById, insertAfter, updateBlockInTree } from './BlockOperations'
import { focusBlock, findEditable, splitContentAtCursor, syncBlockContent } from './SelectionManager'

// ─── 判断粘贴文本是否为多块 Markdown ──────────────────────────

const BLOCK_PATTERN = /^(#{1,6}\s|[-*+]\s|\d+\.\s|>\s|```|~~~|\$\$|---|\*\*\*|___|\|.+\|)/

export function isMultiBlockMarkdown(text: string): boolean {
  if (!text.includes('\n')) return false
  return text.split('\n').some(line => BLOCK_PATTERN.test(line.trim()))
}

// ─── 轻量 Markdown 解析 ──────────────────────────────────────

interface ParsedBlock {
  block_type: BlockType
  content: string
  children?: ParsedBlock[]
}

function parseHeading(line: string): ParsedBlock | null {
  const match = line.match(/^(#{1,6})\s+(.+)$/)
  if (!match) return null
  return { block_type: { type: 'heading', level: match[1].length }, content: match[2].trim() }
}

function parseCodeBlock(lines: string[], startIdx: number): { block: ParsedBlock; endIdx: number } {
  const fenceLine = lines[startIdx]
  const fenceChar = fenceLine.trimStart()[0]
  const lang = fenceLine.trimStart().replace(/^[`~]{3,}/, '').trim()
  const codeLines: string[] = []
  let i = startIdx + 1

  while (i < lines.length) {
    const trimmed = lines[i].trim()
    if (trimmed.length >= 3 && [...trimmed].every(c => c === fenceChar)) { i++; break }
    codeLines.push(lines[i])
    i++
  }

  return {
    block: { block_type: { type: 'codeBlock', language: lang || 'text' }, content: codeLines.join('\n') },
    endIdx: i,
  }
}

function parseMathBlock(lines: string[], startIdx: number): { block: ParsedBlock; endIdx: number } {
  const mathLines: string[] = []
  let i = startIdx + 1
  while (i < lines.length) {
    if (lines[i].trim() === '$$') { i++; break }
    mathLines.push(lines[i])
    i++
  }
  return { block: { block_type: { type: 'mathBlock' }, content: mathLines.join('\n').trim() }, endIdx: i }
}

function isThematicBreak(line: string): boolean {
  const trimmed = line.trim()
  if (trimmed.length < 3) return false
  const first = trimmed[0]
  if (!['-', '*', '_'].includes(first)) return false
  return [...trimmed].every(c => c === first || c === ' ') && [...trimmed].filter(c => c === first).length >= 3
}

function parseList(lines: string[], startIdx: number): { block: ParsedBlock; endIdx: number } {
  const ordered = /^\d+\.\s/.test(lines[startIdx].trim())
  const items: ParsedBlock[] = []
  let i = startIdx

  while (i < lines.length) {
    const trimmed = lines[i].trim()
    if (trimmed === '') break
    if (!/^[-*+]\s/.test(trimmed) && !/^\d+\.\s/.test(trimmed)) break
    const text = /^[-*+]\s/.test(trimmed) ? trimmed.slice(2) : trimmed.slice(trimmed.indexOf('.') + 2)
    items.push({
      block_type: { type: 'listItem' },
      content: '',
      children: [{ block_type: { type: 'paragraph' }, content: text }],
    })
    i++
  }

  return {
    block: { block_type: { type: 'list', ordered }, content: '', children: items },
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
  return {
    block: {
      block_type: { type: 'blockquote' },
      content: '',
      children: [{ block_type: { type: 'paragraph' }, content: quoteLines.join('\n') }],
    },
    endIdx: i,
  }
}

export function parseMarkdownBlocks(text: string): ParsedBlock[] {
  const lines = text.split('\n')
  const blocks: ParsedBlock[] = []
  let i = 0

  while (i < lines.length) {
    const trimmed = lines[i].trim()
    if (trimmed === '') { i++; continue }

    if (/^```|~~~/.test(trimmed)) {
      const { block, endIdx } = parseCodeBlock(lines, i)
      blocks.push(block); i = endIdx; continue
    }
    if (trimmed === '$$') {
      const { block, endIdx } = parseMathBlock(lines, i)
      blocks.push(block); i = endIdx; continue
    }
    const heading = parseHeading(trimmed)
    if (heading) { blocks.push(heading); i++; continue }
    if (isThematicBreak(trimmed)) {
      blocks.push({ block_type: { type: 'thematicBreak' }, content: '' }); i++; continue
    }
    if (trimmed.startsWith('>')) {
      const { block, endIdx } = parseBlockquote(lines, i)
      blocks.push(block); i = endIdx; continue
    }
    if (/^[-*+]\s/.test(trimmed) || /^\d+\.\s/.test(trimmed)) {
      const { block, endIdx } = parseList(lines, i)
      blocks.push(block); i = endIdx; continue
    }

    const paraLines: string[] = []
    while (i < lines.length && lines[i].trim() !== '' && !BLOCK_PATTERN.test(lines[i].trim())) {
      paraLines.push(lines[i]); i++
    }
    if (paraLines.length > 0) {
      blocks.push({ block_type: { type: 'paragraph' }, content: paraLines.join('\n') })
    }
  }
  return blocks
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
  if (firstBlock.block_type.type === 'paragraph') {
    updatedContent = before + firstBlock.content
  }

  const blocksToCreate = firstBlock.block_type.type === 'paragraph' ? parsedBlocks.slice(1) : parsedBlocks
  const parentId = block.parent_id

  function buildNodes(parsed: ParsedBlock[]): BlockNode[] {
    return parsed.map(p => ({
      id: pendingBlockId(),
      parent_id: '',
      block_type: p.block_type,
      content: p.content,
      children: p.children ? buildNodes(p.children) : [],
      document_id: '',
      position: '',
      properties: {},
      version: 0,
      status: 'normal' as const,
      schema_version: 0,
      encrypted: false,
      created: '',
      modified: '',
      author: '',
    }))
  }

  const newNodes = buildNodes(blocksToCreate)
  const hasTail = after.length > 0
  const tailId = pendingBlockId()
  const tailNode: BlockNode | null = hasTail ? {
    id: tailId, parent_id: '', block_type: { type: 'paragraph' }, content: after, children: [],
    document_id: '', position: '', properties: {}, version: 0,
    status: 'normal', schema_version: 0, encrypted: false, created: '', modified: '', author: '',
  } : null

  // ── 乐观更新 UI ──
  ctx.setTreeSync((prev) => {
    let updated = updateBlockInTree(prev, params.blockId, { content: updatedContent })
    let afterId = params.blockId
    for (const node of newNodes) {
      node.parent_id = parentId
      updated = insertAfter(updated, afterId, node)
      afterId = node.id
    }
    if (tailNode) {
      tailNode.parent_id = parentId
      updated = insertAfter(updated, afterId, tailNode)
    }
    return updated
  })

  syncBlockContent(params.blockId, updatedContent)
  const focusId = hasTail ? tailId : (newNodes.length > 0 ? newNodes[newNodes.length - 1].id : params.blockId)
  requestAnimationFrame(() => focusBlock(focusId, 0))

  // ── 后台 API ──
  try {
    await updateBlock(params.blockId, { content: updatedContent, editor_id: ctx.editorId })

    const batchOps: BatchOp[] = []
    let prevId = params.blockId

    for (const node of newNodes) {
      batchOps.push({
        action: 'create', temp_id: node.id, parent_id: parentId, after_id: prevId,
        block_type: node.block_type, content: node.content,
      })
      prevId = node.id

      for (const child of node.children) {
        batchOps.push({
          action: 'create', temp_id: child.id, parent_id: node.id,
          block_type: child.block_type, content: child.content,
        })
        for (const subChild of child.children) {
          batchOps.push({
            action: 'create', temp_id: subChild.id, parent_id: child.id,
            block_type: subChild.block_type, content: subChild.content,
          })
        }
      }
    }

    if (tailNode) {
      batchOps.push({
        action: 'create', temp_id: tailId, parent_id: parentId, after_id: prevId,
        block_type: { type: 'paragraph' }, content: after,
      })
    }

    if (batchOps.length > 0) {
      await batchBlocks({ editor_id: ctx.editorId, operations: batchOps })
    }

    await ctx.refetchDocument()
  } catch (err) {
    console.error('[smart-paste] 智能粘贴失败，回滚:', err)
    ctx.refetchDocument()
  }
}
