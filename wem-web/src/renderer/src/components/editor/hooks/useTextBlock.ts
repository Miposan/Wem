import { useCallback, useEffect, useRef } from 'react'
import type { TextBlockProps } from '../core/types'
import { useSlashMenuDispatch, filterItems, type SlashMenuItem } from '../contexts/SlashMenuContext'
import { focusBlock } from '../core/SelectionManager'
import {
  inlineMarkdownToHtml,
  domToMarkdown,
  toggleInlineWrap,
  removeAllFormats,
  normalizeInline,
  removeTextRange,
  renderMathInElement,
} from '../core/InlineParser'
import { matchEvent } from '../core/shortcuts/registry'
import { isMultiBlockMarkdown } from '../core/smartPaste'

/** 空块按 Enter/Backspace 应转为 paragraph 而非删除的类型 */
function shouldConvertWhenEmpty(blockType: string): boolean {
  return blockType === 'heading' || blockType === 'blockquote' || blockType === 'callout'
}

/** 判断光标是否在 contentEditable 的第一行 */
function cursorOnFirstLine(el: HTMLElement): boolean {
  const sel = window.getSelection()
  if (!sel || !sel.rangeCount) return true
  const range = sel.getRangeAt(0)

  const testRange = document.createRange()
  testRange.setStart(el, 0)
  testRange.setEnd(range.startContainer, range.startOffset)

  const rect = testRange.getBoundingClientRect()
  if (rect.height === 0) return true

  const lineHeight = parseFloat(getComputedStyle(el).lineHeight) || 24
  return rect.height <= lineHeight * 1.3
}

/** 判断光标是否在 contentEditable 的最后一行 */
function cursorOnLastLine(el: HTMLElement): boolean {
  const sel = window.getSelection()
  if (!sel || !sel.rangeCount) return true
  const range = sel.getRangeAt(0)

  const testRange = document.createRange()
  testRange.setStart(range.endContainer, range.endOffset)
  testRange.setEnd(el, el.childNodes.length)

  const rect = testRange.getBoundingClientRect()
  if (rect.height === 0) return true

  const lineHeight = parseFloat(getComputedStyle(el).lineHeight) || 24
  return rect.height <= lineHeight * 1.3
}

function getCursorOffset(el: HTMLElement): number {
  const sel = window.getSelection()
  if (!sel || !sel.rangeCount) return 0
  const range = sel.getRangeAt(0)
  const preRange = range.cloneRange()
  preRange.selectNodeContents(el)
  preRange.setEnd(range.startContainer, range.startOffset)
  return preRange.toString().length
}

/**
 * 文本块共享逻辑 hook
 *
 * 抽取 ParagraphBlock / HeadingBlock / ListItem 等的共同行为：
 * - mount/块切换时同步 DOM 内容
 * - input → onContentChange
 * - 键盘操作 → onAction（Enter/Backspace/ArrowUp/ArrowDown）
 * - 斜杠命令菜单（/ 触发）
 */
export function useTextBlock({ block, onContentChange, onAction, selectedBlockIds }: TextBlockProps) {
  const ref = useRef<HTMLElement>(null)

  // ── IME 组合输入守卫 ──
  const isComposing = useRef(false)

  // format 快捷键已主动调用 onContentChange，需跳过后续 input 事件触发的重复调用
  const skipInput = useRef(false)

  const handleCompositionStart = useCallback(() => {
    isComposing.current = true
  }, [])

  const handleCompositionEnd = useCallback(() => {
    isComposing.current = false
    const el = ref.current
    if (!el) return
    onContentChange(block.block_id, domToMarkdown(el))
  }, [block.block_id, onContentChange])

  // 仅在 block.block_id 变化时同步 DOM（将 markdown 解析为 HTML）
  useEffect(() => {
    const el = ref.current
    if (!el) return
    const html = inlineMarkdownToHtml(block.content ?? '')
    el.innerHTML = html
    renderMathInElement(el)
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [block.block_id])

  // ── 斜杠命令 ──
  // 只订阅 dispatch（stable，不随 state 变化而 re-render）
  const slashMenu = useSlashMenuDispatch()

  const slashPending = useRef<{ offset: number } | null>(null)

  // 稳定的 onAction ref
  const onActionRef = useRef(onAction)
  onActionRef.current = onAction

  const handleSlashSelect = useCallback(
    (item: SlashMenuItem) => {
      const el = ref.current
      if (!el) return
      const st = slashMenu.getState()
      const offset = st.slashOffset
      const filterLen = st.filter.length
      // Remove "/filter" from DOM preserving inline formatting
      removeTextRange(el, offset, offset + 1 + filterLen)
      slashMenu.close()
      onActionRef.current({
        type: 'convert-block',
        blockId: block.block_id,
        content: domToMarkdown(el),
        blockType: item.blockType,
        ...(item.properties ? { properties: item.properties } : {}),
      })
      setTimeout(() => focusBlock(block.block_id, 0), 0)
    },
    // slashMenu 是 stable dispatch（useSlashMenuDispatch 保证引用不变），加入 deps 消除警告
    [block.block_id, slashMenu],
  )

  // ── 粘贴 → 智能识别 Markdown ──

  const handlePaste = useCallback(
    (e: React.ClipboardEvent) => {
      const text = e.clipboardData.getData('text/plain')
      if (!text) return
      e.preventDefault()

      // 多块 Markdown → smart-paste action
      if (isMultiBlockMarkdown(text)) {
        onActionRef.current({ type: 'smart-paste', blockId: block.block_id, text })
        return
      }

      // 单行：解析行内 markdown，保留格式
      if (/[*`$=+]/.test(text)) {
        document.execCommand('insertHTML', false, inlineMarkdownToHtml(text))
        const el = ref.current
        if (el) renderMathInElement(el)
      } else {
        document.execCommand('insertText', false, text)
      }
    },
    [block.block_id],
  )

  const handleInput = useCallback(
    (e: React.FormEvent<HTMLElement>) => {
      if ((e.nativeEvent as InputEvent).isComposing) return
      if (isComposing.current) return
      if (skipInput.current) {
        skipInput.current = false
        return
      }
      const el = ref.current
      if (!el) return

      // InlineToolbar 通过 DOM 属性标记跳过（跨组件，无法访问 ref）
      if (el.dataset.skipInput) {
        delete el.dataset.skipInput
        return
      }

      onContentChange(block.block_id, domToMarkdown(el))

      // 斜杠命令：首次输入 / 触发菜单
      if (slashPending.current) {
        const pending = slashPending.current
        slashPending.current = null
        const sel = window.getSelection()
        if (sel && sel.rangeCount > 0) {
          const range = sel.getRangeAt(0)
          let rect = range.getBoundingClientRect()
          // 空块时光标 rect 可能为零，回退到元素位置
          if (rect.width === 0 && rect.height === 0) {
            rect = el.getBoundingClientRect()
          }
          slashMenu.trigger({
            blockId: block.block_id,
            x: rect.left,
            y: rect.bottom,
            slashOffset: pending.offset,
          })
        }
        return
      }

      // 斜杠菜单已打开：更新过滤文字
      const smState = slashMenu.getState()
      if (smState.visible && smState.blockId === block.block_id) {
        const text = el.textContent || ''
        const cursorOffset = getCursorOffset(el)
        if (text[smState.slashOffset] !== '/') {
          slashMenu.close()
        } else {
          slashMenu.setFilter(text.slice(smState.slashOffset + 1, cursorOffset))
        }
      }
    },
    [block.block_id, onContentChange, slashMenu],
  )

  const handleEmptyBlockAction = useCallback(
    (mode: 'backspace' | 'delete' = 'backspace') => {
      const t = block.block_type
      if (t === 'list_item') {
        onActionRef.current({
          type: mode === 'delete' ? 'exit-list' : 'outdent-list-item',
          blockId: block.block_id,
        })
      } else if (shouldConvertWhenEmpty(t)) {
        onActionRef.current({
          type: 'convert-block',
          blockId: block.block_id,
          content: '',
          blockType: 'paragraph',
        })
      } else {
        onActionRef.current({ type: 'delete', blockId: block.block_id })
      }
    },
    [block.block_id, block.block_type],
  )

  const handleKeyDown = useCallback(
    (e: React.KeyboardEvent) => {
      const el = ref.current
      if (!el) return

      if (isComposing.current) return

      // ── 行内格式快捷键 ──
      if (matchEvent(e, 'inline.bold')) {
        e.preventDefault()
        skipInput.current = true
        document.execCommand('bold')
        normalizeInline(el)
        onContentChange(block.block_id, domToMarkdown(el))
        return
      }
      if (matchEvent(e, 'inline.italic')) {
        e.preventDefault()
        skipInput.current = true
        document.execCommand('italic')
        normalizeInline(el)
        onContentChange(block.block_id, domToMarkdown(el))
        return
      }
      if (matchEvent(e, 'inline.underline')) {
        e.preventDefault()
        skipInput.current = true
        document.execCommand('underline')
        normalizeInline(el)
        onContentChange(block.block_id, domToMarkdown(el))
        return
      }
      if (matchEvent(e, 'inline.code')) {
        e.preventDefault()
        skipInput.current = true
        toggleInlineWrap(el, 'code')
        onContentChange(block.block_id, domToMarkdown(el))
        return
      }
      if (matchEvent(e, 'inline.highlight')) {
        e.preventDefault()
        skipInput.current = true
        toggleInlineWrap(el, 'mark')
        onContentChange(block.block_id, domToMarkdown(el))
        return
      }
      if (matchEvent(e, 'inline.inlineMath')) {
        e.preventDefault()
        skipInput.current = true
        toggleInlineWrap(el, 'span', 'inline-math')
        renderMathInElement(el)
        onContentChange(block.block_id, domToMarkdown(el))
        return
      }
      if (matchEvent(e, 'inline.clearFormat')) {
        e.preventDefault()
        skipInput.current = true
        removeAllFormats(el)
        normalizeInline(el)
        onContentChange(block.block_id, domToMarkdown(el))
        return
      }

      const smState = slashMenu.getState()
      const filteredItems = filterItems(smState.filter)

      // ── 斜杠菜单键盘交互 ──
      if (smState.visible && smState.blockId === block.block_id) {
        if (e.key === 'ArrowDown') {
          e.preventDefault()
          slashMenu.navigate('down')
          return
        }
        if (e.key === 'ArrowUp') {
          e.preventDefault()
          slashMenu.navigate('up')
          return
        }
        if (e.key === 'Enter') {
          e.preventDefault()
          const item = filteredItems[smState.selectedIndex]
          if (item) handleSlashSelect(item)
          return
        }
        if (e.key === 'Escape') {
          e.preventDefault()
          slashMenu.close()
          return
        }
        // 其他键继续传递给正常处理（用于更新过滤文字）
      }

      // ── 跨块选区 Backspace / Delete → delete-range ──
      if ((e.key === 'Backspace' || e.key === 'Delete') && selectedBlockIds.size > 1) {
        e.preventDefault()
        onActionRef.current({ type: 'delete-range', blockIds: Array.from(selectedBlockIds) })
        return
      }

      const sel = window.getSelection()
      if (!sel || !sel.rangeCount) return

      const text = el.textContent || ''

      const offset = getCursorOffset(el)

      const atStart = offset === 0
      const atEnd = offset === text.length
      const isEmpty = text.length === 0

      if (!sel.isCollapsed && (e.key === 'Backspace' || e.key === 'Delete')) {
        return
      }

      // ListItem: Tab / Shift+Tab 调整列表层级
      if (matchEvent(e, 'block.indent') && block.block_type === 'list_item') {
        e.preventDefault()
        onActionRef.current({ type: 'indent-list-item', blockId: block.block_id })
        return
      }
      if (matchEvent(e, 'block.outdent') && block.block_type === 'list_item') {
        e.preventDefault()
        onActionRef.current({ type: 'outdent-list-item', blockId: block.block_id })
        return
      }

      // ── / 触发斜杠菜单 ──
      if (e.key === '/') {
        slashPending.current = { offset }
        // 不阻止默认行为，让 / 插入到文本中，在 handleInput 中触发菜单
      }

      // ── Markdown 快捷键（对所有文本块生效）──
      if (e.key === ' ' && block.block_type !== 'list_item') {
        const beforeCursor = text.slice(0, offset)

        const headingMatch = beforeCursor.match(/^(#{1,6})$/)
        if (headingMatch) {
          e.preventDefault()
          removeTextRange(el, 0, offset)
          onActionRef.current({
            type: 'convert-block',
            blockId: block.block_id,
            content: domToMarkdown(el),
            blockType: 'heading',
            properties: { level: headingMatch[1].length },
          })
          return
        }

        const ulMatch = beforeCursor.match(/^[-*]$/)
        if (ulMatch) {
          e.preventDefault()
          removeTextRange(el, 0, offset)
          onActionRef.current({
            type: 'convert-block',
            blockId: block.block_id,
            content: domToMarkdown(el),
            blockType: 'list',
            properties: { ordered: false },
          })
          return
        }

        const olMatch = beforeCursor.match(/^(\d+)\.$/)
        if (olMatch) {
          e.preventDefault()
          removeTextRange(el, 0, offset)
          onActionRef.current({
            type: 'convert-block',
            blockId: block.block_id,
            content: domToMarkdown(el),
            blockType: 'list',
            properties: { ordered: true },
          })
          return
        }

        if (beforeCursor === '>') {
          e.preventDefault()
          removeTextRange(el, 0, offset)
          onActionRef.current({
            type: 'convert-block',
            blockId: block.block_id,
            content: domToMarkdown(el),
            blockType: 'blockquote',
          })
          return
        }

        const codeMatch = beforeCursor.match(/^```(\w*)$/)
        if (codeMatch) {
          e.preventDefault()
          removeTextRange(el, 0, offset)
          onActionRef.current({
            type: 'convert-block',
            blockId: block.block_id,
            content: domToMarkdown(el),
            blockType: 'code_block',
            properties: { language: codeMatch[1] || 'text' },
          })
          return
        }

        if (beforeCursor === '$$') {
          e.preventDefault()
          el.textContent = ''
          onActionRef.current({
            type: 'convert-block',
            blockId: block.block_id,
            content: '',
            blockType: 'math_block',
          })
          return
        }
      }

      // --- / *** / ___ + Enter → 分割线
      if (
        matchEvent(e, 'block.split') &&
        block.block_type !== 'list_item' &&
        /^(---|\*\*\*|___)$/.test(text.trim())
      ) {
        e.preventDefault()
        el.textContent = ''
        onActionRef.current({
          type: 'convert-block',
          blockId: block.block_id,
          content: '',
          blockType: 'thematic_break',
        })
        return
      }

      // Enter → 拆分
      if (matchEvent(e, 'block.split')) {
        e.preventDefault()
        if (block.block_type === 'list_item' && isEmpty) {
          onActionRef.current({ type: 'exit-list', blockId: block.block_id })
        } else if (isEmpty && shouldConvertWhenEmpty(block.block_type)) {
          onActionRef.current({
            type: 'convert-block',
            blockId: block.block_id,
            content: '',
            blockType: 'paragraph',
          })
        } else {
          onActionRef.current({ type: 'split' })
        }
        return
      }

      // Backspace at start of empty → 转换或删除块
      if (e.key === 'Backspace' && atStart && isEmpty) {
        e.preventDefault()
        handleEmptyBlockAction()
        return
      }

      // Backspace at start with content → 与前块合并
      if (e.key === 'Backspace' && atStart && !isEmpty) {
        e.preventDefault()
        onActionRef.current({ type: 'merge-with-previous', blockId: block.block_id })
        return
      }

      if (matchEvent(e, 'nav.prevBlock')) {
        if (cursorOnFirstLine(el)) {
          e.preventDefault()
          onActionRef.current({ type: 'focus-previous', blockId: block.block_id })
        }
        return
      }
      if (matchEvent(e, 'nav.nextBlock')) {
        if (cursorOnLastLine(el)) {
          e.preventDefault()
          onActionRef.current({ type: 'focus-next', blockId: block.block_id })
        }
        return
      }
      if (matchEvent(e, 'nav.prevBlockH') && atStart) {
        e.preventDefault()
        onActionRef.current({ type: 'focus-previous', blockId: block.block_id })
        return
      }
      if (matchEvent(e, 'nav.nextBlockH') && atEnd) {
        e.preventDefault()
        onActionRef.current({ type: 'focus-next', blockId: block.block_id })
        return
      }

      // Delete at end → 与下一块合并
      if (e.key === 'Delete' && atEnd && !isEmpty) {
        e.preventDefault()
        onActionRef.current({ type: 'merge-with-next', blockId: block.block_id })
        return
      }

      // Delete at end of empty
      if (e.key === 'Delete' && atEnd && isEmpty) {
        e.preventDefault()
        handleEmptyBlockAction('delete')
        return
      }
    },
    [block.block_id, block.block_type, selectedBlockIds, handleSlashSelect, handleEmptyBlockAction, onContentChange, slashMenu],
  )

  return { ref, handleInput, handleKeyDown, handlePaste, handleCompositionStart, handleCompositionEnd }
}

/** 从 useTextBlock 返回值构建 contentEditable 元素的共享 props */
export function textBlockEditableProps(
  result: ReturnType<typeof useTextBlock>,
  readonly: boolean,
  placeholder: string,
) {
  return {
    contentEditable: !readonly as false,
    suppressContentEditableWarning: true as const,
    'data-placeholder': placeholder,
    onInput: result.handleInput,
    onKeyDown: result.handleKeyDown,
    onPaste: result.handlePaste,
    onCompositionStart: result.handleCompositionStart,
    onCompositionEnd: result.handleCompositionEnd,
  }
}
