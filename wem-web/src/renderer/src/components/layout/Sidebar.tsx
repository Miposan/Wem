/**
 * Sidebar — 文档树（知识库导航）
 *
 * 数据源：index LoroDoc 副本（CRDT，本地全量 + 实时多端同步）。
 * 不再走老 REST/RPC：读取 readAllDocuments（本地副本），CRUD 走 indexModel
 * （操作 LoroTree + flush 推同步）。doc.subscribe 自动刷新（本地/远程编辑都触发）。
 */

import { useEffect, useState, useCallback, useRef, memo } from 'react'
import { ChevronRight, Plus, X } from 'lucide-react'
import {
  readAllDocuments,
  createDocument,
  deleteDocument,
  ensureIndex,
  subscribeIndex,
} from '@/lib/loro/indexModel'
import { useTabStore } from '@/stores/tabStore'
import type { DocumentView } from '@/types/knowledge'

// ─── 树形文档节点（客户端组装自扁平 DocumentView）───

interface DocTreeNode {
  doc: DocumentView
  children: DocTreeNode[]
}

/** 扁平 DocumentView[]（含 parentDocId）→ 层级树 */
function buildTree(docs: DocumentView[]): DocTreeNode[] {
  const byId = new Map<string, DocTreeNode>()
  for (const d of docs) byId.set(d.docId, { doc: d, children: [] })
  const roots: DocTreeNode[] = []
  for (const node of byId.values()) {
    const parent = node.doc.parentDocId
    if (parent && byId.has(parent)) byId.get(parent)!.children.push(node)
    else roots.push(node)
  }
  return roots
}

function collectIds(tree: DocTreeNode[]): string[] {
  return tree.flatMap((n) => [n.doc.docId, ...collectIds(n.children)])
}

// ─── Props ───

interface SidebarProps {
  activeId: string | null
  onActiveChange: (id: string | null) => void
}

// ─── 文档项（递归）───

const DocItem = memo(function DocItem({
  node,
  depth,
  activeId,
  expandedIds,
  onOpenDoc,
  onToggle,
  onCreateChild,
  onDelete,
}: {
  node: DocTreeNode
  depth: number
  activeId: string | null
  expandedIds: Set<string>
  onOpenDoc: (doc: DocumentView) => void
  onToggle: (id: string) => void
  onCreateChild: (parentId: string) => void
  onDelete: (id: string) => void
}) {
  const isActive = activeId === node.doc.docId
  const isExpanded = expandedIds.has(node.doc.docId)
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
          onClick={(e) => {
            e.stopPropagation()
            onToggle(node.doc.docId)
          }}
          className="shrink-0 w-5 h-7 flex items-center justify-center text-muted-foreground hover:text-foreground transition-colors cursor-pointer"
        >
          <ChevronRight className={`h-3 w-3 transition-transform ${isExpanded ? 'rotate-90' : ''}`} />
        </button>
        <span className="shrink-0 text-sm mr-1.5">{icon}</span>
        <button
          onClick={() => onOpenDoc(node.doc)}
          className="flex-1 text-left py-1.5 truncate cursor-pointer"
          title={title}
        >
          {title}
        </button>
        <div className="shrink-0 flex items-center gap-0.5 opacity-0 group-hover:opacity-100 transition-opacity">
          <button
            onClick={(e) => {
              e.stopPropagation()
              onCreateChild(node.doc.docId)
            }}
            className="w-5 h-5 flex items-center justify-center text-muted-foreground hover:text-foreground rounded hover:bg-accent/80 transition-colors cursor-pointer"
            title="添加子文档"
          >
            <Plus className="h-3 w-3" />
          </button>
          <button
            onClick={(e) => {
              e.stopPropagation()
              onDelete(node.doc.docId)
            }}
            className="w-5 h-5 flex items-center justify-center text-muted-foreground hover:text-red-500 rounded hover:bg-accent/80 transition-colors cursor-pointer"
            title="删除文档"
          >
            <X className="h-3 w-3" />
          </button>
        </div>
      </div>
      {isExpanded && node.children.length > 0 && (
        <div>
          {node.children.map((child) => (
            <DocItem
              key={child.doc.docId}
              node={child}
              depth={depth + 1}
              activeId={activeId}
              expandedIds={expandedIds}
              onOpenDoc={onOpenDoc}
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

// ─── 主组件 ───

export function Sidebar({ activeId, onActiveChange }: SidebarProps) {
  const [tree, setTree] = useState<DocTreeNode[]>([])
  const [ready, setReady] = useState(false)
  const [expandedIds, setExpandedIds] = useState<Set<string>>(new Set())
  const openTab = useTabStore((s) => s.openTab)
  const treeRef = useRef(tree)
  treeRef.current = tree

  // mount：ensureIndex（拉 snapshot + 连 WS）+ 订阅 CRDT 变化刷新
  useEffect(() => {
    let off: (() => void) | undefined
    let cancelled = false
    const refresh = () => setTree(buildTree(readAllDocuments()))
    ensureIndex()
      .then(() => {
        if (cancelled) return
        setReady(true)
        refresh()
        off = subscribeIndex(refresh)
      })
      .catch((e) => console.error('[sidebar] ensureIndex 失败', e))
    return () => {
      cancelled = true
      off?.()
    }
  }, [])

  const handleToggle = useCallback((docId: string) => {
    setExpandedIds((prev) => {
      const next = new Set(prev)
      if (next.has(docId)) next.delete(docId)
      else next.add(docId)
      return next
    })
  }, [])

  const handleOpenDoc = useCallback(
    (doc: DocumentView) => {
      openTab({ id: doc.docId, title: doc.title || '无标题', icon: doc.icon || '📄', type: 'document' })
      onActiveChange(doc.docId)
    },
    [openTab, onActiveChange],
  )

  const handleCreateRoot = useCallback(async () => {
    const doc = await createDocument({ title: '无标题文档' })
    handleOpenDoc(doc)
  }, [handleOpenDoc])

  const handleCreateChild = useCallback(
    async (parentId: string) => {
      const doc = await createDocument({ title: '无标题文档', parentDocId: parentId })
      setExpandedIds((prev) => new Set(prev).add(parentId))
      handleOpenDoc(doc)
    },
    [handleOpenDoc],
  )

  const handleDelete = useCallback(
    async (docId: string) => {
      try {
        await deleteDocument(docId)
        // CRDT 订阅会自动刷新 tree；此处仅在删的是当前文档时切换激活
        if (activeId === docId) {
          const remaining = collectIds(treeRef.current).filter((id) => id !== docId)
          onActiveChange(remaining.length > 0 ? remaining[0] : null)
        }
      } catch (err) {
        console.error('删除文档失败:', err)
      }
    },
    [activeId, onActiveChange],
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
            <button
              onClick={handleCreateRoot}
              className="text-sm text-primary hover:underline cursor-pointer"
            >
              创建第一个文档
            </button>
          </div>
        )}
        {tree.map((node) => (
          <DocItem
            key={node.doc.docId}
            node={node}
            depth={0}
            activeId={activeId}
            expandedIds={expandedIds}
            onOpenDoc={handleOpenDoc}
            onToggle={handleToggle}
            onCreateChild={handleCreateChild}
            onDelete={handleDelete}
          />
        ))}
      </nav>
    </div>
  )
}
