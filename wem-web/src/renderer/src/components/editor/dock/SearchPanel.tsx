/**
 * 搜索面板：在全部文档的正文里搜，结果按文档分组，点一条跳到那一篇的那个块。
 * 空输入不搜；输入停一下再搜，免得每敲一个字都发一次请求。
 * 分组标题来自文档列表，列表没拉到时退回显示文档 id。
 */
import { useEffect, useMemo, useState, type ReactNode } from 'react'
import { Search } from 'lucide-react'
import { listDocuments, searchBlocks } from '@/api/knowledge'
import { useEditorSession } from '@/components/editor/core/session'
import { Input } from '@/components/ui/input'
import type { SearchHit } from '@/types/knowledge'
import { cn } from '@/lib/utils'
import { openDocAtBlock } from './openDocAtBlock'

const SEARCH_LIMIT = 50
const DEBOUNCE_MS = 250
const HINT = 'px-3 py-4 text-center text-xs text-muted-foreground'

interface HitGroup {
  docId: string
  title: string
  hits: SearchHit[]
}

function groupByDoc(hits: SearchHit[], titles: ReadonlyMap<string, string>): HitGroup[] {
  const groups = new Map<string, HitGroup>()
  for (const hit of hits) {
    const group = groups.get(hit.doc_id)
    if (group) group.hits.push(hit)
    else groups.set(hit.doc_id, { docId: hit.doc_id, title: titles.get(hit.doc_id) || hit.doc_id, hits: [hit] })
  }
  return [...groups.values()]
}

export function SearchPanel() {
  const workspace = useEditorSession((s) => s.workspace)
  const [query, setQuery] = useState('')
  const [debounced, setDebounced] = useState('')
  const [result, setResult] = useState<{ query: string; hits: SearchHit[] } | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [titles, setTitles] = useState<ReadonlyMap<string, string>>(() => new Map())
  const trimmed = query.trim()

  useEffect(() => {
    const timer = setTimeout(() => setDebounced(trimmed), DEBOUNCE_MS)
    return () => clearTimeout(timer)
  }, [trimmed])

  useEffect(() => {
    if (!workspace) return
    let cancelled = false
    listDocuments(workspace)
      .then((docs) => {
        if (!cancelled) setTitles(new Map(docs.map((d) => [d.doc_id, d.title])))
      })
      .catch((e: unknown) => console.error('[search] 文档列表加载失败', e))
    return () => {
      cancelled = true
    }
  }, [workspace])

  useEffect(() => {
    if (!workspace || !debounced) return
    let cancelled = false
    searchBlocks(workspace, debounced, undefined, SEARCH_LIMIT)
      .then((hits) => {
        if (cancelled) return
        setResult({ query: debounced, hits })
        setError(null)
      })
      .catch((e: unknown) => {
        if (!cancelled) setError(e instanceof Error ? e.message : String(e))
      })
    return () => {
      cancelled = true
    }
  }, [debounced, workspace])

  // 只拿和当前输入对得上的结果，旧词的结果在搜新词时不露面
  const outcome = useMemo(() => {
    if (!result || result.query !== trimmed) return null
    return { groups: groupByDoc(result.hits, titles), truncated: result.hits.length >= SEARCH_LIMIT }
  }, [result, trimmed, titles])

  let body: ReactNode
  if (!workspace) {
    body = <p className={HINT}>没有打开的文档</p>
  } else if (!trimmed) {
    body = <p className={HINT}>输入关键词，搜所有文档的正文</p>
  } else if (!outcome) {
    body = <p className={cn(HINT, error && 'text-destructive')}>{error ? `搜索失败：${error}` : '搜索中…'}</p>
  } else if (outcome.groups.length === 0) {
    body = <p className={HINT}>没有找到包含「{trimmed}」的块</p>
  } else {
    body = (
      <>
        {outcome.truncated && (
          <p className="px-2 py-1 text-[11px] text-muted-foreground">
            结果太多，最多显示 {SEARCH_LIMIT} 条，换个更具体的词。
          </p>
        )}
        {outcome.groups.map((group) => (
          <div key={group.docId} className="mb-1">
            <div className="flex items-center gap-1 px-2 py-0.5 text-[11px] font-medium text-muted-foreground">
              <span className="min-w-0 flex-1 truncate">{group.title}</span>
              <span>{group.hits.length}</span>
            </div>
            {group.hits.map((hit) => (
              <button
                key={hit.block_id}
                onClick={() => openDocAtBlock(workspace, group.docId, group.title, hit.block_id)}
                className="block w-full cursor-pointer rounded-md px-2 py-1 text-left text-xs text-foreground hover:bg-accent/50"
                title={hit.body}
              >
                <span className="line-clamp-2 break-all">{hit.body}</span>
              </button>
            ))}
          </div>
        ))}
      </>
    )
  }

  return (
    <div className="flex flex-col">
      <div className="sticky top-0 z-10 border-b border-border/50 bg-background px-2 py-1.5">
        <div className="relative">
          <Search className="pointer-events-none absolute left-2 top-1/2 h-3 w-3 -translate-y-1/2 text-muted-foreground" />
          <Input
            autoFocus
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="搜索正文…"
            className="h-7 pl-7 text-xs"
          />
        </div>
      </div>
      <div className="py-1">{body}</div>
    </div>
  )
}