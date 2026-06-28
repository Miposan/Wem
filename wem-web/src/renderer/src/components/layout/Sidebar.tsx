/**
 * Sidebar — 文档树（知识库导航）
 *
 * 后端权威架构：薄客户端，调 api/knowledge（wsClient.rpc documents.*）CRUD。
 * 订阅 wsClient.onNotification('document.*') 实时刷新（变更广播后）。
 */
import { useEffect, useState, useCallback, useRef, memo } from 'react'
import { ChevronRight, Plus, X } from 'lucide-react'
import * as knowledgeApi from '@/api/knowledge'
import { wsClient } from '@/api/ws'
import { useTabStore } from '@/stores/tabStore'
import type { Document } from '@/types/knowledge'

interface DocTreeNode {
  doc: Document
  children: DocTreeNode[]
}

function buildTree(docs: Document[]): DocTreeNode[] {
  const byId = new Map<string, DocTreeNode>()
  for (const d of docs) byId.set(d.doc_id, { doc: d, children: [] })
  const roots: DocTreeNode[] = []
  for (const node of byId.values()) {
    const p = node.doc.parent_doc_id
    if (p && byId.has(p)) byId.get(p)!.children.push(node)
    else roots.push(node)
  }
  return roots
}

const collectIds = (t: DocTreeNode[]): string[] =>
  t.flatMap((n) => [n.doc.doc_id, ...collectIds(n.children)])

interface SidebarProps {
  activeId: string | null
  onActiveChange: (id: string | null) => void
}

const DocItem = memo(function DocItem({
  node, depth, activeId, expandedIds, onOpen, onToggle, onCreateChild, onDelete,
}: {
  node: DocTreeNode
  depth: number
  activeId: string | null
  expandedIds: Set<string>
  onOpen: (doc: Document) => void
  onToggle: (id: string) => void
  onCreateChild: (pid: string) => void
  onDelete: (id: string) => void
}) {
  const isActive = activeId === node.doc.doc_id
  const isExpanded = expandedIds.has(node.doc.doc_id)
  const title = node.doc.title || '无标题'
  const icon = node.doc.icon || '📄'
  return (
    <div>
      <div
        className={`group flex items-center rounded-md text-sm transition-colors ${
          isActive ? 'bg-accent/60 text-foreground' : 'hover:bg-accent/30 text-foreground'
        }`}
        style={{ paddingLeft: `${depth * 16 + 8}px`, paddingRight: '4px' }}
      >
        <button
          onClick={(e) => { e.stopPropagation(); onToggle(node.doc.doc_id) }}
          className="shrink-0 w-5 h-7 flex items-center justify-center text-muted-foreground hover:text-foreground transition-colors cursor-pointer"
        >
          <ChevronRight className={`h-3 w-3 transition-transform ${isExpanded ? 'rotate-90' : ''}`} />
        </button>
        <span className="shrink-0 text-sm mr-1.5">{icon}</span>
        <button onClick={() => onOpen(node.doc)} className="flex-1 text-left py-1.5 truncate cursor-pointer" title={title}>
          {title}
        </button>
        <div className="shrink-0 flex items-center gap-0.5 opacity-0 group-hover:opacity-100 transition-opacity">
          <button
            onClick={(e) => { e.stopPropagation(); onCreateChild(node.doc.doc_id) }}
            className="w-5 h-5 flex items-center justify-center text-muted-foreground hover:text-foreground rounded hover:bg-accent/80 transition-colors cursor-pointer"
            title="添加子文档"
          >
            <Plus className="h-3 w-3" />
          </button>
          <button
            onClick={(e) => { e.stopPropagation(); onDelete(node.doc.doc_id) }}
            className="w-5 h-5 flex items-center justify-center text-muted-foreground hover:text-red-500 rounded hover:bg-accent/80 transition-colors cursor-pointer"
            title="删除文档"
          >
            <X className="h-3 w-3" />
          </button>
        </div>
      </div>
      {isExpanded && node.children.length > 0 && (
        <div>
          {node.children.map((c) => (
            <DocItem
              key={c.doc.doc_id}
              node={c}
              depth={depth + 1}
              activeId={activeId}
              expandedIds={expandedIds}
              onOpen={onOpen}
              onToggle={onToggle}
              onCreateChild={onCreateChild}
              onDelete={onDelete}
            />
          ))}
        </div>
      )}
    </div>
  )
})

export function Sidebar({ activeId, onActiveChange }: SidebarProps) {
  const [tree, setTree] = useState<DocTreeNode[]>([])
  const [ready, setReady] = useState(false)
  const [expandedIds, setExpandedIds] = useState<Set<string>>(new Set())
  const openTab = useTabStore((s) => s.openTab)
  const treeRef = useRef(tree)
  treeRef.current = tree

  const refresh = useCallback(async () => {
    try {
      const docs = await knowledgeApi.listDocuments()
      setTree(buildTree(docs))
    } catch (e) {
      console.error('[sidebar] list 失败', e)
    }
  }, [])

  useEffect(() => {
    let cancelled = false
    let offDocCreated: (() => void) | undefined
    let offDocUpdated: (() => void) | undefined
    let offDocDeleted: (() => void) | undefined

    wsClient.connect().then(async () => {
      if (cancelled) return
      await refresh()
      if (cancelled) return
      setReady(true)
      // 订阅变更广播（多端实时）
      offDocCreated = wsClient.onNotification('document.created', () => refresh())
      offDocUpdated = wsClient.onNotification('document.updated', () => refresh())
      offDocDeleted = wsClient.onNotification('document.deleted', () => refresh())
    })
    return () => {
      cancelled = true
      offDocCreated?.()
      offDocUpdated?.()
      offDocDeleted?.()
    }
  }, [refresh])

  const handleToggle = useCallback((id: string) => {
    setExpandedIds((prev) => {
      const n = new Set(prev)
      if (n.has(id)) n.delete(id)
      else n.add(id)
      return n
    })
  }, [])

  const handleOpen = useCallback(
    (doc: Document) => {
      openTab({ id: doc.doc_id, title: doc.title || '无标题', icon: doc.icon || '📄', type: 'document' })
      onActiveChange(doc.doc_id)
    },
    [openTab, onActiveChange],
  )

  const handleCreateRoot = useCallback(async () => {
    const doc = await knowledgeApi.createDocument({
      doc_id: crypto.randomUUID(),
      title: '无标题文档',
    })
    await refresh()
    handleOpen(doc)
  }, [refresh, handleOpen])

  const handleCreateChild = useCallback(
    async (parentId: string) => {
      const doc = await knowledgeApi.createDocument({
        doc_id: crypto.randomUUID(),
        title: '无标题文档',
        parent: parentId,
      })
      setExpandedIds((prev) => new Set(prev).add(parentId))
      await refresh()
      handleOpen(doc)
    },
    [refresh, handleOpen],
  )

  const handleDelete = useCallback(
    async (id: string) => {
      try {
        await knowledgeApi.deleteDocument(id)
        await refresh()
        if (activeId === id) {
          const remaining = collectIds(treeRef.current).filter((i) => i !== id)
          onActiveChange(remaining.length > 0 ? remaining[0] : null)
        }
      } catch (e) {
        console.error('删除失败', e)
      }
    },
    [activeId, onActiveChange, refresh],
  )

  return (
    <div className="flex flex-col h-full">
      <div className="flex items-center justify-between px-3 h-8 shrink-0">
        <span className="text-xs font-medium text-muted-foreground">文档</span>
        <button
          onClick={handleCreateRoot}
          className="w-5 h-5 flex items-center justify-center rounded hover:bg-accent text-muted-foreground hover:text-foreground transition-colors cursor-pointer text-sm"
          title="新建文档"
        >
          <Plus className="h-3.5 w-3.5" />
        </button>
      </div>
      <nav className="flex-1 overflow-y-auto p-2 space-y-0.5">
        {!ready && <p className="text-sm text-muted-foreground px-2">加载中…</p>}
        {ready && tree.length === 0 && (
          <div className="px-2 py-4 text-center">
            <p className="text-sm text-muted-foreground mb-2">暂无文档</p>
            <button onClick={handleCreateRoot} className="text-sm text-primary hover:underline cursor-pointer">
              创建第一个文档
            </button>
          </div>
        )}
        {tree.map((node) => (
          <DocItem
            key={node.doc.doc_id}
            node={node}
            depth={0}
            activeId={activeId}
            expandedIds={expandedIds}
            onOpen={handleOpen}
            onToggle={handleToggle}
            onCreateChild={handleCreateChild}
            onDelete={handleDelete}
          />
        ))}
      </nav>
    </div>
  )
}
