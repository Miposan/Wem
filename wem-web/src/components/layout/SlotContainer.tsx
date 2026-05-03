/**
 * SidebarSlot — 侧边栏面板区域
 *
 * 显示 ActivityBar 选中的活跃面板内容。
 * 支持折叠（隐藏）和宽度拖拽调整。
 */

import { useCallback, useRef } from 'react'
import { useLayoutStore, type SlotPosition } from '@/stores/layoutStore'
import { getPanelDefinition, PanelContentRenderer } from './panelRegistry'
import type { PanelContentProps } from './panelRegistry'

interface SidebarSlotProps extends PanelContentProps {
  side: SlotPosition
}

export function SidebarSlot({ side, ...contentProps }: SidebarSlotProps) {
  const { getSlotPanels, getSidebarState, setSidebarSize } = useLayoutStore()
  const sidebar = getSidebarState(side)
  const panels = getSlotPanels(side)
  const slotRef = useRef<HTMLDivElement>(null)

  const activePanel = panels.find(p => p.id === sidebar.activeTab)

  const handleResizeStart = useCallback(
    (e: React.MouseEvent) => {
      e.preventDefault()
      const startX = e.clientX
      const startSize = sidebar.size

      document.body.style.cursor = 'col-resize'
      document.body.style.userSelect = 'none'

      const handleMove = (ev: MouseEvent) => {
        const dx = ev.clientX - startX
        const newSize = side === 'left' ? Math.max(180, startSize + dx) : Math.max(180, startSize - dx)
        if (slotRef.current) slotRef.current.style.width = `${newSize}px`
      }

      const handleUp = () => {
        document.removeEventListener('mousemove', handleMove)
        document.removeEventListener('mouseup', handleUp)
        document.body.style.cursor = ''
        document.body.style.userSelect = ''
        const dx = 0 // recalculated inside closure
        const cur = slotRef.current?.offsetWidth ?? startSize
        setSidebarSize(side, cur)
      }

      document.addEventListener('mousemove', handleMove)
      document.addEventListener('mouseup', handleUp)
    },
    [side, sidebar.size, setSidebarSize],
  )

  // 折叠状态 — 不渲染
  if (sidebar.collapsed || !activePanel) {
    return null
  }

  const def = getPanelDefinition(activePanel.type)

  return (
    <div
      ref={slotRef}
      className="relative h-full shrink-0 bg-sidebar flex flex-col border-border/30"
      style={{ width: `${sidebar.size}px` }}
    >
      {/* 面板标题 */}
      <div className="flex items-center px-3 h-8 shrink-0 text-xs font-medium text-muted-foreground/70 select-none uppercase tracking-wide">
        {def?.title ?? activePanel.id}
      </div>

      {/* 面板内容 */}
      <div className="flex-1 overflow-y-auto overflow-x-hidden">
        <PanelContentRenderer panel={activePanel} {...contentProps} />
      </div>

      {/* 宽度调整手柄 */}
      <div
        className={`absolute top-0 bottom-0 w-1 cursor-col-resize hover:bg-primary/30 transition-colors z-10 ${side === 'left' ? 'right-0' : 'left-0'}`}
        onMouseDown={handleResizeStart}
      />
    </div>
  )
}
