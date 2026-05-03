/**
 * TagsPanel — 标签聚合面板
 *
 * 显示所有标签及使用次数，点击标签筛选文档。
 */

import { useState, useEffect, useCallback } from 'react'
import { ChevronLeft } from 'lucide-react'
import { getTags, getDocumentsByTag } from '@/api/client'

interface TagInfo {
  name: string
  count: number
}

interface TagDoc {
  id: string
  title: string
  icon?: string
}

interface TagsPanelProps {
  activeDocId: string | null
  setActiveDocId: (id: string | null) => void
}

export function TagsPanel({ setActiveDocId }: TagsPanelProps) {
  const [tags, setTags] = useState<TagInfo[]>([])
  const [selectedTag, setSelectedTag] = useState<string | null>(null)
  const [docs, setDocs] = useState<TagDoc[]>([])

  // 加载标签列表
  useEffect(() => {
    getTags()
      .then(setTags)
      .catch(console.error)
  }, [])

  // 选择标签时加载文档
  useEffect(() => {
    if (!selectedTag) {
      setDocs([])
      return
    }
    getDocumentsByTag(selectedTag)
      .then(setDocs)
      .catch(console.error)
  }, [selectedTag])

  const handleDocClick = useCallback((id: string) => {
    setActiveDocId(id)
  }, [setActiveDocId])

  return (
    <div className="flex flex-col h-full">
      {selectedTag ? (
        <>
          {/* 标签文档列表 */}
          <div className="px-3 py-2 flex items-center gap-2">
            <button
              type="button"
              onClick={() => setSelectedTag(null)}
              className="text-muted-foreground hover:text-foreground transition-colors cursor-pointer"
            >
              <ChevronLeft className="h-4 w-4" />
            </button>
            <span className="text-sm font-medium">#{selectedTag}</span>
          </div>
          <div className="flex-1 overflow-y-auto px-2">
            {docs.length === 0 ? (
              <p className="text-xs text-muted-foreground px-2 py-2">该标签下暂无文档</p>
            ) : (
              <div className="space-y-0.5">
                {docs.map(doc => (
                  <button
                    key={doc.id}
                    type="button"
                    onClick={() => handleDocClick(doc.id)}
                    className="w-full text-left px-2 py-1.5 rounded hover:bg-accent/50 transition-colors cursor-pointer"
                  >
                    <div className="flex items-center gap-1.5">
                      <span className="text-sm">{doc.icon || '📄'}</span>
                      <span className="text-sm truncate">{doc.title || '无标题'}</span>
                    </div>
                  </button>
                ))}
              </div>
            )}
          </div>
        </>
      ) : (
        <>
          {/* 标签列表 */}
          <div className="flex-1 overflow-y-auto px-2">
            {tags.length === 0 ? (
              <div className="px-2 py-6 text-center">
                <p className="text-xs text-muted-foreground/50">暂无标签</p>
                <p className="text-xs text-muted-foreground/40 mt-1">在文档中使用 #标签 即可创建</p>
              </div>
            ) : (
              <div className="space-y-0.5">
                {tags.map(tag => (
                  <button
                    key={tag.name}
                    type="button"
                    onClick={() => setSelectedTag(tag.name)}
                    className="w-full text-left px-2 py-1.5 rounded hover:bg-accent/50 transition-colors cursor-pointer flex items-center justify-between"
                  >
                    <span className="text-sm text-primary/80">#{tag.name}</span>
                    <span className="text-xs text-muted-foreground/50">{tag.count}</span>
                  </button>
                ))}
              </div>
            )}
          </div>
        </>
      )}
    </div>
  )
}
