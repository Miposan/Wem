import { useEffect, useRef, useState, useCallback } from 'react'
import { getDocument, updateBlock } from '@/api/client'
import type { BlockNode } from '@/types/api'
import { WemEditor } from '@/components/editor'
import { EmojiPicker } from '@/components/editor/components/EmojiPicker'
import { EditorTocContent } from '@/components/editor/components/EditorToc'
import { EditorDock, type DockItemDef, type DockLayout } from '@/components/editor/dock/EditorDock'
import { Breadcrumb, extractTocItems, type TocItem } from '@/components/layout'
import { useTabStore } from '@/stores/tabStore'
import { useSettingsStore } from '@/stores/settingsStore'
import { Menu } from '@base-ui/react/menu'
import { ListOrdered, WrapText, MoreHorizontal, List } from 'lucide-react'
import '@/components/editor/editor.css'

interface Props {
  documentId: string | null
  onNavigate?: (id: string, title: string, icon: string) => void
}

// ─── 文档加载状态 ───
type DocData =
  | { status: 'idle' }
  | { status: 'loaded'; docId: string; title: string; icon: string | undefined; tree: BlockNode[] }
  | { status: 'error'; docId: string; error: unknown }

// ─── Dock 持久化 ───

const DOCK_LAYOUT_KEY = 'wem-dock-layout'

function loadDockLayout(): DockLayout {
  try {
    const saved = localStorage.getItem(DOCK_LAYOUT_KEY)
    if (saved) return JSON.parse(saved)
  } catch { /* ignore */ }
  return { left: [], right: ['toc'] }
}

// ─── Component ───

export default function EditorPage({ documentId, onNavigate }: Props) {
  const [doc, setDoc] = useState<DocData>({ status: 'idle' })
  const settings = useSettingsStore(s => s.settings)
  const updateEditor = useSettingsStore(s => s.updateEditor)
  const { headingNumbering, codeBlockWrap } = settings.editor
  const updateTab = useTabStore(s => s.updateTab)
  const tocTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)

  const [tocItems, setTocItems] = useState<TocItem[]>([])
  const [activeHeadingId, setActiveHeadingId] = useState<string | undefined>()
  const [dockLayout, setDockLayout] = useState<DockLayout>(loadDockLayout)

  // 持久化 dock 布局
  useEffect(() => {
    localStorage.setItem(DOCK_LAYOUT_KEY, JSON.stringify(dockLayout))
  }, [dockLayout])

  const handleTitleBlur = useCallback(
    (e: React.FocusEvent<HTMLHeadingElement>) => {
      const newTitle = e.currentTarget.textContent || ''
      if (documentId) {
        setDoc((prev) => prev.status === 'loaded' ? { ...prev, title: newTitle } : prev)
        updateBlock(documentId, {
          content: newTitle,
        }).catch((err) => console.error('标题保存失败:', err))
        updateTab(documentId, { title: newTitle })
        window.dispatchEvent(new CustomEvent('wem:doc-title-change', { detail: { id: documentId, title: newTitle } }))
      }
    },
    [documentId, updateTab],
  )

  /** Emoji 图标变更 */
  const handleIconChange = useCallback(
    (newIcon: string | undefined) => {
      setDoc((prev) =>
        prev.status === 'loaded' ? { ...prev, icon: newIcon } : prev,
      )
      if (documentId) {
        updateBlock(documentId, {
          properties: { ...(newIcon ? { icon: newIcon } : {}) },
          properties_mode: 'merge',
        }).catch((err) => console.error('图标保存失败:', err))
        updateTab(documentId, { icon: newIcon || '📄' })
      }
    },
    [documentId, updateTab],
  )

  /** 编辑器树变更 → 防抖更新 TOC */
  const handleTreeChange = useCallback((tree: BlockNode[]) => {
    if (tocTimerRef.current) clearTimeout(tocTimerRef.current)
    tocTimerRef.current = setTimeout(() => {
      setTocItems(extractTocItems(tree))
    }, 200)
  }, [])

  // 滚动时追踪当前可见标题
  useEffect(() => {
    if (tocItems.length === 0) return
    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (entry.isIntersecting && entry.intersectionRatio >= 0.5) {
            const id = (entry.target as HTMLElement).dataset.blockId
            if (id) setActiveHeadingId(id)
          }
        }
      },
      { rootMargin: '-10% 0px -80% 0px', threshold: 0.5 },
    )
    const raf = requestAnimationFrame(() => {
      document.querySelectorAll('[data-block-type="heading"]').forEach((el) => {
        observer.observe(el)
      })
    })
    return () => {
      cancelAnimationFrame(raf)
      observer.disconnect()
    }
  }, [tocItems])

  const handleTocHeadingClick = useCallback((blockId: string) => {
    const el = document.querySelector(`[data-block-id="${blockId}"]`)
    if (el) el.scrollIntoView({ behavior: 'smooth', block: 'center' })
  }, [])

  // 清理 TOC 定时器
  useEffect(() => {
    return () => {
      if (tocTimerRef.current) clearTimeout(tocTimerRef.current)
    }
  }, [])

  // 加载文档
  useEffect(() => {
    if (!documentId) return
    let cancelled = false
    getDocument(documentId)
      .then((res) => {
        if (cancelled) return
        const blocks = res.blocks
        const title = res.document.content || ''
        const icon = res.document.properties?.icon as string | undefined
        setDoc({ status: 'loaded', docId: documentId, title, icon, tree: blocks })
        setTocItems(extractTocItems(blocks))
      })
      .catch((err) => {
        if (!cancelled) setDoc({ status: 'error', docId: documentId, error: err })
      })
    return () => { cancelled = true }
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [documentId])

  // Dock items
  const dockItems: DockItemDef[] = [
    {
      id: 'toc',
      icon: List,
      title: '大纲',
      renderContent: () => (
        <EditorTocContent
          items={tocItems}
          activeHeadingId={activeHeadingId}
          onHeadingClick={handleTocHeadingClick}
        />
      ),
    },
  ]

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

  if (doc.status === 'error') {
    return (
      <div className="flex-1 flex items-center justify-center text-muted-foreground">
        <p>加载失败</p>
      </div>
    )
  }

  if (doc.status !== 'loaded' || doc.docId !== documentId) {
    return (
      <div className="flex-1 flex items-center justify-center text-muted-foreground">
        <p>加载中…</p>
      </div>
    )
  }

  const { title, icon, tree } = doc

  return (
    <div className="flex-1 min-h-0 flex flex-col overflow-hidden bg-background">
      {onNavigate && documentId && (
        <Breadcrumb
          documentId={documentId}
          onNavigate={onNavigate}
          currentTitle={title}
          actions={
            <Menu.Root>
              <Menu.Trigger className="wem-breadcrumb-action-btn" title="文档设置">
                <MoreHorizontal className="h-4 w-4" />
              </Menu.Trigger>
              <Menu.Portal>
                <Menu.Positioner className="z-50" align="end" sideOffset={4}>
                  <Menu.Popup className="wem-doc-menu">
                    <Menu.CheckboxItem
                      className="wem-doc-menu-item"
                      checked={headingNumbering}
                      onCheckedChange={(v: boolean) => updateEditor('headingNumbering', v)}
                    >
                      <ListOrdered className="h-4 w-4" />
                      标题编号
                    </Menu.CheckboxItem>
                    <Menu.CheckboxItem
                      className="wem-doc-menu-item"
                      checked={codeBlockWrap}
                      onCheckedChange={(v: boolean) => updateEditor('codeBlockWrap', v)}
                    >
                      <WrapText className="h-4 w-4" />
                      代码块换行
                    </Menu.CheckboxItem>
                  </Menu.Popup>
                </Menu.Positioner>
              </Menu.Portal>
            </Menu.Root>
          }
        />
      )}

      <EditorDock
        key={documentId}
        items={dockItems}
        layout={dockLayout}
        onLayoutChange={setDockLayout}
      >
        <main className="flex-1 min-h-0 overflow-y-auto min-w-0">
          <div className="max-w-3xl mx-auto px-8 py-12">
            <div className="mb-4 relative">
              <EmojiPicker value={icon} onChange={handleIconChange}>
                {({ onClick, ref }) => (
                  <div
                    ref={ref}
                    onClick={onClick}
                    className="w-16 h-16 flex items-center justify-center text-4xl rounded-lg hover:bg-accent/50 transition-colors cursor-pointer"
                    title="点击更换图标"
                  >
                    {icon || '📄'}
                  </div>
                )}
              </EmojiPicker>
            </div>

            <h1
              className="text-3xl font-bold mb-8 outline-none"
              contentEditable
              suppressContentEditableWarning
              onBlur={handleTitleBlur}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault()
                  const editor = (e.currentTarget as HTMLElement).closest('.flex-1.flex.flex-col')
                  const firstBlock = editor?.querySelector('[data-block-id] [contenteditable]') as HTMLElement | null
                  firstBlock?.focus()
                }
              }}
            >
              {title}
            </h1>

            <WemEditor
              blocks={tree}
              documentId={documentId!}
              placeholder="输入内容，或输入 / 插入块…"
              onTreeChange={handleTreeChange}
              headingNumbering={headingNumbering}
              codeBlockWrap={codeBlockWrap}
            />
          </div>
        </main>
      </EditorDock>
    </div>
  )
}
