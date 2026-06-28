/**
 * WemEditor — 块编辑器主组件
 *
 * 架构：
 *   用户操作 → useTextBlock → handleAction → OperationQueue → Command
 *                                                        ↓
 *                                               API 同步 (await createBlock/...)
 *                                               更新 UI (flushSync + 真实数据)
 *                                               光标从 DOM 读取 (getCursorPosition)
 *                                               DOM 光标 (SelectionManager)
 *
 * 核心设计：
 * - 自持文档加载：documentId 变化时 listBlocks + buildBlockTree 组装物理树
 * - 多端实时：订阅 block.* 广播 → debounce refetch；自身编辑窗口内抑制回声
 * - 乐观更新：结构操作先更新 UI（零延迟），后台发 API，用真实数据同步
 * - Command 从 DOM 读取光标：OperationQueue 串行保证 DOM 始终最新
 */

import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { flushSync } from 'react-dom'
import type { Block } from '@/types/knowledge'
import { listBlocks, createBlock } from '@/api/knowledge'
import { buildBlockTree } from './core/blockTree'
import { wsClient } from '@/api/ws'
import { BlockTreeRenderer } from './components/BlockTreeRenderer'
import {
  flattenTree,
  findBlockById,
  insertAfter,
} from './core/BlockOperations'
import { OperationQueue } from './core/OperationQueue'
import {
  executeSplit,
  executeDelete,
  executeMerge,
  executeMergeNext,
  executeFocusPrevious,
  executeFocusNext,
  executeConvertBlock,
  executeMove,
  executeMoveHeadingTree,
  executeToggleListType,
  executeIndentListItem,
  executeOutdentListItem,
  executeExitList,
  executeExitCodeBlock,
  executeDeleteRange,
  executeAddBlockAfter,
} from './core/Commands'
import { executeSmartPaste } from './core/smartPaste'
import type { CommandContext } from './core/Commands'
import type { BlockAction, EditorSelection } from './core/types'
import { getSelectedBlockIdsSet } from './core/EditorSelection'
import { useSelectionManager } from './hooks/useSelectionManager'
import { useBlockDrag } from './hooks/useBlockDrag'
import { BlockContextMenu } from './components/BlockContextMenu'
import type { BlockContextMenuState, BlockContextAction } from './components/BlockContextMenu'
import { SlashMenuProvider, type SlashMenuItem } from './contexts/SlashMenuContext'
import { SlashCommandMenu } from './components/SlashCommandMenu'
import { InlineToolbar } from './components/InlineToolbar'
import { MathEditPopup } from './components/MathEditPopup'
import {
  HeadingNumberingProvider,
  computeHeadingNumbers,
} from './contexts/HeadingNumbering'
import { EditorSettingsProvider, type EditorSettings } from './contexts/EditorSettings'
import { UndoStack } from './core/undo/UndoStack'
import { focusBlock, getCursorPosition } from './core/SelectionManager'
import { useContentSave } from './hooks/useContentSave'
import { useImageHandlers } from './hooks/useImageHandlers'
import { useUndoRedo } from './hooks/useUndoRedo'

/** 自身编辑回声抑制窗口：最后一次编辑后此时间内的 block.* 广播视为自身回声 */
const ECHO_SUPPRESS_MS = 1500
/** 外部变更通知的 refetch debounce */
const NOTIFY_REFETCH_DEBOUNCE_MS = 300

// ─── Props ───

export interface WemEditorProps {
  documentId: string
  readonly?: boolean
  placeholder?: string
  headingNumbering?: boolean
  codeBlockWrap?: boolean
}

// ─── Main Component ───

export function WemEditor({
  documentId,
  readonly = false,
  placeholder = '输入 / 插入块…',
  headingNumbering = false,
  codeBlockWrap = false,
}: WemEditorProps) {
  const [tree, setTreeState] = useState<Block[]>([])
  const [loaded, setLoaded] = useState(false)
  const [collapsedIds, setCollapsedIds] = useState<Set<string>>(new Set())
  const [selectedBlockIds, setSelectedBlockIds] = useState<Set<string>>(new Set())
  const [contextMenuState, setContextMenuState] = useState<BlockContextMenuState>({
    visible: false,
    x: 0,
    y: 0,
    block: null,
  })
  const treeRef = useRef<Block[]>([])
  const undoStackRef = useRef(new UndoStack())

  /** 最后一次编辑（内容/结构）时间戳，用于抑制自身广播回声 */
  const lastEditAtRef = useRef(0)
  const markEdit = useCallback(() => {
    lastEditAtRef.current = Date.now()
  }, [])

  const headingNumberMap = useMemo(() => {
    if (!headingNumbering) return null
    return computeHeadingNumbers(tree)
  }, [headingNumbering, tree])

  const editorSettings = useMemo<EditorSettings>(
    () => ({ codeBlockWrap }),
    [codeBlockWrap],
  )

  // ─── 跨块选区刚结束标记 ───
  const crossBlockSelectionRef = useRef(false)
  const creatingBlankBlockRef = useRef(false)
  const selectionRef = useRef<EditorSelection | null>(null)
  const clearSelectionRef = useRef<() => void>(() => {})

  // ─── 跨块选区 ───

  const handleSelectionChange = useCallback(
    (newSelection: EditorSelection | null) => {
      crossBlockSelectionRef.current = newSelection !== null
      selectionRef.current = newSelection
      const ids = getSelectedBlockIdsSet(treeRef.current, newSelection)
      setSelectedBlockIds(ids)

      // 通知 Copilot 面板选区变化
      window.dispatchEvent(
        new CustomEvent('wem:block-selection', {
          detail: { blocks: Array.from(ids, (id) => ({ id })) },
        }),
      )
    },
    [],
  )

  const { selectionHandlers, clearSelection } = useSelectionManager({
    onSelectionChange: handleSelectionChange,
  })
  clearSelectionRef.current = clearSelection

  // ─── 拖拽 action 转发 ref（解决 handleAction 循环依赖） ──
  const handleActionRef = useRef<(action: BlockAction) => void>(() => {})

  const handleDragAction = useCallback((action: BlockAction) => {
    handleActionRef.current(action)
  }, [])

  const { dragState, dragHandlers } = useBlockDrag({
    getTree: () => treeRef.current,
    onAction: handleDragAction,
    isCollapsed: (id) => collapsedIds.has(id),
  })

  const opQueue = useRef(
    new OperationQueue((err, label) => {
      console.error(`[opQueue] ${label} 失败:`, err)
    }),
  )

  // ─── 文档加载 / refetch ──

  const loadDocument = useCallback(
    async (id: string): Promise<Block[]> => {
      const flat = await listBlocks(id)
      return buildBlockTree(flat)
    },
    [],
  )

  const applyTree = useCallback(
    (next: Block[]) => {
      treeRef.current = next
      setTreeState(next)
    },
    [],
  )

  // ─── Tree 更新封装 ───
  //
  // 关键设计：treeRef.current 是"单一真相源"。
  // 所有更新先作用于 treeRef.current，再同步给 React 触发 re-render。

  /** 同步更新（flushSync），用于需要立即 DOM 的操作（split/delete/merge 的乐观更新） */
  const setTreeSync = useCallback((updater: (prev: Block[]) => Block[]) => {
    const next = updater(treeRef.current)
    treeRef.current = next
    flushSync(() => {
      setTreeState(next)
    })
  }, [])

  // ─── 折叠控制 ───

  const handleToggleCollapse = useCallback((blockId: string) => {
    setCollapsedIds((prev) => {
      const next = new Set(prev)
      if (next.has(blockId)) {
        next.delete(blockId)
      } else {
        next.add(blockId)
      }
      return next
    })
  }, [])

  // ─── 块聚焦事件 → 通知 Copilot ───

  const handleEditorFocusIn = useCallback((e: React.FocusEvent<HTMLDivElement>) => {
    const blockEl = (e.target as HTMLElement).closest('[data-block-id]')
    if (!blockEl) return
    const blockId = blockEl.getAttribute('data-block-id')
    if (!blockId) return
    window.dispatchEvent(
      new CustomEvent('wem:block-selection', {
        detail: { blocks: [{ id: blockId }] },
      }),
    )
  }, [])

  // ─── 文档切换：加载 + 重置 ───

  useEffect(() => {
    let cancelled = false
    setLoaded(false)
    setCollapsedIds(new Set())
    opQueue.current.clear()
    undoStackRef.current.clear()

    wsClient
      .connect()
      .then(async () => {
        if (cancelled) return
        const blocks = await loadDocument(documentId)
        if (cancelled) return
        applyTree(blocks)
        setLoaded(true)
      })
      .catch((e) => console.error('[editor] 加载文档失败', e))

    return () => {
      cancelled = true
    }
  }, [documentId, loadDocument, applyTree])

  // ─── 多端实时：订阅 block.* 广播 ──
  //
  // 自身编辑（内容/结构）在 ECHO_SUPPRESS_MS 窗口内的广播视为回声跳过；
  // 外部变更 debounce 后 refetch（避免短时间多次广播触发频繁拉取）。
  const refetchTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  useEffect(() => {
    const handleNotify = () => {
      if (Date.now() - lastEditAtRef.current < ECHO_SUPPRESS_MS) return
      if (refetchTimerRef.current) clearTimeout(refetchTimerRef.current)
      refetchTimerRef.current = setTimeout(() => {
        loadDocument(documentId)
          .then(applyTree)
          .catch((e) => console.error('[editor] 同步刷新失败', e))
      }, NOTIFY_REFETCH_DEBOUNCE_MS)
    }
    const offs = [
      wsClient.onNotification('block.created', handleNotify),
      wsClient.onNotification('block.updated', handleNotify),
      wsClient.onNotification('block.deleted', handleNotify),
    ]
    return () => {
      offs.forEach((off) => off())
      if (refetchTimerRef.current) clearTimeout(refetchTimerRef.current)
    }
  }, [documentId, loadDocument, applyTree])

  // ─── Sub-hooks ───

  const { handleContentChange: rawContentChange, cancelPendingSave, clearAllPendingSaves } =
    useContentSave({
      documentId,
      treeRef,
      undoStackRef,
      setTreeState: applyTree,
    })

  // 包一层 markEdit：内容变更标记编辑活动（抑制广播回声）
  const handleContentChange = useCallback(
    (blockId: string, content: string) => {
      markEdit()
      rawContentChange(blockId, content)
    },
    [markEdit, rawContentChange],
  )

  const { handleUndo, handleRedo } = useUndoRedo({
    documentId,
    opQueue,
    undoStackRef,
    setTreeSync,
    cancelPendingSave,
    clearAllPendingSaves,
  })

  const { handleEditorPaste, handleEditorDrop } = useImageHandlers({
    readonly,
    documentId,
    getTree: () => treeRef.current,
    setTreeSync,
  })

  // ─── Command Context ───

  const makeContext = useCallback(
    (): CommandContext => ({
      documentId,
      getTree: () => treeRef.current,
      setTreeSync,
      cancelPendingSave,
      refetchDocument: async () => {
        const blocks = await loadDocument(documentId)
        applyTree(blocks)
      },
    }),
    [documentId, setTreeSync, cancelPendingSave, loadDocument, applyTree],
  )

  /** 结构操作入队辅助 + UndoStack 快照 */
  const enqueueStructuralOp = useCallback(
    (label: string, execute: (ctx: CommandContext) => Promise<void>) => {
      markEdit()
      opQueue.current.enqueue({
        label,
        execute: async () => {
          const ctx = makeContext()
          const beforeTree = structuredClone(ctx.getTree())
          const cursor = getCursorPosition()
          await execute(ctx)
          const afterTree = structuredClone(ctx.getTree())
          undoStackRef.current.pushStructural(beforeTree, afterTree, cursor?.blockId)
        },
      })
    },
    [makeContext, markEdit],
  )

  // ─── 结构变更（Enter/Backspace 等）→ 通过队列序列化 ───

  const handleAction = useCallback(
    (action: BlockAction) => {
      if (selectionRef.current) clearSelectionRef.current()

      switch (action.type) {
        case 'split':
          enqueueStructuralOp('split', (ctx) => executeSplit(ctx))
          break
        case 'delete': {
          const { blockId } = action
          enqueueStructuralOp(`delete:${blockId}`, (ctx) => executeDelete(ctx, { blockId }))
          break
        }
        case 'merge-with-previous': {
          const { blockId } = action
          enqueueStructuralOp(`merge:${blockId}`, (ctx) => executeMerge(ctx, { blockId }))
          break
        }
        case 'merge-with-next': {
          const { blockId } = action
          enqueueStructuralOp(`merge-next:${blockId}`, (ctx) => executeMergeNext(ctx, { blockId }))
          break
        }
        case 'convert-block': {
          const { blockId, content, blockType, properties } = action
          enqueueStructuralOp(`convert:${blockId}`, (ctx) =>
            executeConvertBlock(ctx, { blockId, content, blockType, properties }),
          )
          break
        }
        case 'delete-range': {
          const { blockIds } = action
          if (blockIds.length === 0) break
          enqueueStructuralOp('delete-range', (ctx) => executeDeleteRange(ctx, { blockIds }))
          break
        }
        case 'move-block': {
          const { blockId, target } = action
          enqueueStructuralOp(`move:${blockId}`, (ctx) => executeMove(ctx, { blockId, target }))
          break
        }
        case 'move-heading-tree': {
          const { blockId, target } = action
          enqueueStructuralOp(`move-heading-tree:${blockId}`, (ctx) =>
            executeMoveHeadingTree(ctx, { blockId, target }),
          )
          break
        }
        case 'toggle-list-type': {
          const { blockId } = action
          enqueueStructuralOp(`toggle-list-type:${blockId}`, (ctx) =>
            executeToggleListType(ctx, blockId),
          )
          break
        }
        case 'indent-list-item': {
          const { blockId } = action
          enqueueStructuralOp(`indent-list-item:${blockId}`, (ctx) =>
            executeIndentListItem(ctx, blockId),
          )
          break
        }
        case 'outdent-list-item': {
          const { blockId } = action
          enqueueStructuralOp(`outdent-list-item:${blockId}`, (ctx) =>
            executeOutdentListItem(ctx, blockId),
          )
          break
        }
        case 'exit-list': {
          const { blockId } = action
          enqueueStructuralOp(`exit-list:${blockId}`, (ctx) => executeExitList(ctx, blockId))
          break
        }
        case 'exit-code-block': {
          const { blockId, content } = action
          enqueueStructuralOp(`exit-code-block:${blockId}`, (ctx) =>
            executeExitCodeBlock(ctx, blockId, content),
          )
          break
        }
        case 'add-block-after': {
          const { blockId } = action
          enqueueStructuralOp(`add-after:${blockId}`, (ctx) =>
            executeAddBlockAfter(ctx, { afterBlockId: blockId, documentId }),
          )
          break
        }
        case 'smart-paste': {
          const { blockId, text } = action
          enqueueStructuralOp(`smart-paste:${blockId}`, (ctx) =>
            executeSmartPaste(ctx, { blockId, text }),
          )
          break
        }
        // 导航操作 → 无 API 调用，无需队列
        case 'focus-previous':
          executeFocusPrevious(makeContext(), action.blockId)
          break
        case 'focus-next':
          executeFocusNext(makeContext(), action.blockId)
          break
      }
    },
    [makeContext, enqueueStructuralOp, documentId],
  )

  // 同步 ref → useBlockDrag 的回调现在能调用最新的 handleAction
  useEffect(() => {
    handleActionRef.current = handleAction
  })

  /** 键盘快捷键 */
  const handleEditorKeyDown = useCallback(
    (e: React.KeyboardEvent) => {
      // Ctrl+Z (undo)
      if ((e.ctrlKey || e.metaKey) && e.key === 'z' && !e.shiftKey) {
        e.preventDefault()
        handleUndo()
        return
      }
      // Ctrl+Shift+Z or Ctrl+Y (redo)
      if (
        ((e.ctrlKey || e.metaKey) && e.key === 'z' && e.shiftKey) ||
        ((e.ctrlKey || e.metaKey) && e.key === 'y')
      ) {
        e.preventDefault()
        handleRedo()
        return
      }
      // Ctrl+A → 全选所有块
      if ((e.ctrlKey || e.metaKey) && e.key === 'a') {
        const flat = flattenTree(treeRef.current)
        if (flat.length < 2) return // 单块或空文档交给浏览器原生全选
        const first = flat[0]
        const last = flat[flat.length - 1]
        e.preventDefault()
        handleSelectionChange({
          anchorBlockId: first.block_id,
          anchorOffset: 0,
          focusBlockId: last.block_id,
          focusOffset: (last.content ?? '').length,
        })
        return
      }
      // Escape → 清除跨块选区
      if (e.key === 'Escape') {
        if (selectionRef.current) {
          e.preventDefault()
          clearSelectionRef.current()
        }
        return
      }
    },
    [handleUndo, handleRedo, handleSelectionChange],
  )

  // ─── 空白区域点击 → 聚焦编辑入口 ───

  const focusLastBlockIfParagraph = useCallback((): boolean => {
    const lastBlock = treeRef.current.at(-1)
    if (!lastBlock || lastBlock.block_type !== 'paragraph') return false

    focusBlock(lastBlock.block_id, (lastBlock.content ?? '').length)
    return true
  }, [])

  const createParagraphFromBlank = useCallback(() => {
    if (readonly || creatingBlankBlockRef.current) return

    creatingBlankBlockRef.current = true
    markEdit()

    const currentTree = treeRef.current
    const lastTopLevelBlock = currentTree.at(-1)

    createBlock({
      doc_id: documentId,
      block_id: crypto.randomUUID(),
      block_type: 'paragraph',
      content: '',
      ...(lastTopLevelBlock ? { after: lastTopLevelBlock.block_id } : {}),
    })
      .then((created) => {
        const newBlock: Block = { ...created, children: [] }
        setTreeSync((prev) => [...prev, newBlock])
        requestAnimationFrame(() => focusBlock(created.block_id))
      })
      .catch((err) => console.error('[editor] 创建空白段落失败:', err))
      .finally(() => {
        creatingBlankBlockRef.current = false
      })
  }, [readonly, documentId, setTreeSync, markEdit])

  const handleEditorClick = useCallback(
    (e: React.MouseEvent) => {
      if (readonly) return
      // 点击在已有块上，忽略
      if ((e.target as HTMLElement).closest('[data-block-id]')) return

      // 跨块选区刚结束后，click 在公共祖先触发，跳过聚焦逻辑
      if (crossBlockSelectionRef.current) {
        crossBlockSelectionRef.current = false
        return
      }

      // 只在点击到编辑器底部空白区域（所有块之下）时才聚焦/创建段落
      const editorEl = e.currentTarget as HTMLElement
      const blockTree = editorEl.querySelector('.wem-block-tree')
      if (blockTree && blockTree.lastElementChild) {
        const lastRect = blockTree.lastElementChild.getBoundingClientRect()
        if (e.clientY < lastRect.bottom) return
      }

      if (focusLastBlockIfParagraph()) return
      createParagraphFromBlank()
    },
    [readonly, focusLastBlockIfParagraph, createParagraphFromBlank],
  )

  // ─── 右键菜单 ───

  const handleBlockContextMenu = useCallback((e: React.MouseEvent, block: Block) => {
    e.preventDefault()
    setContextMenuState({
      visible: true,
      x: e.clientX,
      y: e.clientY,
      block,
    })
  }, [])

  const handleContextMenuClose = useCallback(() => {
    setContextMenuState((prev) => ({ ...prev, visible: false }))
  }, [])

  const handleContextAction = useCallback(
    (action: BlockContextAction) => {
      switch (action.type) {
        case 'delete':
          handleAction({ type: 'delete', blockId: action.blockId })
          break
        case 'copy': {
          const block = findBlockById(treeRef.current, action.blockId)
          if (block) navigator.clipboard.writeText(block.content ?? '').catch(() => {})
          break
        }
        case 'cut': {
          const block = findBlockById(treeRef.current, action.blockId)
          if (block) {
            navigator.clipboard.writeText(block.content ?? '').catch(() => {})
            handleAction({ type: 'delete', blockId: action.blockId })
          }
          break
        }
        case 'duplicate': {
          const block = findBlockById(treeRef.current, action.blockId)
          if (block) {
            markEdit()
            createBlock({
              doc_id: documentId,
              block_id: crypto.randomUUID(),
              block_type: block.block_type,
              content: block.content ?? '',
              ...(Object.keys(block.properties).length > 0
                ? { properties: block.properties }
                : {}),
              after: block.block_id,
            })
              .then((created) => {
                const newBlock: Block = { ...created, children: [] }
                setTreeSync((prev) => insertAfter(prev, block.block_id, newBlock))
              })
              .catch((err) => console.error('[context-menu] 复制块失败:', err))
          }
          break
        }
        case 'convert': {
          const block = findBlockById(treeRef.current, action.blockId)
          if (block) {
            handleAction({
              type: 'convert-block',
              blockId: action.blockId,
              content: block.content ?? '',
              blockType: action.blockType,
              ...(action.properties ? { properties: action.properties } : {}),
            })
          }
          break
        }
        case 'copy-id':
          navigator.clipboard.writeText(action.blockId).catch(() => {})
          break
      }
    },
    [handleAction, documentId, setTreeSync, markEdit],
  )

  // ── 斜杠菜单选中回调 ──
  const handleSlashSelect = useCallback(
    (item: SlashMenuItem, blockId: string, slashOffset: number, filterLen: number) => {
      const block = findBlockById(treeRef.current, blockId)
      if (!block) return
      const text = block.content ?? ''
      const newContent = text.slice(0, slashOffset) + text.slice(slashOffset + 1 + filterLen)
      handleAction({
        type: 'convert-block',
        blockId,
        content: newContent,
        blockType: item.blockType,
        ...(item.properties ? { properties: item.properties } : {}),
      })
      setTimeout(() => focusBlock(blockId, 0), 0)
    },
    [handleAction],
  )

  if (!loaded) {
    return <div className="wem-editor-root wem-editor-loading">加载中…</div>
  }

  return (
    <SlashMenuProvider>
      <EditorSettingsProvider value={editorSettings}>
        <HeadingNumberingProvider map={headingNumberMap}>
          <div
            className="wem-editor-root"
            onClick={handleEditorClick}
            onKeyDown={handleEditorKeyDown}
            onPaste={handleEditorPaste}
            onDrop={handleEditorDrop}
            onFocusCapture={handleEditorFocusIn}
            {...selectionHandlers}
          >
            <BlockTreeRenderer
              blocks={tree}
              readonly={readonly}
              placeholder={placeholder}
              collapsedIds={collapsedIds}
              selectedBlockIds={selectedBlockIds}
              dragState={dragState}
              dragHandlers={dragHandlers}
              onToggleCollapse={handleToggleCollapse}
              onContentChange={handleContentChange}
              onAction={handleAction}
              onBlockContextMenu={handleBlockContextMenu}
            />
            <BlockContextMenu
              state={contextMenuState}
              onClose={handleContextMenuClose}
              onAction={handleContextAction}
            />
          </div>
          <SlashCommandMenu onSelect={handleSlashSelect} />
          <InlineToolbar onContentChange={handleContentChange} />
          <MathEditPopup onContentChange={handleContentChange} />
        </HeadingNumberingProvider>
      </EditorSettingsProvider>
    </SlashMenuProvider>
  )
}
