/**
 * EditorPage — 文档编辑页
 *
 * 只负责文档元信息（icon / title）的加载与编辑；正文块树由 WemEditor 自持
 * （listBlocks + buildBlockTree 组装，订阅 block.* 广播多端同步）。
 */
import { useEffect, useState, useCallback } from 'react'
import * as knowledgeApi from '@/api/knowledge'
import { wsClient } from '@/api/ws'
import { useTabStore } from '@/stores/tabStore'
import { useSettingsStore } from '@/stores/settingsStore'
import { WemEditor } from '@/components/editor'
import type { Document } from '@/types/knowledge'

interface Props {
  documentId: string | null
  onNavigate?: (id: string, title: string, icon: string) => void
}

export default function EditorPage({ documentId }: Props) {
  const [doc, setDoc] = useState<Document | null>(null)
  // 记录上次加载的 documentId：切换文档时在渲染期清空旧数据（官方模式，无级联渲染）
  const [loadedDocId, setLoadedDocId] = useState(documentId)
  if (loadedDocId !== documentId) {
    setLoadedDocId(documentId)
    setDoc(null)
  }
  const updateTab = useTabStore((s) => s.updateTab)
  const settings = useSettingsStore((s) => s.settings)

  useEffect(() => {
    if (!documentId) return
    let cancelled = false
    wsClient
      .connect()
      .then(async () => {
        if (cancelled) return
        try {
          const d = await knowledgeApi.getDocument(documentId)
          if (!cancelled) setDoc(d)
        } catch (e) {
          console.error('[editor] 加载文档失败', e)
        }
      })
    // 文档元信息变更（如多端改标题）→ 刷新
    const off = wsClient.onNotification('document.updated', () => {
      knowledgeApi
        .getDocument(documentId)
        .then((d) => {
          if (!cancelled && d) setDoc(d)
        })
        .catch(() => {})
    })
    return () => {
      cancelled = true
      off()
    }
  }, [documentId])

  const handleTitleBlur = useCallback(
    (e: React.FocusEvent<HTMLHeadingElement>) => {
      const newTitle = e.currentTarget.textContent ?? ''
      if (documentId && doc && newTitle !== doc.title) {
        knowledgeApi
          .renameDocument(documentId, newTitle)
          .then(() => updateTab(documentId, { title: newTitle }))
          .catch((e) => console.error('标题保存失败:', e))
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

          <WemEditor
            documentId={documentId}
            placeholder="输入内容，或输入 / 插入块…"
            headingNumbering={settings.editor.headingNumbering}
            codeBlockWrap={settings.editor.codeBlockWrap}
          />
        </div>
      </main>
    </div>
  )
}
