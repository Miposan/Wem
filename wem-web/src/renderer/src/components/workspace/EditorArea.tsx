/**
 * EditorArea — 多组标签页编辑器区域（VS Code 式分栏）
 *
 * 拖拽分工：
 *   - TabBar 内部：组内拖拽（Chrome 式 transform 跟随 + 实时 reorder）
 *   - TabBar 拖出 → onDetachDrag → EditorArea 接管跨组移动/边缘分栏
 *   - 分割线拖拽：DOM-only，松手才 setState
 */

import { Fragment, memo, useCallback, useEffect, useRef } from 'react'
import { useTabStore, type TabGroup, type TabInfo } from '@/stores/tabStore'
import { TabBar } from '@/components/layout/TabBar'
import EditorPage from '@/pages/EditorPage'
import { FileViewer } from '@/components/file-viewer/FileViewer'
import { AgentPanel } from '@/components/AgentPanel'
import { PluginPage } from '@/plugins/PluginPage'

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
    case 'plugin':
      // tab.id 即页面全局 ID（plugin:<name>:<pageId>）
      return <PluginPage pageId={tab.id} />
    case 'backlinks':
      return (
        <div className="p-4 text-sm text-muted-foreground">
          <p className="mb-2 font-medium">反向链接</p>
          <p className="text-xs">实现双向链接后，这里会显示引用当前文档的其他文档。</p>
        </div>
      )
  }
}

// ─── 分割线（DOM-only 拖拽，松手才 setState）──────────────────────

function GroupSplitHandle({
  leftGroupId,
  rightGroupId,
  containerRef,
  onDragEnd,
}: {
  leftGroupId: string
  rightGroupId: string
  containerRef: React.RefObject<HTMLDivElement | null>
  onDragEnd: (leftGroupId: string, leftFlex: number, rightGroupId: string, rightFlex: number) => void
}) {
  const onMouseDown = useCallback(
    (e: React.MouseEvent) => {
      e.preventDefault()
      const container = containerRef.current
      if (!container) return
      const leftEl = container.querySelector<HTMLElement>(`[data-group-id="${leftGroupId}"]`)
      const rightEl = container.querySelector<HTMLElement>(`[data-group-id="${rightGroupId}"]`)
      if (!leftEl || !rightEl) return

      const startX = e.clientX
      const startWidth = leftEl.getBoundingClientRect().width
      const cw = container.offsetWidth || 1

      // 共享计算（避免 onMove/onUp 重复公式，code-review #5）
      const computeRatios = (clientX: number) => {
        const pxWidth = Math.max(100, Math.min(cw - 100, startWidth + clientX - startX))
        return { leftRatio: pxWidth / cw, rightRatio: 1 - pxWidth / cw }
      }

      document.body.style.cursor = 'col-resize'
      document.body.style.userSelect = 'none'

      const onMove = (ev: MouseEvent) => {
        const { leftRatio, rightRatio } = computeRatios(ev.clientX)
        leftEl.style.flex = `${leftRatio} 1 0%`
        rightEl.style.flex = `${rightRatio} 1 0%`
      }
      const onUp = (ev: MouseEvent) => {
        document.removeEventListener('mousemove', onMove)
        document.removeEventListener('mouseup', onUp)
        document.body.style.cursor = ''
        document.body.style.userSelect = ''
        const { leftRatio, rightRatio } = computeRatios(ev.clientX)
        // 持久化两侧 flex（code-review #2：3 组以上右侧不回弹）
        onDragEnd(leftGroupId, leftRatio / rightRatio, rightGroupId, rightRatio / leftRatio)
      }

      document.addEventListener('mousemove', onMove)
      document.addEventListener('mouseup', onUp)
    },
    [leftGroupId, rightGroupId, containerRef, onDragEnd],
  )

  return (
    <div
      className="w-[3px] shrink-0 cursor-col-resize hover:bg-primary/30 transition-colors relative z-10"
      onMouseDown={onMouseDown}
    >
      <div className="absolute top-0 bottom-0 -left-1 -right-1" />
    </div>
  )
}

// ─── 单组（memoized）────────────────────────────────────────────

type DropTarget = { type: 'split'; side: 'left' | 'right' } | { type: 'move'; groupId: string }

const EditorGroup = memo(function EditorGroup({
  group,
  onTabClick,
  onReorder,
  onDetachDrag,
}: {
  group: TabGroup
  onTabClick: (tabId: string) => void
  onReorder: (groupId: string, tabId: string, toIndex: number) => void
  onDetachDrag: (e: PointerEvent, tabId: string, groupId: string) => void
}) {
  const closeTab = useTabStore((s) => s.closeTab)

  return (
    <div
      data-group-id={group.id}
      className="min-w-0 min-h-0 flex flex-col overflow-hidden"
      style={{ flex: `${group.flex} 1 0%`, contain: 'layout' }}
    >
      <TabBar
        group={group}
        groupId={group.id}
        onTabClick={onTabClick}
        onCloseTab={closeTab}
        onReorder={onReorder}
        onDetachDrag={onDetachDrag}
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
})

// ─── 主组件 ──────────────────────────────────────────────────────

export function EditorArea() {
  const groups = useTabStore((s) => s.groups)
  const switchTab = useTabStore((s) => s.switchTab)
  const splitTab = useTabStore((s) => s.splitTab)
  const moveTabToGroup = useTabStore((s) => s.moveTabToGroup)
  const reorderTab = useTabStore((s) => s.reorderTab)
  const setGroupFlex = useTabStore((s) => s.setGroupFlex)

  const areaRef = useRef<HTMLDivElement>(null)
  const indicatorRef = useRef<HTMLDivElement>(null)
  const ghostRef = useRef<HTMLDivElement>(null)
  const lastDragEndRef = useRef(0)

  // 持有最新 groups（ref + effect，不在 render 中读写）
  const groupsRef = useRef(groups)
  useEffect(() => {
    groupsRef.current = groups
  }, [groups])

  const computeTarget = useCallback((x: number, groupFlex: number[]): DropTarget | null => {
    const rect = areaRef.current?.getBoundingClientRect()
    if (!rect) return null
    const relX = (x - rect.left) / rect.width
    if (relX < EDGE_RATIO) return { type: 'split', side: 'left' }
    if (relX > 1 - EDGE_RATIO) return { type: 'split', side: 'right' }
    const total = groupFlex.reduce((s, f) => s + f, 0) || 1
    const gs = groupsRef.current
    let acc = 0
    for (let i = 0; i < gs.length; i++) {
      acc += gs[i].flex / total
      if (relX <= acc) return { type: 'move', groupId: gs[i].id }
    }
    return gs.length ? { type: 'move', groupId: gs[gs.length - 1].id } : null
  }, [])

  // TabBar 拖出 → EditorArea 接管（跨组/分栏）
  const handleDetachDrag = useCallback(
    (e: PointerEvent, tabId: string, sourceGroupId: string) => {
      const groupFlex = groupsRef.current.map((g) => g.flex)
      const groupEls = areaRef.current
        ? Array.from(areaRef.current.querySelectorAll<HTMLElement>('[data-group-id]'))
        : []

      // 显示幽灵
      if (ghostRef.current) {
        ghostRef.current.textContent =
          groupsRef.current.find((g) => g.id === sourceGroupId)?.tabs.find((t) => t.id === tabId)?.title ?? '移动'
        ghostRef.current.style.display = 'block'
        ghostRef.current.style.left = `${e.clientX + 12}px`
        ghostRef.current.style.top = `${e.clientY + 12}px`
      }

      const onMove = (ev: PointerEvent) => {
        const target = computeTarget(ev.clientX, groupFlex)

        // 组高亮
        for (const el of groupEls) el.classList.remove('ring-2', 'ring-inset', 'ring-primary/40')
        if (target?.type === 'move') {
          groupEls.find((el) => el.dataset.groupId === target.groupId)?.classList.add('ring-2', 'ring-inset', 'ring-primary/40')
        }

        // 边缘分栏 indicator（用 var(--primary) 替代 hsl(var(--primary))，code-review #1）
        if (indicatorRef.current) {
          if (target?.type === 'split') {
            const ind = indicatorRef.current
            ind.style.display = 'block'
            ind.style.left = target.side === 'left' ? '0' : '75%'
            ind.style.width = '25%'
            ind.style.borderLeft = target.side === 'left' ? '' : `2px solid var(--primary)`
            ind.style.borderRight = target.side === 'left' ? `2px solid var(--primary)` : ''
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

        for (const el of groupEls) el.classList.remove('ring-2', 'ring-inset', 'ring-primary/40')
        if (indicatorRef.current) indicatorRef.current.style.display = 'none'
        if (ghostRef.current) ghostRef.current.style.display = 'none'

        lastDragEndRef.current = Date.now()
        const target = computeTarget(ev.clientX, groupFlex)
        if (target) {
          if (target.type === 'split') splitTab(tabId, target.side)
          else if (target.type === 'move' && target.groupId !== sourceGroupId)
            moveTabToGroup(tabId, target.groupId)
        }
      }

      document.addEventListener('pointermove', onMove)
      document.addEventListener('pointerup', onUp)
    },
    [computeTarget, splitTab, moveTabToGroup],
  )

  const handleTabClick = useCallback(
    (tabId: string) => {
      if (Date.now() - lastDragEndRef.current < CLICK_SUPPRESS_MS) return
      switchTab(tabId)
    },
    [switchTab],
  )

  const handleFlexDragEnd = useCallback(
    (leftId: string, leftFlex: number, rightId: string, rightFlex: number) => {
      setGroupFlex(leftId, leftFlex)
      setGroupFlex(rightId, rightFlex)
    },
    [setGroupFlex],
  )

  return (
    <div ref={areaRef} className="relative flex-1 flex min-w-0 min-h-0 overflow-hidden">
      {groups.map((g, i) => (
        <Fragment key={g.id}>
          {i > 0 && (
            <GroupSplitHandle
              leftGroupId={groups[i - 1].id}
              rightGroupId={g.id}
              containerRef={areaRef}
              onDragEnd={handleFlexDragEnd}
            />
          )}
          <EditorGroup
            group={g}
            onTabClick={handleTabClick}
            onReorder={reorderTab}
            onDetachDrag={handleDetachDrag}
          />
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
