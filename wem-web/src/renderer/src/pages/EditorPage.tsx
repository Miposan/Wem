/**
 * EditorPage — 文档编辑页
 *
 * 当前阶段：文档标题/图标走 index LoroDoc（indexModel，CRDT 同步）；
 * 正文区占位 —— 老的 WemEditor（contenteditable + 老 BlockNode + SSE）是老架构
 * 产物，将按 v1 蓝图重写为基于 Loro CRDT 的自建块编辑器（独立大任务）。
 *
 * 文档元数据（标题）编辑实时多端同步；正文编辑器升级期间显示占位。
 */

import { useEffect, useState, useCallback } from 'react'
import { readAllDocuments, renameDocument, ensureIndex, subscribeIndex } from '@/lib/loro/indexModel'
import { useTabStore } from '@/stores/tabStore'
import type { DocumentView } from '@/types/knowledge'

interface Props {
  documentId: string | null
  /** 预留：编辑器重写后用于面包屑导航 */
  onNavigate?: (id: string, title: string, icon: string) => void
}

export default function EditorPage({ documentId }: Props) {
  const [doc, setDoc] = useState<DocumentView | null>(null)
  const updateTab = useTabStore((s) => s.updateTab)

  // 跟随 index 副本：documentId 变化或 CRDT 变化时刷新当前文档视图
  useEffect(() => {
    if (!documentId) {
      setDoc(null)
      return
    }
    let off: (() => void) | undefined
    let cancelled = false
    const refresh = () => {
      const d = readAllDocuments().find((x) => x.docId === documentId) ?? null
      if (!cancelled) setDoc(d)
    }
    ensureIndex()
      .then(() => {
        if (cancelled) return
        refresh()
        off = subscribeIndex(refresh)
      })
      .catch((e) => console.error('[editor] ensureIndex 失败', e))
    return () => {
      cancelled = true
      off?.()
    }
  }, [documentId])

  const handleTitleBlur = useCallback(
    (e: React.FocusEvent<HTMLHeadingElement>) => {
      const newTitle = e.currentTarget.textContent ?? ''
      if (documentId && doc && newTitle !== doc.title) {
        renameDocument(documentId, newTitle).catch((err) => console.error('标题保存失败:', err))
        updateTab(documentId, { title: newTitle })
      }
    },
    [documentId, doc, updateTab],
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

  if (!doc) {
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
          <div className="rounded-lg border border-dashed border-border p-12 text-center text-muted-foreground">
            <p className="text-sm">🛠 块编辑器升级中（Loro CRDT 重写）</p>
            <p className="text-xs mt-2 opacity-80">
              文档树已支持创建 / 删除 / 重命名 + 多端实时同步；正文编辑器即将重写
            </p>
          </div>
        </div>
      </main>
    </div>
  )
}
