/**
 * TabBar — 单个编辑器组的标签页栏（受控组件）
 *
 * 只负责渲染 tab，交互（拖拽/点击/关闭）通过 props 回调交给 EditorArea。
 * tab 用普通 div + pointer events（不用 HTML5 drag-drop，避免 base-ui 干扰）。
 */

import { useRef, useEffect } from 'react'
import { X, Bot, Link2, FileText } from 'lucide-react'
import type { TabGroup, TabInfo } from '@/stores/tabStore'

function tabIcon(tab: TabInfo) {
  switch (tab.type) {
    case 'agent':
      return <Bot className="size-4 shrink-0" />
    case 'backlinks':
      return <Link2 className="size-4 shrink-0" />
    case 'file':
      return <FileText className="size-4 shrink-0" />
    default:
      return <span className="text-base shrink-0">{tab.icon || '📄'}</span>
  }
}

interface TabBarProps {
  group: TabGroup
  onTabPointerDown: (e: React.PointerEvent, tabId: string) => void
  onTabClick: (tabId: string) => void
  onCloseTab: (tabId: string) => void
}

export function TabBar({ group, onTabPointerDown, onTabClick, onCloseTab }: TabBarProps) {
  const scrollRef = useRef<HTMLDivElement>(null)

  useEffect(() => {
    if (!scrollRef.current || !group.activeTabId) return
    const activeEl = scrollRef.current.querySelector(`[data-tab-id="${group.activeTabId}"]`)
    activeEl?.scrollIntoView({ block: 'nearest', inline: 'nearest' })
  }, [group.activeTabId])

  if (group.tabs.length === 0) return null

  return (
    <div className="flex items-center shrink-0 bg-sidebar/60 px-1 pt-1">
      <div ref={scrollRef} className="flex-1 flex overflow-x-auto scrollbar-none gap-0.5">
        {group.tabs.map((tab) => {
          const isActive = group.activeTabId === tab.id
          return (
            <div
              key={tab.id}
              data-tab-id={tab.id}
              onPointerDown={(e) => onTabPointerDown(e, tab.id)}
              onClick={() => onTabClick(tab.id)}
              onAuxClick={(e) => {
                if (e.button === 1) {
                  e.preventDefault()
                  onCloseTab(tab.id)
                }
              }}
              className={`
                group flex items-center gap-1.5 px-3 h-8 min-w-[100px] max-w-[180px]
                rounded-t-md cursor-pointer select-none
                transition-colors text-sm
                ${isActive
                  ? 'bg-background text-foreground shadow-[0_1px_3px_rgba(0,0,0,0.04)]'
                  : 'bg-transparent text-muted-foreground hover:bg-accent/40'
                }
              `}
            >
              {tabIcon(tab)}
              <span className="truncate flex-1">{tab.title || '无标题'}</span>
              <button
                className={`
                  shrink-0 rounded-sm p-0.5 hover:bg-accent/60
                  opacity-0 group-hover:opacity-100 transition-opacity
                  ${isActive ? 'opacity-100' : ''}
                `}
                onClick={(e) => {
                  e.stopPropagation()
                  onCloseTab(tab.id)
                }}
              >
                <X className="size-3" />
              </button>
            </div>
          )
        })}
      </div>
    </div>
  )
}
