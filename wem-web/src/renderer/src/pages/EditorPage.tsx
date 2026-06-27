/**
 * EditorPage — 文档编辑页（薄客户端，调 wsClient.rpc documents.get/rename）。
 * 标题走后端权威；正文区占位（编辑器重写）。
 */
import { useEffect, useState, useCallback } from 'react'
import { wsClient } from '@/api/ws'
import { useTabStore } from '@/stores/tabStore'
import type { Document } from '@/types/knowledge'

interface Props {
  documentId: string | null
  /** 预留：编辑器重写后面包屑导航 */
  onNavigate?: (id: string, title: string, icon: string) => void
}

export default function EditorPage({ documentId }: Props) {
  const [doc, setDoc] = useState<Document | null>(null)
  const updateTab = useTabStore((s) => s.updateTab)

  useEffect(() => {
    if (!documentId) {
      setDoc(null)
      return
    }
    let cancelled = false
    wsClient.connect().then(async () => {
      if (cancelled) return
      try {
        const res = await wsClient.rpc<{ document: Document | null }>('documents.get', {
          id: documentId,
        })
        if (!cancelled) setDoc(res.document)
      } catch (e) {
        console.error('[editor] get 失败', e)
      }
    })
    return () => {
      cancelled = true
    }
  }, [documentId])

  const handleTitleBlur = useCallback(
    async (e: React.FocusEvent<HTMLHeadingElement>) => {
      const newTitle = e.currentTarget.textContent ?? ''
      if (documentId && doc && newTitle !== doc.title) {
        try {
          await wsClient.rpc('documents.rename', { id: documentId, title: newTitle })
          updateTab(documentId, { title: newTitle })
        } catch (e) {
          console.error('标题保存失败:', e)
        }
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
            <p className="text-sm">🛠 块编辑器升级中</p>
            <p className="text-xs mt-2 opacity-80">
              文档树已支持创建 / 删除 / 重命名；正文编辑器即将重写
            </p>
          </div>
        </div>
      </main>
    </div>
  )
}
