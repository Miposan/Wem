/**
 * Sidebar — 知识库的文档面板
 *
 * 文档按 folder 组成一棵文件夹树。文件夹不是单独的东西，是从每篇文档的 folder 推出来的：
 * 只有装着文档的文件夹才会出现，文档只能放在文件夹里，不能挂在别的文档下面。
 * 顶部按标题过滤。点文档打开它；双击改名，右键可以新建、改名、移动、删除。
 * 列表跟着 document.changed / document.deleted 通知刷新，连着来的通知 300 毫秒内合并成一次。
 */
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { ChevronRight, FileText, Folder, FolderOpen, Plus, Search, X } from 'lucide-react'
import {
  createDocument,
  deleteDocument,
  DOCUMENT_CHANGED,
  DOCUMENT_DELETED,
  listDocuments,
  moveDocument,
  renameDocument,
} from '@/api/knowledge'
import { wsClient } from '@/api/ws'
import { Button } from '@/components/ui/button'
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuTrigger,
} from '@/components/ui/context-menu'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { useTabStore } from '@/stores/tabStore'
import type { DocumentSummary } from '@/types/knowledge'
import { cn } from '@/lib/utils'

// ─── 文件夹树 ───

interface FolderNode {
  /** 相对空间根的路径，斜杠分隔；根是空串。 */
  path: string
  name: string
  folders: FolderNode[]
  docs: DocumentSummary[]
}

/** folder 拆成一层层的名字；根、空的段都拆没了。 */
function splitFolder(folder: string): string[] {
  return folder.split('/').map((s) => s.trim()).filter(Boolean)
}

function buildTree(docs: DocumentSummary[]): FolderNode {
  const root: FolderNode = { path: '', name: '', folders: [], docs: [] }
  for (const doc of docs) {
    let node = root
    for (const name of splitFolder(doc.folder)) {
      const path = node.path ? `${node.path}/${name}` : name
      let child = node.folders.find((f) => f.name === name)
      if (!child) {
        child = { path, name, folders: [], docs: [] }
        node.folders.push(child)
      }
      node = child
    }
    node.docs.push(doc)
  }
  return root
}

/** 只留标题匹配的文档，以及它们所在的文件夹链。 */
function filterTree(node: FolderNode, query: string): FolderNode | null {
  const docs = node.docs.filter((d) => d.title.toLowerCase().includes(query))
  const folders = node.folders.flatMap((f) => {
    const kept = filterTree(f, query)
    return kept ? [kept] : []
  })
  if (docs.length === 0 && folders.length === 0) return null
  return { ...node, docs, folders }
}

function collectFolders(node: FolderNode): string[] {
  return node.folders.flatMap((f) => [f.path, ...collectFolders(f)])
}

function withPath(set: ReadonlySet<string>, path: string): Set<string> {
  const next = new Set(set)
  next.add(path)
  return next
}

function toggled(set: ReadonlySet<string>, path: string): Set<string> {
  const next = new Set(set)
  if (next.has(path)) next.delete(path)
  else next.add(path)
  return next
}

// ─── 树上的操作 ───

interface TreeActions {
  open(doc: DocumentSummary): void
  /** 在这个文件夹里新建一篇；空串是根。 */
  createIn(folder: string): void
  toggleFolder(path: string): void
  startEdit(id: string): void
  endEdit(): void
  rename(doc: DocumentSummary, title: string): void
  move(doc: DocumentSummary): void
  remove(doc: DocumentSummary): void
}

interface TreeProps {
  actions: TreeActions
  activeId: string | null
  /** 过滤词，已转小写；空串是没在过滤。 */
  filter: string
  editingId: string | null
  isExpanded: (path: string) => boolean
}

// ─── 行 ───

function Highlight({ text, query }: { text: string; query: string }) {
  const idx = query ? text.toLowerCase().indexOf(query) : -1
  if (idx < 0) return <>{text}</>
  return (
    <>
      {text.slice(0, idx)}
      <mark className="rounded bg-primary/20 px-0.5 text-foreground">{text.slice(idx, idx + query.length)}</mark>
      {text.slice(idx + query.length)}
    </>
  )
}

function DocRow({ doc, depth, ...tree }: TreeProps & { doc: DocumentSummary; depth: number }) {
  const editing = tree.editingId === doc.doc_id
  const title = doc.title || '无标题'
  const inputRef = useRef<HTMLInputElement>(null)
  const cancelled = useRef(false)

  // 改名只有一个出口：输入框失焦。Esc 先立个标记再失焦，提交时当作没改。
  const commit = () => {
    if (cancelled.current) return
    cancelled.current = true
    tree.actions.endEdit()
    const next = inputRef.current?.value.trim() ?? ''
    if (next && next !== doc.title) tree.actions.rename(doc, next)
  }

  return (
    <ContextMenu>
      <ContextMenuTrigger
        className={cn(
          'group flex items-center rounded-md pr-1 text-sm transition-colors',
          tree.activeId === doc.doc_id ? 'bg-accent/60 text-foreground' : 'hover:bg-accent/30 text-foreground',
        )}
        style={{ paddingLeft: depth * 12 + 6 }}
      >
        <FileText className="mr-1.5 h-3.5 w-3.5 shrink-0 text-muted-foreground" />
        {editing ? (
          <input
            ref={inputRef}
            defaultValue={doc.title}
            autoFocus
            onBlur={commit}
            onKeyDown={(e) => {
              if (e.key === 'Escape') cancelled.current = true
              if (e.key === 'Escape' || e.key === 'Enter') e.currentTarget.blur()
            }}
            className="min-w-0 flex-1 border-b border-primary/50 bg-transparent py-1 text-sm outline-none"
          />
        ) : (
          <button
            onClick={() => tree.actions.open(doc)}
            onDoubleClick={() => tree.actions.startEdit(doc.doc_id)}
            className="min-w-0 flex-1 cursor-pointer truncate py-1 text-left"
            title={`${title}（双击改名，右键更多）`}
          >
            <Highlight text={title} query={tree.filter} />
          </button>
        )}
      </ContextMenuTrigger>
      <ContextMenuContent>
        <ContextMenuItem onClick={() => tree.actions.startEdit(doc.doc_id)}>改名</ContextMenuItem>
        <ContextMenuItem onClick={() => tree.actions.move(doc)}>移到文件夹…</ContextMenuItem>
        <ContextMenuSeparator />
        <ContextMenuItem variant="destructive" onClick={() => tree.actions.remove(doc)}>删除</ContextMenuItem>
      </ContextMenuContent>
    </ContextMenu>
  )
}

function FolderView({ folder, depth, ...tree }: TreeProps & { folder: FolderNode; depth: number }) {
  const open = tree.isExpanded(folder.path)
  return (
    <ContextMenu>
      <ContextMenuTrigger
        className="group flex items-center rounded-md pr-1 text-sm text-foreground transition-colors hover:bg-accent/30"
        style={{ paddingLeft: depth * 12 + 6 }}
      >
        <button
          onClick={() => tree.actions.toggleFolder(folder.path)}
          className="flex min-w-0 flex-1 cursor-pointer items-center gap-1 py-1 text-left"
          title={folder.path}
        >
          <ChevronRight className={cn('h-3 w-3 shrink-0 text-muted-foreground transition-transform', open && 'rotate-90')} />
          {open ? (
            <FolderOpen className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
          ) : (
            <Folder className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
          )}
          <span className="truncate">{folder.name}</span>
        </button>
        <button
          onClick={() => tree.actions.createIn(folder.path)}
          className="flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded text-muted-foreground opacity-0 transition-opacity hover:bg-accent hover:text-foreground group-hover:opacity-100"
          title="在这个文件夹里新建文档"
        >
          <Plus className="h-3 w-3" />
        </button>
      </ContextMenuTrigger>
      <ContextMenuContent>
        <ContextMenuItem onClick={() => tree.actions.createIn(folder.path)}>新建文档</ContextMenuItem>
      </ContextMenuContent>
      {open && <FolderChildren folder={folder} depth={depth + 1} {...tree} />}
    </ContextMenu>
  )
}

function FolderChildren({ folder, depth, ...tree }: TreeProps & { folder: FolderNode; depth: number }) {
  return (
    <>
      {folder.folders.map((f) => (
        <FolderView key={f.path} folder={f} depth={depth} {...tree} />
      ))}
      {folder.docs.map((d) => (
        <DocRow key={d.doc_id} doc={d} depth={depth} {...tree} />
      ))}
    </>
  )
}

// ─── 对话框 ───

function DeleteDialog({ doc, onClose, onDeleted }: {
  doc: DocumentSummary
  onClose: () => void
  onDeleted: () => void
}) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const run = async () => {
    setBusy(true)
    try {
      await deleteDocument(doc.doc_id)
      onDeleted()
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
      setBusy(false)
    }
  }

  return (
    <Dialog open onOpenChange={(open) => { if (!open && !busy) onClose() }}>
      <DialogContent showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>删除文档</DialogTitle>
          <DialogDescription>
            「{doc.title || '无标题'}」会被永久删除，连同里面的全部内容，删了就找不回来。
          </DialogDescription>
        </DialogHeader>
        {error && <p className="text-xs text-destructive">删除失败：{error}</p>}
        <DialogFooter>
          <Button variant="outline" onClick={onClose} disabled={busy}>取消</Button>
          <Button variant="destructive" onClick={() => void run()} disabled={busy}>
            {busy ? '删除中…' : '删除'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

function MoveDialog({ doc, folders, onClose, onMoved }: {
  doc: DocumentSummary
  folders: string[]
  onClose: () => void
  onMoved: (folder: string) => void
}) {
  const [target, setTarget] = useState(doc.folder)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const folder = splitFolder(target).join('/')

  const run = async () => {
    if (folder === doc.folder) {
      onClose()
      return
    }
    setBusy(true)
    try {
      await moveDocument(doc.doc_id, folder)
      onMoved(folder)
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
      setBusy(false)
    }
  }

  return (
    <Dialog open onOpenChange={(open) => { if (!open && !busy) onClose() }}>
      <DialogContent showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>移动到文件夹</DialogTitle>
          <DialogDescription>
            给「{doc.title || '无标题'}」换个文件夹。路径相对空间根、用斜杠分隔，不存在的会新建；留空是根目录。
          </DialogDescription>
        </DialogHeader>
        <Input
          autoFocus
          value={target}
          onChange={(e) => setTarget(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter' && !e.nativeEvent.isComposing) void run()
          }}
          placeholder="文件夹，如：项目/笔记"
        />
        <div className="flex max-h-40 flex-col gap-0.5 overflow-y-auto">
          {['', ...folders].map((path) => (
            <button
              key={`folder:${path}`}
              onClick={() => setTarget(path)}
              className={cn(
                'cursor-pointer rounded-md px-2 py-1 text-left text-xs hover:bg-accent/50',
                folder === path && 'bg-accent text-foreground',
              )}
            >
              {path || '（根目录）'}
            </button>
          ))}
        </div>
        {error && <p className="text-xs text-destructive">移动失败：{error}</p>}
        <DialogFooter>
          <Button variant="outline" onClick={onClose} disabled={busy}>取消</Button>
          <Button onClick={() => void run()} disabled={busy}>{busy ? '移动中…' : '移动'}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

// ─── 主组件 ───

interface SidebarProps {
  /** 打开着的文档（活动标签页）的 id，用来高亮。 */
  activeId: string | null
  /** 面板注册表按这个形状传。打开文档走 openTab，它自己会把标签页切过去，这里用不到。 */
  onActiveChange: (id: string | null) => void
}

const REFRESH_MERGE_MS = 300
const NEW_DOC_TITLE = '无标题文档'

export function Sidebar({ activeId }: SidebarProps) {
  const openTab = useTabStore((s) => s.openTab)
  const closeTab = useTabStore((s) => s.closeTab)
  const updateTab = useTabStore((s) => s.updateTab)

  const [docs, setDocs] = useState<DocumentSummary[]>([])
  const [ready, setReady] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [filter, setFilter] = useState('')
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(() => new Set())
  const [editingId, setEditingId] = useState<string | null>(null)
  const [moving, setMoving] = useState<DocumentSummary | null>(null)
  const [deleting, setDeleting] = useState<DocumentSummary | null>(null)

  const tree = useMemo(() => buildTree(docs), [docs])
  const folders = useMemo(() => collectFolders(tree), [tree])
  const query = filter.trim().toLowerCase()
  const shown = useMemo(() => (query ? filterTree(tree, query) : tree), [tree, query])
  // 过滤时所有文件夹都摊开，匹配的文档一眼看全
  const isExpanded = (path: string) => !query || expanded.has(path)

  const fail = useCallback((what: string, e: unknown) => {
    console.error(`[sidebar] ${what}失败`, e)
    setError(`${what}失败：${e instanceof Error ? e.message : String(e)}`)
  }, [])

  const refresh = useCallback(async () => {
    try {
      setDocs(await listDocuments())
      setError(null)
    } catch (e) {
      fail('加载文档列表', e)
    } finally {
      setReady(true)
    }
  }, [fail])

  const load = useCallback(
    () =>
      wsClient.connect().then(refresh, (e: unknown) => {
        fail('连接服务', e)
        setReady(true)
      }),
    [refresh, fail],
  )

  useEffect(() => {
    void load()
  }, [load])

  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined
    const schedule = () => {
      clearTimeout(timer)
      timer = setTimeout(() => void refresh(), REFRESH_MERGE_MS)
    }
    const offs = [
      wsClient.onNotification(DOCUMENT_CHANGED, schedule),
      wsClient.onNotification(DOCUMENT_DELETED, schedule),
    ]
    return () => {
      clearTimeout(timer)
      for (const off of offs) off()
    }
  }, [refresh])

  const actions: TreeActions = {
    open: (doc) => openTab({ id: doc.doc_id, title: doc.title || '无标题', icon: '📄', type: 'document' }),
    createIn: (folder) => {
      createDocument(NEW_DOC_TITLE, folder)
        .then((snapshot) => {
          const doc = snapshot.document
          setFilter('')
          if (folder) setExpanded((prev) => withPath(prev, folder))
          setEditingId(doc.id)
          openTab({ id: doc.id, title: doc.title || '无标题', icon: '📄', type: 'document' })
          return refresh()
        })
        .catch((e: unknown) => fail('新建文档', e))
    },
    toggleFolder: (path) => setExpanded((prev) => toggled(prev, path)),
    startEdit: setEditingId,
    endEdit: () => setEditingId(null),
    rename: (doc, title) => {
      renameDocument(doc.doc_id, title)
        .then(() => {
          updateTab(doc.doc_id, { title })
          return refresh()
        })
        .catch((e: unknown) => fail('改名', e))
    },
    move: (doc) => setMoving(doc),
    remove: (doc) => setDeleting(doc),
  }

  let body: ReactNode
  if (!ready) {
    body = <p className="px-2 py-3 text-xs text-muted-foreground">加载中…</p>
  } else if (docs.length === 0) {
    body = error ? null : (
      <div className="px-2 py-8 text-center">
        <FileText className="mx-auto mb-2 h-8 w-8 text-muted-foreground/40" />
        <p className="mb-2 text-sm text-muted-foreground">空间里还没有文档</p>
        <Button variant="link" className="p-0" onClick={() => actions.createIn('')}>创建第一篇</Button>
      </div>
    )
  } else if (!shown) {
    body = <p className="px-2 py-4 text-center text-xs text-muted-foreground">没有标题包含「{filter.trim()}」的文档</p>
  } else {
    body = <FolderChildren folder={shown} depth={0} actions={actions} activeId={activeId} filter={query} editingId={editingId} isExpanded={isExpanded} />
  }

  return (
    <div className="flex h-full flex-col">
      <div className="flex shrink-0 items-center gap-1 px-2 py-1.5">
        <div className="relative flex-1">
          <Search className="pointer-events-none absolute left-2 top-1/2 h-3 w-3 -translate-y-1/2 text-muted-foreground" />
          <Input
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
            placeholder="按标题过滤…"
            className="h-7 pl-7 pr-6 text-xs"
          />
          {filter && (
            <button
              onClick={() => setFilter('')}
              className="absolute right-1 top-1/2 flex h-5 w-5 -translate-y-1/2 cursor-pointer items-center justify-center rounded text-muted-foreground hover:text-foreground"
              title="清除"
            >
              <X className="h-3 w-3" />
            </button>
          )}
        </div>
        <Button variant="ghost" size="icon-xs" title="在根目录新建文档" onClick={() => actions.createIn('')}>
          <Plus />
        </Button>
      </div>

      {error && (
        <div className="mx-2 mb-1 flex items-start gap-1 rounded-md bg-destructive/10 px-2 py-1 text-xs text-destructive">
          <span className="flex-1 break-all">{error}</span>
          <button onClick={() => void load()} className="shrink-0 cursor-pointer underline">重试</button>
          <button onClick={() => setError(null)} className="shrink-0 cursor-pointer" title="关闭">
            <X className="h-3 w-3" />
          </button>
        </div>
      )}

      <nav className="flex-1 overflow-y-auto overflow-x-hidden px-1 pb-2">{body}</nav>

      {deleting && (
        <DeleteDialog
          doc={deleting}
          onClose={() => setDeleting(null)}
          onDeleted={() => {
            setDeleting(null)
            closeTab(deleting.doc_id)
            void refresh()
          }}
        />
      )}
      {moving && (
        <MoveDialog
          doc={moving}
          folders={folders}
          onClose={() => setMoving(null)}
          onMoved={(folder) => {
            setMoving(null)
            if (folder) setExpanded((prev) => withPath(prev, folder))
            void refresh()
          }}
        />
      )}
    </div>
  )
}
