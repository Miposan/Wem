/**
 * TabBar — 单个编辑器组的标签页栏
 *
 * Chrome 式拖拽体验：
 *   - 拖动时 tab 用 transform 跟随鼠标（无 React 重渲染）
 *   - 其他 tab 用 CSS transition 平滑让位
 *   - 实时检测插入位置，越过中点即让位
 *   - 鼠标离开 tab 栏区域 → 通知 EditorArea 进入跨组/分栏模式
 */

import { useRef, useEffect, useCallback } from 'react'
import { X, Bot, Link2, FileText, Sparkles } from 'lucide-react'
import type { TabGroup, TabInfo } from '@/stores/tabStore'

function tabIcon(tab: TabInfo) {
  switch (tab.type) {
    case 'agent':
      return <Bot className="size-4 shrink-0" />
    case 'assistant':
      return <Sparkles className="size-4 shrink-0" />
    case 'plugin':
      return <Link2 className="size-4 shrink-0" />
    case 'file':
      return <FileText className="size-4 shrink-0" />
    default:
      return <span className="text-base shrink-0">{tab.icon || '📄'}</span>
  }
}

const DRAG_THRESHOLD = 4
/** 鼠标离开 tab 栏垂直范围多少 px 后触发跨组拖拽 */
const DETACH_THRESHOLD = 20

interface TabBarProps {
  group: TabGroup
  groupId: string
  onTabClick: (tabId: string) => void
  onCloseTab: (tabId: string) => void
  /** tab 在组内重排（实时调用） */
  onReorder: (groupId: string, tabId: string, toIndex: number) => void
  /** 鼠标拖出 tab 栏 → EditorArea 接管跨组/分栏 */
  onDetachDrag: (e: PointerEvent, tabId: string, groupId: string) => void
}

export function TabBar({ group, groupId, onTabClick, onCloseTab, onReorder, onDetachDrag }: TabBarProps) {
  const scrollRef = useRef<HTMLDivElement>(null)
  const dragRef = useRef<{
    tabId: string
    startMouseX: number
    startMouseY: number
    tabEl: HTMLElement
    tabWidth: number
    tabStartX: number
    insertIndex: number
    active: boolean
    detached: boolean
    barRect: DOMRect
    onMove: (e: PointerEvent) => void
    onUp: (e: PointerEvent) => void
  } | null>(null)

  useEffect(() => {
    if (!scrollRef.current || !group.activeTabId) return
    const activeEl = scrollRef.current.querySelector(`[data-tab-id="${group.activeTabId}"]`)
    activeEl?.scrollIntoView({ block: 'nearest', inline: 'nearest' })
  }, [group.activeTabId])

  // 清理：组件卸载或 group 变化时移除残留的 drag listener
  useEffect(() => {
    return () => {
      const d = dragRef.current
      if (d) {
        document.removeEventListener('pointermove', d.onMove)
        document.removeEventListener('pointerup', d.onUp)
      }
    }
  }, [])

  const handlePointerDown = useCallback(
    (e: React.PointerEvent, tabId: string) => {
      if (e.button !== 0) return
      const tabEl = (e.currentTarget as HTMLElement).closest('[data-tab-id]') as HTMLElement
      const scrollEl = scrollRef.current
      if (!tabEl || !scrollEl) return

      const barRect = scrollEl.getBoundingClientRect()
      const tabRect = tabEl.getBoundingClientRect()

      const onMove = (ev: PointerEvent) => {
        const d = dragRef.current
        if (!d) return

        const dx = ev.clientX - d.startMouseX
        const dy = ev.clientY - d.startMouseY

        if (!d.active) {
          if (Math.hypot(dx, dy) < DRAG_THRESHOLD) return
          d.active = true
        }

        // 检测是否离开 tab 栏区域（垂直方向）
        if (!d.detached && Math.abs(dy) > DETACH_THRESHOLD) {
          d.detached = true
          // 清除 transform，交给 EditorArea
          d.tabEl.style.transform = ''
          d.tabEl.style.zIndex = ''
          d.tabEl.classList.remove('tab-dragging')
          // 移除自身 listener
          document.removeEventListener('pointermove', d.onMove)
          document.removeEventListener('pointerup', d.onUp)
          dragRef.current = null
          // 交给 EditorArea
          onDetachDrag(ev, d.tabId, groupId)
          return
        }

        if (d.detached) return

        // tab 跟随鼠标
        d.tabEl.style.transform = `translateX(${dx}px)`

        // 计算当前鼠标对应的插入位置
        const currentX = d.tabStartX + dx + d.tabWidth / 2 - barRect.left + scrollEl.scrollLeft
        const tabs = group.tabs
        let newIndex = tabs.findIndex((t) => t.id === d.tabId)
        for (let i = 0; i < tabs.length; i++) {
          if (i === tabs.findIndex((t) => t.id === d.tabId)) continue
          const otherEl = scrollEl.querySelector(`[data-tab-id="${tabs[i].id}"]`) as HTMLElement
          if (!otherEl) continue
          const otherRect = otherEl.getBoundingClientRect()
          const otherMid = otherRect.left + otherRect.width / 2 - barRect.left + scrollEl.scrollLeft
          if (currentX < otherMid) {
            newIndex = i
            break
          }
          if (i === tabs.length - 1) newIndex = tabs.length - 1
        }

        // 位置变了 → 实时 reorder（其他 tab 靠 CSS transition 平滑滑动）
        const oldIndex = tabs.findIndex((t) => t.id === d.tabId)
        if (newIndex !== oldIndex && newIndex !== oldIndex + 1) {
          const clamped = newIndex > oldIndex ? newIndex - 1 : newIndex
          onReorder(groupId, d.tabId, clamped)
        }
      }

      const onUp = () => {
        const d = dragRef.current
        if (!d) return
        document.removeEventListener('pointermove', d.onMove)
        document.removeEventListener('pointerup', d.onUp)
        dragRef.current = null

        if (d.active && !d.detached) {
          // 平滑归位
          d.tabEl.style.transition = 'transform 0.15s ease'
          d.tabEl.style.transform = ''
          d.tabEl.style.zIndex = ''
          d.tabEl.classList.remove('tab-dragging')
          setTimeout(() => {
            if (d.tabEl) d.tabEl.style.transition = ''
          }, 150)
        }
      }

      dragRef.current = {
        tabId,
        startMouseX: e.clientX,
        startMouseY: e.clientY,
        tabEl,
        tabWidth: tabRect.width,
        tabStartX: tabRect.left,
        insertIndex: group.tabs.findIndex((t) => t.id === tabId),
        active: false,
        detached: false,
        barRect,
        onMove,
        onUp,
      }

      document.addEventListener('pointermove', onMove)
      document.addEventListener('pointerup', onUp)
    },
    [group.tabs, groupId, onReorder, onDetachDrag],
  )

  if (group.tabs.length === 0) return null

  return (
    <div className="flex items-center shrink-0 bg-sidebar/60 px-1 pt-1">
      <style>{`
        .tab-dragging { z-index: 100 !important; cursor: grabbing !important; opacity: 0.9; }
        .tab-bar-tab { transition: transform 0.15s ease; }
        .tab-bar-tab.tab-dragging { transition: none !important; }
      `}</style>
      <div ref={scrollRef} className="flex-1 flex overflow-x-auto scrollbar-none gap-0.5">
        {group.tabs.map((tab) => {
          const isActive = group.activeTabId === tab.id
          return (
            <div
              key={tab.id}
              data-tab-id={tab.id}
              className={`tab-bar-tab group flex items-center gap-1.5 px-3 h-8 min-w-[100px] max-w-[180px]
                rounded-t-md cursor-pointer select-none
                transition-colors text-sm
                ${isActive
                  ? 'bg-background text-foreground shadow-[0_1px_3px_rgba(0,0,0,0.04)]'
                  : 'bg-transparent text-muted-foreground hover:bg-accent/40'
                }`}
              onPointerDown={(e) => handlePointerDown(e, tab.id)}
              onClick={() => {
                // 只在非拖拽时触发 click（拖拽后 pointerup 不在此元素上）
                if (!dragRef.current?.active) onTabClick(tab.id)
              }}
              onAuxClick={(e) => {
                if (e.button === 1) {
                  e.preventDefault()
                  onCloseTab(tab.id)
                }
              }}
            >
              {tabIcon(tab)}
              <span className="truncate flex-1">{tab.title || '无标题'}</span>
              <button
                className={`shrink-0 rounded-sm p-0.5 hover:bg-accent/60
                  opacity-0 group-hover:opacity-100 transition-opacity
                  ${isActive ? 'opacity-100' : ''}`}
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
