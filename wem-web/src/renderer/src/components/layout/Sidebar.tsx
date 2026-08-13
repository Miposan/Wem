/**
 * Sidebar — 文档树（知识库导航）
 *
 * 功能：
 *   - 顶部搜索框（前端过滤，按标题匹配）
 *   - 文档树（展开/折叠/打开/删除/添加子文档）
 *   - 双击标题 → 内联重命名
 *   - 订阅 document.* 广播实时刷新
 *
 * 无独立标题栏（SidebarSlot 已提供 panel 标题），顶部直接是搜索 + 操作区。
 */
import { useEffect, useState, useCallback, useRef, memo } from 'react'
import { ChevronRight, Plus, X, Search, FileText } from 'lucide-react'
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

/** 递归过滤：标题匹配的节点 + 其祖先链（保持树结构） */
function filterTree(nodes: DocTreeNode[], query: string): DocTreeNode[] {
  if (!query) return nodes
  const q = query.toLowerCase()
  const filterNode = (node: DocTreeNode): DocTreeNode | null => {
    const titleMatch = node.doc.title.toLowerCase().includes(q)
    const filteredChildren = node.children
      .map(filterNode)
      .filter((n): n is DocTreeNode => n !== null)
    if (titleMatch || filteredChildren.length > 0) {
      return { doc: node.doc, children: filteredChildren }
    }
    return null
  }
  return nodes.map(filterNode).filter((n): n is DocTreeNode => n !== null)
}

/** 收集树中所有 doc id（用于删除后选择下一个） */
function collectIds(t: DocTreeNode[]): string[] {
  return t.flatMap((n) => [n.doc.doc_id, ...collectIds(n.children)])
}

interface SidebarProps {
  activeId: string | null
  onActiveChange: (id: string | null) => void
}

// ─── 单个文档项 ───

const DocItem = memo(function DocItem({
  node, depth, activeId, expandedIds, searchQuery,
  onOpen, onToggle, onCreateChild, onDelete, onRename,
}: {
  node: DocTreeNode
  depth: number
  activeId: string | null
  expandedIds: Set<string>
  searchQuery: string
  onOpen: (doc: Document) => void
  onToggle: (id: string) => void
  onCreateChild: (pid: string) => void
  onDelete: (id: string) => void
  onRename: (id: string, title: string) => void
}) {
  const isActive = activeId === node.doc.doc_id
  // 搜索时自动展开所有匹配的节点
  const isExpanded = searchQuery ? true : expandedIds.has(node.doc.doc_id)
  const title = node.doc.title || '无标题'
  const icon = node.doc.icon || '📄'
  const [editing, setEditing] = useState(false)
  const inputRef = useRef<HTMLInputElement>(null)

  // 高亮匹配文字
  const renderTitle = () => {
    if (!searchQuery) return title
    const q = searchQuery.toLowerCase()
    const idx = title.toLowerCase().indexOf(q)
    if (idx < 0) return title
    return (
      <>
        {title.slice(0, idx)}
        <mark className="bg-primary/20 text-foreground rounded px-0.5">{title.slice(idx, idx + searchQuery.length)}</mark>
        {title.slice(idx + searchQuery.length)}
      </>
    )
  }

  const commitRename = () => {
    const newTitle = inputRef.current?.value.trim() ?? ''
    if (newTitle && newTitle !== title) {
      onRename(node.doc.doc_id, newTitle)
    }
    setEditing(false)
  }

  return (
    <div>
      <div
        className={`group flex items-center rounded-md text-sm transition-colors ${
          isActive ? 'bg-accent/60 text-foreground' : 'hover:bg-accent/30 text-foreground'
        }`}
        style={{ paddingLeft: `${depth * 12 + 2}px`, paddingRight: '4px' }}
      >
        {/* 展开/折叠（无子文档时不占位） */}
        <button
          onClick={(e) => { e.stopPropagation(); onToggle(node.doc.doc_id) }}
          className={`shrink-0 w-4 h-6 flex items-center justify-center text-muted-foreground hover:text-foreground transition-colors cursor-pointer ${
            node.children.length === 0 && !searchQuery ? 'invisible' : ''
          }`}
        >
          <ChevronRight className={`h-3 w-3 transition-transform ${isExpanded ? 'rotate-90' : ''}`} />
        </button>

        {/* 图标 */}
        <span className="shrink-0 text-sm mr-1 select-none">{icon}</span>

        {/* 标题 / 编辑框 */}
        {editing ? (
          <input
            ref={inputRef}
            defaultValue={title}
            autoFocus
            onBlur={commitRename}
            onKeyDown={(e) => {
              if (e.key === 'Enter') { e.preventDefault(); commitRename() }
              if (e.key === 'Escape') { e.preventDefault(); setEditing(false) }
            }}
            onClick={(e) => e.stopPropagation()}
            className="flex-1 bg-transparent outline-none text-sm py-1.5 border-b border-primary/50"
          />
        ) : (
          <button
            onClick={() => onOpen(node.doc)}
            onDoubleClick={() => setEditing(true)}
            className="flex-1 text-left py-1.5 truncate cursor-pointer"
            title={`${title}（双击重命名）`}
          >
            {renderTitle()}
          </button>
        )}

        {/* hover 操作 */}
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
            className="w-5 h-5 flex items-center justify-center text-muted-foreground hover:text-destructive rounded hover:bg-accent/80 transition-colors cursor-pointer"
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
              searchQuery={searchQuery}
              onOpen={onOpen}
              onToggle={onToggle}
              onCreateChild={onCreateChild}
              onDelete={onDelete}
              onRename={onRename}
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
  const [searchQuery, setSearchQuery] = useState('')
  const openTab = useTabStore((s) => s.openTab)
  const updateTab = useTabStore((s) => s.updateTab)
  const treeRef = useRef(tree)
  useEffect(() => { treeRef.current = tree }, [tree])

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

  const handleRename = useCallback(
    async (id: string, title: string) => {
      try {
        await knowledgeApi.renameDocument(id, title)
        updateTab(id, { title })
        await refresh()
      } catch (e) {
        console.error('重命名失败', e)
      }
    },
    [updateTab, refresh],
  )

  // 搜索过滤
  const filteredTree = searchQuery ? filterTree(tree, searchQuery) : tree

  return (
    <div className="flex flex-col h-full">
      {/* 搜索 + 新建 */}
      <div className="shrink-0 flex items-center gap-1.5 px-2 py-1.5">
        <div className="relative flex-1">
          <Search className="absolute left-2 top-1/2 -translate-y-1/2 h-3 w-3 text-muted-foreground pointer-events-none" />
          <input
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            placeholder="搜索文档…"
            className="w-full text-sm bg-muted/40 rounded-md pl-7 pr-2 py-1.5 outline-none placeholder:text-muted-foreground/60 focus:bg-muted/60 transition-colors"
          />
          {searchQuery && (
            <button
              onClick={() => setSearchQuery('')}
              className="absolute right-1 top-1/2 -translate-y-1/2 w-5 h-5 flex items-center justify-center text-muted-foreground hover:text-foreground rounded cursor-pointer"
            >
              <X className="h-3 w-3" />
            </button>
          )}
        </div>
        <button
          onClick={handleCreateRoot}
          className="shrink-0 w-7 h-7 flex items-center justify-center rounded-md text-muted-foreground hover:bg-accent hover:text-foreground transition-colors cursor-pointer"
          title="新建文档"
        >
          <Plus className="h-4 w-4" />
        </button>
      </div>

      {/* 文档树 */}
      <nav className="flex-1 overflow-y-auto overflow-x-hidden px-1 pb-2">
        {!ready && <p className="text-sm text-muted-foreground px-2 py-2">加载中…</p>}
        {ready && tree.length === 0 && (
          <div className="px-2 py-8 text-center">
            <FileText className="h-8 w-8 text-muted-foreground/40 mx-auto mb-2" />
            <p className="text-sm text-muted-foreground mb-3">暂无文档</p>
            <button
              onClick={handleCreateRoot}
              className="text-sm text-primary hover:underline cursor-pointer"
            >
              创建第一个文档
            </button>
          </div>
        )}
        {ready && tree.length > 0 && filteredTree.length === 0 && (
          <p className="text-sm text-muted-foreground px-2 py-4 text-center">
            未找到匹配「{searchQuery}」的文档
          </p>
        )}
        {filteredTree.map((node) => (
          <DocItem
            key={node.doc.doc_id}
            node={node}
            depth={0}
            activeId={activeId}
            expandedIds={expandedIds}
            searchQuery={searchQuery}
            onOpen={handleOpen}
            onToggle={handleToggle}
            onCreateChild={handleCreateChild}
            onDelete={handleDelete}
            onRename={handleRename}
          />
        ))}
      </nav>
    </div>
  )
}
