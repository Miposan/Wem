/**
 * EditorPage — 文档编辑页（薄客户端）
 *
 * 标题：contentEditable + blur → documents.rename
 * 正文：block 列表（paragraph/heading/code），contentEditable + blur → blocks.update_content
 *       + 新建段落 + 删除 block。订阅 block.* notification 实时刷新。
 *
 * 这是最小可用 block 编辑器（Enter 分裂 / Backspace 合并 / slash 命令 / 拖拽后续）。
 */
import { useEffect, useState, useCallback } from 'react'
import { Plus, X } from 'lucide-react'
import * as knowledgeApi from '@/api/knowledge'
import { wsClient } from '@/api/ws'
import { useTabStore } from '@/stores/tabStore'
import type { Document, Block } from '@/types/knowledge'

interface Props {
  documentId: string | null
  onNavigate?: (id: string, title: string, icon: string) => void
}

export default function EditorPage({ documentId }: Props) {
  const [doc, setDoc] = useState<Document | null>(null)
  const [blocks, setBlocks] = useState<Block[]>([])
  const [ready, setReady] = useState(false)
  const updateTab = useTabStore((s) => s.updateTab)

  useEffect(() => {
    if (!documentId) {
      setDoc(null)
      setBlocks([])
      setReady(false)
      return
    }
    let cancelled = false
    const refreshBlocks = async () => {
      try {
        const blks = await knowledgeApi.listBlocks(documentId)
        if (!cancelled) setBlocks(blks)
      } catch (e) {
        console.error('[editor] blocks.list 失败', e)
      }
    }

    wsClient.connect().then(async () => {
      if (cancelled) return
      try {
        const [d, blks] = await Promise.all([
          knowledgeApi.getDocument(documentId),
          knowledgeApi.listBlocks(documentId),
        ])
        if (cancelled) return
        setDoc(d)
        setBlocks(blks)
        setReady(true)
      } catch (e) {
        console.error('[editor] load 失败', e)
      }
    })

    const offCreated = wsClient.onNotification('block.created', () => refreshBlocks())
    const offUpdated = wsClient.onNotification('block.updated', () => refreshBlocks())
    const offDeleted = wsClient.onNotification('block.deleted', () => refreshBlocks())

    return () => {
      cancelled = true
      offCreated()
      offUpdated()
      offDeleted()
    }
  }, [documentId])

  const handleTitleBlur = useCallback(
    async (e: React.FocusEvent<HTMLHeadingElement>) => {
      const newTitle = e.currentTarget.textContent ?? ''
      if (documentId && doc && newTitle !== doc.title) {
        try {
          await knowledgeApi.renameDocument(documentId, newTitle)
          updateTab(documentId, { title: newTitle })
        } catch (e) {
          console.error('标题保存失败:', e)
        }
      }
    },
    [documentId, doc, updateTab],
  )

  const handleBlockBlur = useCallback(
    async (block: Block, e: React.FocusEvent<HTMLElement>) => {
      const newContent = e.currentTarget.textContent ?? ''
      if (documentId && newContent !== (block.content ?? '')) {
        try {
          await knowledgeApi.updateBlockContent(documentId, block.block_id, newContent)
        } catch (e) {
          console.error('block 保存失败:', e)
        }
      }
    },
    [documentId],
  )

  const handleCreateParagraph = useCallback(async () => {
    if (!documentId) return
    try {
      const block = await knowledgeApi.createBlock({
        doc_id: documentId,
        block_id: crypto.randomUUID(),
        block_type: 'paragraph',
        content: '',
      })
      setBlocks((prev) => [...prev, block])
    } catch (e) {
      console.error('创建 block 失败:', e)
    }
  }, [documentId])

  const handleDeleteBlock = useCallback(
    async (blockId: string) => {
      if (!documentId) return
      try {
        await knowledgeApi.deleteBlock(documentId, blockId)
        setBlocks((prev) => prev.filter((b) => b.block_id !== blockId))
      } catch (e) {
        console.error('删除 block 失败:', e)
      }
    },
    [documentId],
  )

  if (!documentId) {
    return (
      <div className="flex-1 flex items-center justify-center text-muted-foreground">
        <div className="text-center">
          <p className="text-6xl mb-4">📝</p>
          <p className="text-lg">选择或创建一个文档开始编辑</p>
        </div>
      </div>
    )
  }

  if (!ready || !doc) {
    return (
      <div className="flex-1 flex items-center justify-center text-muted-foreground">
        <p>加载中…</p>
      </div>
    )
  }

  return (
    <div className="flex-1 min-h-0 flex flex-col overflow-hidden bg-background">
      <main className="flex-1 min-h-0 overflow-y-auto min-w-0">
        <div className="max-w-3xl mx-auto px-8 py-12">
          <div className="mb-4 text-4xl select-none">{doc.icon || '📄'}</div>
          <h1
            className="text-3xl font-bold mb-8 outline-none focus:bg-accent/30 rounded px-1 -mx-1"
            contentEditable
            suppressContentEditableWarning
            onBlur={handleTitleBlur}
          >
            {doc.title}
          </h1>

          {/* block 列表 */}
          <div className="space-y-1">
            {blocks.map((block) => (
              <BlockItem
                key={block.block_id}
                block={block}
                onBlur={handleBlockBlur}
                onDelete={handleDeleteBlock}
              />
            ))}
          </div>

          {/* 新建段落 */}
          <button
            onClick={handleCreateParagraph}
            className="mt-4 flex items-center gap-1.5 text-sm text-muted-foreground/60 hover:text-foreground transition-colors cursor-pointer"
          >
            <Plus className="h-4 w-4" />
            添加段落
          </button>
        </div>
      </main>
    </div>
  )
}

/** 单个 block 渲染（按 block_type 渲染 + contentEditable 编辑 + 删除） */
function BlockItem({
  block,
  onBlur,
  onDelete,
}: {
  block: Block
  onBlur: (block: Block, e: React.FocusEvent<HTMLElement>) => void
  onDelete: (blockId: string) => void
}) {
  const content = block.content ?? ''
  const editableProps = {
    contentEditable: true,
    suppressContentEditableWarning: true,
    onBlur: (e: React.FocusEvent<HTMLElement>) => onBlur(block, e),
  }

  let element: React.ReactNode
  switch (block.block_type) {
    case 'heading': {
      const level = (block.properties as Record<string, unknown>)?.level ?? 2
      const n = Math.min(Math.max(Number(level), 1), 6)
      const cls = `text-${n === 1 ? '3xl' : n === 2 ? '2xl' : 'xl'} font-bold mb-3 outline-none focus:bg-accent/20 rounded px-1 -mx-1`
      if (n === 1) element = <h1 {...editableProps} className={cls}>{content}</h1>
      else if (n === 2) element = <h2 {...editableProps} className={cls}>{content}</h2>
      else if (n === 3) element = <h3 {...editableProps} className={cls}>{content}</h3>
      else element = <h4 {...editableProps} className={cls}>{content}</h4>
      break
    }
    case 'code_block': {
      const lang = (block.properties as Record<string, unknown>)?.language as string | undefined
      element = (
        <pre {...editableProps} className="bg-muted/40 rounded-lg p-4 text-sm font-mono overflow-x-auto outline-none focus:ring-1 focus:ring-ring">
          <code data-lang={lang}>{content}</code>
        </pre>
      )
      break
    }
    case 'blockquote':
      element = <blockquote {...editableProps} className="border-l-4 border-border pl-4 italic text-muted-foreground outline-none">{content}</blockquote>
      break
    case 'thematic_break':
      element = <hr className="border-border my-4" />
      break
    default: // paragraph
      element = (
        <p {...editableProps} className="text-base leading-relaxed outline-none focus:bg-accent/20 rounded px-1 -mx-1 min-h-[1.5em]">
          {content}
        </p>
      )
  }

  return (
    <div className="group relative">
      {element}
      <button
        onClick={() => onDelete(block.block_id)}
        className="absolute -left-8 top-0 opacity-0 group-hover:opacity-100 transition-opacity w-6 h-6 flex items-center justify-center text-muted-foreground hover:text-red-500 rounded cursor-pointer"
        title="删除 block"
      >
        <X className="h-3.5 w-3.5" />
      </button>
    </div>
  )
}
