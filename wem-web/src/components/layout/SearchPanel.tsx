/**
 * SearchPanel — 全文搜索面板
 *
 * - 实时防抖搜索（300ms）
 * - snippet 高亮渲染（⟨...⟩ 标记转为高亮 span）
 * - Ctrl/Cmd+K 全局唤起（由外部注册）
 * - Enter 直接搜索（跳过防抖）
 */

import { useState, useRef, useEffect, useCallback } from 'react'
import { searchDocuments } from '@/api/client'

interface SearchResult {
  id: string
  title: string
  icon?: string
  snippet: string
}

/** 把 ⟨keyword⟩ 渲染为高亮 span */
function HighlightedSnippet({ text }: { text: string }) {
  if (!text) return null
  const parts = text.split(/([⟨⟩])/).filter(Boolean)
  let inHighlight = false
  const elements: React.ReactNode[] = []

  for (const part of parts) {
    if (part === '⟨') {
      inHighlight = true
    } else if (part === '⟩') {
      inHighlight = false
    } else if (inHighlight) {
      elements.push(
        <mark key={elements.length} className="bg-primary/20 text-foreground rounded-sm px-0.5">
          {part}
        </mark>
      )
    } else {
      elements.push(<span key={elements.length}>{part}</span>)
    }
  }

  return <span>{elements}</span>
}

export function SearchPanel() {
  const [query, setQuery] = useState('')
  const [results, setResults] = useState<SearchResult[]>([])
  const [loading, setLoading] = useState(false)
  const [selectedIndex, setSelectedIndex] = useState(-1)
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const inputRef = useRef<HTMLInputElement>(null)
  const listRef = useRef<HTMLDivElement>(null)

  const doSearch = useCallback(async (q: string) => {
    if (!q.trim()) {
      setResults([])
      setLoading(false)
      return
    }
    setLoading(true)
    try {
      const res = await searchDocuments(q.trim())
      setResults(res)
      setSelectedIndex(-1)
    } catch (err) {
      console.error('搜索失败:', err)
      setResults([])
    } finally {
      setLoading(false)
    }
  }, [])

  // 防抖搜索
  useEffect(() => {
    if (timerRef.current) clearTimeout(timerRef.current)
    if (!query.trim()) {
      setResults([])
      setLoading(false)
      return
    }
    timerRef.current = setTimeout(() => doSearch(query), 300)
    return () => { if (timerRef.current) clearTimeout(timerRef.current) }
  }, [query, doSearch])

  // 键盘导航
  const handleKeyDown = useCallback(
    (e: React.KeyboardEvent) => {
      if (e.key === 'ArrowDown') {
        e.preventDefault()
        setSelectedIndex(i => Math.min(i + 1, results.length - 1))
      } else if (e.key === 'ArrowUp') {
        e.preventDefault()
        setSelectedIndex(i => Math.max(i - 1, 0))
      } else if (e.key === 'Enter') {
        e.preventDefault()
        if (selectedIndex >= 0 && selectedIndex < results.length) {
          navigateTo(results[selectedIndex].id)
        } else if (query.trim()) {
          // Enter 跳过防抖，立即搜索
          if (timerRef.current) clearTimeout(timerRef.current)
          doSearch(query)
        }
      } else if (e.key === 'Escape') {
        setQuery('')
        setResults([])
      }
    },
    [results, selectedIndex, query, doSearch],
  )

  // 滚动选中项到可见区域
  useEffect(() => {
    if (selectedIndex < 0 || !listRef.current) return
    const el = listRef.current.children[selectedIndex] as HTMLElement | undefined
    el?.scrollIntoView({ block: 'nearest' })
  }, [selectedIndex])

  // 自动聚焦
  useEffect(() => {
    inputRef.current?.focus()
  }, [])

  return (
    <div className="flex flex-col h-full">
      {/* 搜索输入框 */}
      <div className="px-3 py-2">
        <input
          ref={inputRef}
          type="text"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={handleKeyDown}
          placeholder="搜索文档..."
          className="w-full px-3 py-1.5 text-sm rounded-md border border-border/50 bg-background text-foreground placeholder:text-muted-foreground/50 focus:outline-none focus:ring-1 focus:ring-ring"
        />
      </div>

      {/* 搜索结果 */}
      <div ref={listRef} className="flex-1 overflow-y-auto px-2">
        {loading && (
          <p className="text-xs text-muted-foreground px-2 py-2">搜索中...</p>
        )}

        {!loading && query.trim() && results.length === 0 && (
          <p className="text-xs text-muted-foreground px-2 py-2">未找到匹配文档</p>
        )}

        {results.length > 0 && (
          <div className="space-y-0.5">
            {results.map((r, idx) => (
              <button
                key={r.id}
                type="button"
                onClick={() => navigateTo(r.id)}
                onMouseEnter={() => setSelectedIndex(idx)}
                className={`
                  w-full text-left px-2 py-1.5 rounded transition-colors cursor-pointer
                  ${idx === selectedIndex ? 'bg-accent/60' : 'hover:bg-accent/30'}
                `}
              >
                <div className="flex items-center gap-1.5">
                  <span className="text-sm shrink-0">{r.icon || '📄'}</span>
                  <span className="text-sm font-medium truncate">{r.title || '无标题'}</span>
                </div>
                {r.snippet && (
                  <p className="text-xs text-muted-foreground/70 mt-0.5 line-clamp-2">
                    <HighlightedSnippet text={r.snippet} />
                  </p>
                )}
              </button>
            ))}
          </div>
        )}

        {!query.trim() && (
          <div className="px-2 py-6 text-center">
            <p className="text-xs text-muted-foreground/50">输入关键词搜索文档</p>
            <p className="text-xs text-muted-foreground/30 mt-1">搜索标题和内容</p>
          </div>
        )}
      </div>
    </div>
  )
}

function navigateTo(id: string) {
  window.dispatchEvent(new CustomEvent('wem:navigate-doc', { detail: { id } }))
}
