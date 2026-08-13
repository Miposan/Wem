/**
 * EditorArea — 多组标签页编辑器区域（VS Code 式分栏）
 *
 * 拖拽用 pointer events。性能关键：
 *   - 拖拽开始缓存 rect + 组元素，过程只做 DOM 操作，不 setState、不重排
 *   - 拖拽结束才 setState（split/move），避免重渲染 EditorPage/AgentPanel 掉帧
 */

import { Fragment, useCallback, useRef } from 'react'
import { useTabStore, type TabGroup, type TabInfo } from '@/stores/tabStore'
import { TabBar } from '@/components/layout/TabBar'
import EditorPage from '@/pages/EditorPage'
import { FileViewer } from '@/components/file-viewer/FileViewer'
import { AgentPanel } from '@/components/AgentPanel'
import { useResize } from '@/hooks/useResize'

const DRAG_THRESHOLD = 4
const EDGE_RATIO = 0.08
const CLICK_SUPPRESS_MS = 300

function TabContent({ tab }: { tab: TabInfo }) {
  switch (tab.type) {
    case 'document':
      return <EditorPage documentId={tab.id} />
    case 'file':
      return tab.filePath ? <FileViewer filePath={tab.filePath} /> : null
    case 'agent':
      return <AgentPanel />
    case 'backlinks':
      return (
        <div className="p-4 text-sm text-muted-foreground">
          <p className="mb-2 font-medium">反向链接</p>
          <p className="text-xs">实现双向链接后，这里会显示引用当前文档的其他文档。</p>
        </div>
      )
  }
}

function GroupSplitHandle({
  leftGroupId,
  containerRef,
  onFlexChange,
}: {
  leftGroupId: string
  containerRef: React.RefObject<HTMLDivElement | null>
  onFlexChange: (flex: number) => void
}) {
  const handleMouseDown = useResize({
    direction: 'horizontal',
    getInitial: (e) => e.clientX,
    // 返回左组的实际像素宽度（拖拽开始时读一次）
    getSize: () => {
      const el = containerRef.current?.querySelector<HTMLElement>(`[data-group-id="${leftGroupId}"]`)
      return el?.getBoundingClientRect().width ?? 200
    },
    // 像素 1:1 映射：鼠标移多少，宽度变多少
    compute: (pxWidth, dx) => Math.max(100, pxWidth + dx),
    // 像素宽度 → flex（右组固定 flex=1，反推左组 flex 使其恰好占 pxWidth）
    onMove: (pxWidth) => {
      const cw = containerRef.current?.offsetWidth ?? 1
      const ratio = Math.min(0.9, Math.max(0.1, pxWidth / cw))
      onFlexChange(ratio / (1 - ratio))
    },
    onEnd: (pxWidth) => {
      const cw = containerRef.current?.offsetWidth ?? 1
      const ratio = Math.min(0.9, Math.max(0.1, pxWidth / cw))
      onFlexChange(ratio / (1 - ratio))
    },
  })
  return (
    <div
      className="w-[3px] shrink-0 cursor-col-resize hover:bg-primary/30 transition-colors relative z-10"
      onMouseDown={handleMouseDown}
    >
      <div className="absolute top-0 bottom-0 -left-1 -right-1" />
    </div>
  )
}

type DropTarget = { type: 'split'; side: 'left' | 'right' } | { type: 'move'; groupId: string }

function EditorGroup({
  group,
  onTabPointerDown,
  onTabClick,
}: {
  group: TabGroup
  onTabPointerDown: (e: React.PointerEvent, tabId: string, groupId: string) => void
  onTabClick: (tabId: string) => void
}) {
  const closeTab = useTabStore((s) => s.closeTab)

  return (
    <div
      data-group-id={group.id}
      className="min-w-0 min-h-0 flex flex-col overflow-hidden"
      style={{ flex: `${group.flex} 1 0%` }}
    >
      <TabBar
        group={group}
        onTabPointerDown={(e, tabId) => onTabPointerDown(e, tabId, group.id)}
        onTabClick={onTabClick}
        onCloseTab={closeTab}
      />

      <div className="flex-1 min-h-0 flex flex-col overflow-hidden">
        {group.tabs.map((t) => (
          <div
            key={t.id}
            className={t.id === group.activeTabId ? 'flex-1 min-h-0 min-w-0 flex flex-col' : 'hidden'}
          >
            <TabContent tab={t} />
          </div>
        ))}
        {group.tabs.length === 0 && (
          <div className="flex-1 flex items-center justify-center text-sm text-muted-foreground">
            拖拽标签页到此处
          </div>
        )}
      </div>
    </div>
  )
}

export function EditorArea() {
  const groups = useTabStore((s) => s.groups)
  const switchTab = useTabStore((s) => s.switchTab)
  const splitTab = useTabStore((s) => s.splitTab)
  const moveTabToGroup = useTabStore((s) => s.moveTabToGroup)
  const setGroupFlex = useTabStore((s) => s.setGroupFlex)

  const areaRef = useRef<HTMLDivElement>(null)
  const indicatorRef = useRef<HTMLDivElement>(null)
  const ghostRef = useRef<HTMLDivElement>(null)

  const dragRef = useRef<{
    tabId: string
    sourceGroupId: string
    startX: number
    startY: number
    active: boolean
    rect: DOMRect | null
    groupEls: HTMLElement[]
    groupIds: string[]
    groupFlex: number[]
  } | null>(null)
  const lastDragEndRef = useRef(0)

  /** 根据 x + 拖拽开始缓存的 rect/flex 计算 drop 目标（不触发重排） */
  const computeTarget = (x: number, d: NonNullable<typeof dragRef.current>): DropTarget | null => {
    if (!d.rect) return null
    const relX = (x - d.rect.left) / d.rect.width
    if (relX < EDGE_RATIO) return { type: 'split', side: 'left' }
    if (relX > 1 - EDGE_RATIO) return { type: 'split', side: 'right' }
    const total = d.groupFlex.reduce((s, f) => s + f, 0) || 1
    let acc = 0
    for (let i = 0; i < d.groupIds.length; i++) {
      acc += d.groupFlex[i] / total
      if (relX <= acc) return { type: 'move', groupId: d.groupIds[i] }
    }
    return d.groupIds.length ? { type: 'move', groupId: d.groupIds[d.groupIds.length - 1] } : null
  }

  const handleTabPointerDown = useCallback(
    (e: React.PointerEvent, tabId: string, groupId: string) => {
      if (e.button !== 0) return
      e.preventDefault()
      const area = areaRef.current
      const rect = area?.getBoundingClientRect() ?? null
      const groupEls = area ? Array.from(area.querySelectorAll<HTMLElement>('[data-group-id]')) : []
      const groupIds = groupEls.map((el) => el.dataset.groupId ?? '')

      dragRef.current = {
        tabId,
        sourceGroupId: groupId,
        startX: e.clientX,
        startY: e.clientY,
        active: false,
        rect,
        groupEls,
        groupIds,
        groupFlex: groups.map((g) => g.flex),
      }

      const onMove = (ev: PointerEvent) => {
        const d = dragRef.current
        if (!d) return
        if (!d.active) {
          if (Math.hypot(ev.clientX - d.startX, ev.clientY - d.startY) < DRAG_THRESHOLD) return
          d.active = true
          if (ghostRef.current) ghostRef.current.style.display = 'block'
        }
        const target = computeTarget(ev.clientX, d)

        // 组高亮
        for (const el of d.groupEls) el.classList.remove('ring-2', 'ring-inset', 'ring-primary/40')
        if (target?.type === 'move') {
          const hit = d.groupEls.find((el) => el.dataset.groupId === target.groupId)
          hit?.classList.add('ring-2', 'ring-inset', 'ring-primary/40')
        }

        // 边缘分栏 indicator
        if (indicatorRef.current) {
          if (target?.type === 'split') {
            const side = target.side
            const ind = indicatorRef.current
            ind.style.display = 'block'
            ind.style.left = side === 'left' ? '0' : '75%'
            ind.style.width = '25%'
            ind.style.borderLeft = side === 'left' ? '' : '2px solid hsl(var(--primary))'
            ind.style.borderRight = side === 'left' ? '2px solid hsl(var(--primary))' : ''
          } else {
            indicatorRef.current.style.display = 'none'
          }
        }

        // 幽灵
        if (ghostRef.current) {
          ghostRef.current.style.left = `${ev.clientX + 12}px`
          ghostRef.current.style.top = `${ev.clientY + 12}px`
        }
      }

      const onUp = (ev: PointerEvent) => {
        document.removeEventListener('pointermove', onMove)
        document.removeEventListener('pointerup', onUp)
        const d = dragRef.current
        dragRef.current = null
        if (!d || !d.active) {
          for (const el of d?.groupEls ?? []) el.classList.remove('ring-2', 'ring-inset', 'ring-primary/40')
          if (indicatorRef.current) indicatorRef.current.style.display = 'none'
          if (ghostRef.current) ghostRef.current.style.display = 'none'
          return
        }
        lastDragEndRef.current = Date.now()
        const target = computeTarget(ev.clientX, d)
        if (target) {
          if (target.type === 'split') splitTab(d.tabId, target.side)
          else if (target.type === 'move' && target.groupId !== d.sourceGroupId)
            moveTabToGroup(d.tabId, target.groupId)
        }
        for (const el of d.groupEls) el.classList.remove('ring-2', 'ring-inset', 'ring-primary/40')
        if (indicatorRef.current) indicatorRef.current.style.display = 'none'
        if (ghostRef.current) ghostRef.current.style.display = 'none'
      }

      document.addEventListener('pointermove', onMove)
      document.addEventListener('pointerup', onUp)
    },
    [groups, splitTab, moveTabToGroup],
  )

  const handleTabClick = useCallback(
    (tabId: string) => {
      if (Date.now() - lastDragEndRef.current < CLICK_SUPPRESS_MS) return
      switchTab(tabId)
    },
    [switchTab],
  )

  return (
    <div ref={areaRef} className="relative flex-1 flex min-w-0 min-h-0 overflow-hidden">
      {groups.map((g, i) => (
        <Fragment key={g.id}>
          {i > 0 && (
            <GroupSplitHandle
              leftGroupId={groups[i - 1].id}
              containerRef={areaRef}
              onFlexChange={(f) => setGroupFlex(groups[i - 1].id, f)}
            />
          )}
          <EditorGroup group={g} onTabPointerDown={handleTabPointerDown} onTabClick={handleTabClick} />
        </Fragment>
      ))}

      <div
        ref={indicatorRef}
        className="absolute top-0 bottom-0 z-20 pointer-events-none bg-primary/15"
        style={{ display: 'none' }}
      />
      <div
        ref={ghostRef}
        className="fixed pointer-events-none z-50 px-2 py-1 rounded-md bg-accent text-foreground text-xs shadow-lg border border-border"
        style={{ display: 'none' }}
      >
        移动
      </div>
    </div>
  )
}
