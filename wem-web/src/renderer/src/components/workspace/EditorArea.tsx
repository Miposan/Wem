/**
 * EditorArea — 多组标签页编辑器区域（VS Code 式分栏）
 *
 * 用 pointer events 自建拖拽（不用 HTML5 drag-drop，更可靠可控）：
 *   - 拖 tab 到编辑器左/右边缘 → 新建分栏
 *   - 拖 tab 到别的组 → 移动
 *   - 组间分割线可拖拽调整宽度（flex 比例）
 *
 * 组空则自动移除（tabStore 保证至少保留一个空组）。
 */

import { Fragment, useCallback, useRef, useState } from 'react'
import { useTabStore, type TabGroup, type TabInfo } from '@/stores/tabStore'
import { TabBar } from '@/components/layout/TabBar'
import EditorPage from '@/pages/EditorPage'
import { FileViewer } from '@/components/file-viewer/FileViewer'
import { AgentPanel } from '@/components/AgentPanel'
import { useResize } from '@/hooks/useResize'

/** 拖拽判定阈值（px）：移动超过才算拖拽，否则视为点击 */
const DRAG_THRESHOLD = 4
/** 边缘触发分栏的宽度比例 */
const EDGE_RATIO = 0.18

// ─── tab → 内容 ───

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

// ─── 分割线（拖拽调整相邻组 flex） ───

function GroupSplitHandle({ leftGroup, onFlexChange }: { leftGroup: TabGroup; onFlexChange: (flex: number) => void }) {
  const handleMouseDown = useResize({
    direction: 'horizontal',
    getInitial: (e) => e.clientX,
    getSize: () => leftGroup.flex,
    compute: (flex, dx) => Math.max(0.2, flex + dx * 0.008),
    onMove: onFlexChange,
    onEnd: onFlexChange,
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

// ─── 拖拽目标类型 ───

type DropTarget = { type: 'split'; side: 'left' | 'right' } | { type: 'move'; groupId: string }

// ─── 单组 ───

function EditorGroup({
  group,
  dropTarget,
  onTabPointerDown,
  onTabClick,
}: {
  group: TabGroup
  dropTarget: DropTarget | null
  onTabPointerDown: (e: React.PointerEvent, tabId: string, groupId: string) => void
  onTabClick: (tabId: string) => void
}) {
  const closeTab = useTabStore((s) => s.closeTab)
  const highlighted = dropTarget?.type === 'move' && dropTarget.groupId === group.id

  return (
    <div
      className={`flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden transition-shadow ${
        highlighted ? 'ring-2 ring-inset ring-primary/40' : ''
      }`}
      style={{ flexGrow: group.flex, flexBasis: 0 }}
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

// ─── 主组件 ───

export function EditorArea() {
  const groups = useTabStore((s) => s.groups)
  const switchTab = useTabStore((s) => s.switchTab)
  const splitTab = useTabStore((s) => s.splitTab)
  const moveTabToGroup = useTabStore((s) => s.moveTabToGroup)
  const setGroupFlex = useTabStore((s) => s.setGroupFlex)

  const areaRef = useRef<HTMLDivElement>(null)
  const dragRef = useRef<{
    tabId: string
    sourceGroupId: string
    startX: number
    startY: number
    active: boolean
  } | null>(null)
  const suppressClickRef = useRef(false)
  const [drag, setDrag] = useState<{ x: number; y: number; target: DropTarget | null } | null>(null)

  // 根据鼠标位置计算 drop 目标
  const computeTarget = useCallback(
    (x: number): DropTarget | null => {
      const rect = areaRef.current?.getBoundingClientRect()
      if (!rect) return null
      const relX = (x - rect.left) / rect.width
      if (relX < EDGE_RATIO) return { type: 'split', side: 'left' }
      if (relX > 1 - EDGE_RATIO) return { type: 'split', side: 'right' }
      // 中间 → 按 flex 比例定位落点组
      const total = groups.reduce((s, g) => s + g.flex, 0) || 1
      let acc = 0
      for (const g of groups) {
        acc += g.flex / total
        if (relX <= acc) return { type: 'move', groupId: g.id }
      }
      return groups.length ? { type: 'move', groupId: groups[groups.length - 1].id } : null
    },
    [groups],
  )

  const handleTabPointerDown = useCallback(
    (e: React.PointerEvent, tabId: string, groupId: string) => {
      if (e.button !== 0) return
      e.preventDefault()
      dragRef.current = {
        tabId,
        sourceGroupId: groupId,
        startX: e.clientX,
        startY: e.clientY,
        active: false,
      }

      const onMove = (ev: PointerEvent) => {
        const d = dragRef.current
        if (!d) return
        if (!d.active) {
          if (Math.hypot(ev.clientX - d.startX, ev.clientY - d.startY) < DRAG_THRESHOLD) return
          d.active = true
        }
        setDrag({ x: ev.clientX, y: ev.clientY, target: computeTarget(ev.clientX) })
      }
      const onUp = (ev: PointerEvent) => {
        document.removeEventListener('pointermove', onMove)
        document.removeEventListener('pointerup', onUp)
        const d = dragRef.current
        dragRef.current = null
        if (!d || !d.active) {
          setDrag(null)
          return
        }
        const target = computeTarget(ev.clientX)
        if (target) {
          if (target.type === 'split') {
            splitTab(d.tabId, target.side)
          } else if (target.type === 'move' && target.groupId !== d.sourceGroupId) {
            moveTabToGroup(d.tabId, target.groupId)
          }
        }
        suppressClickRef.current = true
        setDrag(null)
      }

      document.addEventListener('pointermove', onMove)
      document.addEventListener('pointerup', onUp)
    },
    [computeTarget, splitTab, moveTabToGroup],
  )

  const handleTabClick = useCallback(
    (tabId: string) => {
      if (suppressClickRef.current) {
        suppressClickRef.current = false
        return
      }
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
              leftGroup={groups[i - 1]}
              onFlexChange={(f) => setGroupFlex(groups[i - 1].id, f)}
            />
          )}
          <EditorGroup
            group={g}
            dropTarget={drag?.target ?? null}
            onTabPointerDown={handleTabPointerDown}
            onTabClick={handleTabClick}
          />
        </Fragment>
      ))}

      {/* 边缘分栏高亮 */}
      {drag && drag.target && drag.target.type === 'split' && (
        <div
          className={`absolute top-0 bottom-0 w-1/4 z-20 pointer-events-none bg-primary/15 ${
            drag.target.side === 'left' ? 'left-0 border-r-2 border-primary' : 'right-0 border-l-2 border-primary'
          }`}
        />
      )}

      {/* 拖拽幽灵 */}
      {drag && (
        <div
          className="fixed pointer-events-none z-50 px-2 py-1 rounded-md bg-accent text-foreground text-xs shadow-lg border border-border"
          style={{ left: drag.x + 12, top: drag.y + 12 }}
        >
          <span>移动</span>
        </div>
      )}
    </div>
  )
}
