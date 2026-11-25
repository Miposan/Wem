/**
 * EditorPage — 文档编辑页
 *
 * 标题在这里改，正文交给 WemEditor。文档的树和标题由 WemEditor 打开之后写进 session，
 * 这里从 session 里读标题，不自己再打开一遍。左右的停靠面板也挂在这一层，读的是同一份。
 */
import { useCallback, useEffect, useState } from 'react'
import * as knowledgeApi from '@/api/knowledge'
import { useEditorDock } from '@/components/editor/dock'
import { EditorDock } from '@/components/editor/dock/EditorDock'
import { WemEditor } from '@/components/editor'
import { useEditorSession } from '@/components/editor/core/session'
import { useSettingsStore } from '@/stores/settingsStore'
import { useTabStore } from '@/stores/tabStore'

interface Props {
  documentId: string | null
}

export default function EditorPage({ documentId }: Props) {
  // 编辑器换文档时先把上一篇的状态清掉，所以「打开了没有」看的是 session 里的文档 ID
  const open = useEditorSession((state) => state.docId === documentId)
  const title = useEditorSession((state) => (state.docId === documentId ? state.title : ''))
  const updateTab = useTabStore((state) => state.updateTab)
  const settings = useSettingsStore((state) => state.settings)
  const dock = useEditorDock()

  // 标题的草稿。编辑器报上来的标题变了，草稿跟着换；没存上的时候也退回它
  const [draft, setDraft] = useState(title)
  const [draftSource, setDraftSource] = useState(title)
  if (draftSource !== title) {
    setDraftSource(title)
    setDraft(title)
  }

  // 标题变了，标签页上的名字跟着改
  useEffect(() => {
    if (documentId && open && title) updateTab(documentId, { title })
  }, [documentId, open, title, updateTab])

  const commitTitle = useCallback(() => {
    if (!documentId) return
    const next = draft.trim()
    // 空的标题和没改的标题都不发
    if (!next || next === title) {
      setDraft(title)
      return
    }
    knowledgeApi.renameDocument(documentId, next).catch((error) => {
      // 存上之后编辑器会同步到新的一版，标题跟着 session 过来；没存上就退回原来的
      console.error('[editor] 标题没有保存', error)
      setDraft(title)
    })
  }, [documentId, draft, title])

  if (!documentId) {
    return (
      <div className="flex-1 flex items-center justify-center text-muted-foreground">
        <p className="text-lg">从左边选一篇文档，或者新建一篇</p>
      </div>
    )
  }

  if (!open) {
    return (
      <div className="flex-1 flex items-center justify-center text-muted-foreground">
        <p>加载中…</p>
      </div>
    )
  }

  return (
    <EditorDock items={dock.items} layout={dock.layout} onLayoutChange={dock.setLayout}>
      <main className="flex-1 min-h-0 overflow-y-auto min-w-0">
        <div className="max-w-3xl mx-auto px-8 py-12">
          <input
            className="text-3xl font-bold mb-8 w-full bg-transparent outline-none placeholder:text-muted-foreground"
            value={draft}
            placeholder="无标题"
            spellCheck={false}
            onChange={(e) => setDraft(e.target.value)}
            onBlur={commitTitle}
            onKeyDown={(e) => {
              if (e.key === 'Enter') e.currentTarget.blur()
            }}
          />
          <WemEditor
            documentId={documentId}
            placeholder="输入内容，或输入 / 插入块…"
            headingNumbering={settings.editor.headingNumbering}
            codeBlockWrap={settings.editor.codeBlockWrap}
          />
        </div>
      </main>
    </EditorDock>
  )
}
