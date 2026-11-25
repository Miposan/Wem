/**
 * 反链面板：谁引用了当前文档。先按引用方的文档分组、标出每篇几条，展开一篇才列出每条的正文；
 * 点一条跳到那一篇的引用块。引用方在别的文档里，agent 也会改，所以任何文档变了都重新拉一遍。
 */
import { useEffect, useState } from 'react'
import { ChevronRight } from 'lucide-react'
import { blockRefs, DOCUMENT_CHANGED, DOCUMENT_DELETED, isDocumentEvent } from '@/api/knowledge'
import { wsClient } from '@/api/ws'
import { useEditorSession } from '@/components/editor/core/session'
import { cn } from '@/lib/utils'
import { openDocAtBlock } from './openDocAtBlock'

// Backlink 还没从 @/types/knowledge 转出，先从接口的返回值推，转出以后换成直接导入。
type Backlink = Awaited<ReturnType<typeof blockRefs>>[number]

interface BacklinkGroup {
  docId: string
  title: string
  refs: Backlink[]
}

type Loaded = { docId: string; groups: BacklinkGroup[] } | { docId: string; error: string }

const REFRESH_MERGE_MS = 300
const HINT = 'px-3 py-4 text-center text-xs text-muted-foreground'

function groupByDoc(refs: Backlink[]): BacklinkGroup[] {
  const groups = new Map<string, BacklinkGroup>()
  for (const ref of refs) {
    const group = groups.get(ref.doc_id)
    if (group) group.refs.push(ref)
    else groups.set(ref.doc_id, { docId: ref.doc_id, title: ref.doc_title || '无标题', refs: [ref] })
  }
  return [...groups.values()]
}

export function BacklinksPanel() {
  const docId = useEditorSession((s) => s.docId)
  const workspace = useEditorSession((s) => s.workspace)
  const [loaded, setLoaded] = useState<Loaded | null>(null)
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(() => new Set())
  const [revision, setRevision] = useState(0)

  useEffect(() => {
    if (!docId || !workspace) return
    let cancelled = false
    blockRefs(workspace, { doc_id: docId })
      .then((refs) => {
        if (!cancelled) setLoaded({ docId, groups: groupByDoc(refs) })
      })
      .catch((e: unknown) => {
        if (!cancelled) setLoaded({ docId, error: e instanceof Error ? e.message : String(e) })
      })
    return () => {
      cancelled = true
    }
  }, [docId, workspace, revision])

  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined
    const schedule = () => {
      clearTimeout(timer)
      timer = setTimeout(() => setRevision((r) => r + 1), REFRESH_MERGE_MS)
    }
    // 引用方都在同一个工作空间里；别的工作空间的通知和这里无关
    const ours = (params: unknown) => {
      if (isDocumentEvent(params) && params.workspace === workspace) schedule()
    }
    const offs = [
      wsClient.onNotification(DOCUMENT_CHANGED, ours),
      wsClient.onNotification(DOCUMENT_DELETED, ours),
    ]
    return () => {
      clearTimeout(timer)
      for (const off of offs) off()
    }
  }, [workspace])

  const toggle = (id: string) =>
    setExpanded((prev) => {
      const next = new Set(prev)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })

  if (!docId || !workspace) {
    return <p className={HINT}>没有打开的文档</p>
  }
  if (!loaded || loaded.docId !== docId) {
    return <p className={HINT}>加载中…</p>
  }
  if ('error' in loaded) {
    return <p className={cn(HINT, 'text-destructive')}>反链加载失败：{loaded.error}</p>
  }
  if (loaded.groups.length === 0) {
    return <p className={HINT}>还没有文档引用这一篇。</p>
  }
  return (
    <nav className="py-1">
      {loaded.groups.map((group) => {
        const open = expanded.has(group.docId)
        return (
          <div key={group.docId}>
            <button
              onClick={() => toggle(group.docId)}
              className="flex w-full cursor-pointer items-center gap-1 rounded-md px-2 py-1 text-xs text-foreground hover:bg-accent/50"
              title={group.title}
            >
              <ChevronRight
                className={cn('h-3 w-3 shrink-0 text-muted-foreground transition-transform', open && 'rotate-90')}
              />
              <span className="min-w-0 flex-1 truncate text-left">{group.title}</span>
              <span className="text-[11px] text-muted-foreground">{group.refs.length}</span>
            </button>
            {open &&
              group.refs.map((ref) => (
                <button
                  key={ref.block_id}
                  onClick={() => openDocAtBlock(workspace, group.docId, group.title, ref.block_id)}
                  className="block w-full cursor-pointer rounded-md py-1 pr-2 pl-6 text-left text-xs text-muted-foreground hover:bg-accent/50 hover:text-foreground"
                  title={ref.body}
                >
                  <span className="line-clamp-2 break-all">{ref.body}</span>
                </button>
              ))}
          </div>
        )
      })}
    </nav>
  )
}