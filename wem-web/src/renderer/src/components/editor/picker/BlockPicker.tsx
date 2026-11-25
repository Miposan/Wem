/**
 * BlockPicker — 选一个块的小面板：搜索框加结果列表，上下键选、回车定、Esc 取消。
 * 结果来自 searchBlocks；选中后把块交给调用方，之后怎么用、怎么关面板都是调用方的事。
 * 输入法正在合成时按的回车是在选字，不当成确认。
 */
import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react'
import { Search } from 'lucide-react'
import { listDocuments, searchBlocks } from '@/api/knowledge'
import { useEditorSession } from '@/components/editor/core/session'
import { Input } from '@/components/ui/input'
import type { SearchHit } from '@/types/knowledge'
import { cn } from '@/lib/utils'

const SEARCH_LIMIT = 20
const DEBOUNCE_MS = 150
const HINT = 'px-3 py-3 text-center text-xs text-muted-foreground'

/** 选中后交给调用方的块。 */
export interface BlockPick {
  block_id: string
  doc_id: string
  doc_title: string
  body: string
}

export interface BlockPickerProps {
  onPick: (pick: BlockPick) => void
  /** 按 Esc 时调用；关不关面板由调用方决定。 */
  onCancel?: () => void
  /** 只在这一篇里搜；不给就搜整个工作空间。 */
  docId?: string
  placeholder?: string
  className?: string
}

export function BlockPicker({ onPick, onCancel, docId, placeholder = '搜一个块…', className }: BlockPickerProps) {
  const workspace = useEditorSession((s) => s.workspace)
  const [query, setQuery] = useState('')
  const [debounced, setDebounced] = useState('')
  const [result, setResult] = useState<{ query: string; hits: SearchHit[] } | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [titles, setTitles] = useState<ReadonlyMap<string, string>>(() => new Map())
  const [selected, setSelected] = useState(0)
  const listRef = useRef<HTMLDivElement>(null)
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
      .catch((e: unknown) => console.error('[block-picker] 文档列表加载失败', e))
    return () => {
      cancelled = true
    }
  }, [workspace])

  useEffect(() => {
    if (!workspace || !debounced) return
    let cancelled = false
    searchBlocks(workspace, debounced, docId, SEARCH_LIMIT)
      .then((hits) => {
        if (cancelled) return
        setResult({ query: debounced, hits })
        setError(null)
        setSelected(0)
      })
      .catch((e: unknown) => {
        if (!cancelled) setError(e instanceof Error ? e.message : String(e))
      })
    return () => {
      cancelled = true
    }
  }, [debounced, docId, workspace])

  // 只拿和当前输入对得上的结果，旧词的结果在搜新词时不露面
  const current = result && result.query === trimmed ? result : null
  const picks = useMemo<BlockPick[]>(
    () => (current ? current.hits.map((hit) => ({ ...hit, doc_title: titles.get(hit.doc_id) || hit.doc_id })) : []),
    [current, titles],
  )

  useEffect(() => {
    listRef.current?.children[selected]?.scrollIntoView({ block: 'nearest' })
  }, [selected])

  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.nativeEvent.isComposing) return
    if (e.key === 'ArrowDown') {
      e.preventDefault()
      setSelected((i) => Math.min(i + 1, picks.length - 1))
    } else if (e.key === 'ArrowUp') {
      e.preventDefault()
      setSelected((i) => Math.max(i - 1, 0))
    } else if (e.key === 'Enter') {
      e.preventDefault()
      const pick = picks[selected]
      if (pick) onPick(pick)
    } else if (e.key === 'Escape') {
      e.preventDefault()
      onCancel?.()
    }
  }

  return (
    <div className={cn('flex flex-col gap-1', className)}>
      <div className="relative">
        <Search className="pointer-events-none absolute left-2 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted-foreground" />
        <Input
          autoFocus
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={onKeyDown}
          placeholder={placeholder}
          className="h-8 pl-7 text-xs"
        />
      </div>
      <div ref={listRef} className="max-h-64 overflow-y-auto">
        {!workspace ? (
          <p className={HINT}>没有打开的文档</p>
        ) : !trimmed ? (
          <p className={HINT}>输入关键词找块</p>
        ) : error ? (
          <p className={cn(HINT, 'text-destructive')}>搜索失败：{error}</p>
        ) : !current ? (
          <p className={HINT}>搜索中…</p>
        ) : picks.length === 0 ? (
          <p className={HINT}>没有找到包含「{trimmed}」的块</p>
        ) : (
          <>
            {picks.map((pick, i) => (
              <button
                key={pick.block_id}
                onMouseEnter={() => setSelected(i)}
                onClick={() => onPick(pick)}
                className={cn(
                  'block w-full cursor-pointer rounded-md px-2 py-1 text-left',
                  i === selected ? 'bg-accent text-foreground' : 'text-muted-foreground hover:bg-accent/50',
                )}
                title={pick.body}
              >
                <span className="line-clamp-2 block break-all text-xs">{pick.body}</span>
                <span className="block truncate text-[11px] text-muted-foreground/80">{pick.doc_title}</span>
              </button>
            ))}
            {current.hits.length >= SEARCH_LIMIT && (
              <p className="px-2 py-1 text-[11px] text-muted-foreground">最多显示 {SEARCH_LIMIT} 条</p>
            )}
          </>
        )}
      </div>
    </div>
  )
}