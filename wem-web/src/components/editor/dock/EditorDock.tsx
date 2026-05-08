/**
 * EditorDock — 编辑器可停靠面板系统
 *
 * 左右上角各有一个 docker bar（半透明条状），容纳可拖拽的功能按钮。
 * 点击按钮展开面板（实际占位），同侧多按钮通过 tab 切换。
 * 拖拽按钮到对侧 docker bar 即可换侧，每侧最多 3 个按钮。
 */

import { useState, useRef, useCallback, useEffect, type ReactNode, type ComponentType } from 'react'
import { X } from 'lucide-react'

// ─── Types ───

export interface DockItemDef {
  id: string
  icon: ComponentType<{ className?: string }>
  title: string
  renderContent: () => ReactNode
}

export interface DockLayout {
  left: string[]
  right: string[]
}

interface EditorDockProps {
  items: DockItemDef[]
  layout: DockLayout
  onLayoutChange: (layout: DockLayout) => void
  children: ReactNode
}

// ─── Constants ───

const MIN_WIDTH = 160
const MAX_WIDTH = 400
const DEFAULT_WIDTH = 200
const DRAG_THRESHOLD = 4
const MAX_PER_SIDE = 3

// ─── Drag State ───

interface DragInfo {
  id: string
  startX: number
  startY: number
  active: boolean
  x: number
  y: number
}

// ─── Main Component ───

export function EditorDock({ items, layout, onLayoutChange, children }: EditorDockProps) {
  const [openSide, setOpenSide] = useState<'left' | 'right' | null>(null)
  const [activeTabs, setActiveTabs] = useState<Record<string, string | null>>({})
  const [widths, setWidths] = useState<Record<string, number>>({})
  const [drag, setDrag] = useState<DragInfo | null>(null)

  const containerRef = useRef<HTMLDivElement>(null)
  const leftDockerRef = useRef<HTMLDivElement>(null)
  const rightDockerRef = useRef<HTMLDivElement>(null)

  const itemMap = new Map(items.map(i => [i.id, i]))
  const leftIds = layout.left
  const rightIds = layout.right
  const leftItems = leftIds.map(id => itemMap.get(id)).filter(Boolean) as DockItemDef[]
  const rightItems = rightIds.map(id => itemMap.get(id)).filter(Boolean) as DockItemDef[]

  const getActiveItem = (side: 'left' | 'right'): DockItemDef | undefined => {
    const ids = side === 'left' ? leftIds : rightIds
    const sideItems = side === 'left' ? leftItems : rightItems
    const activeId = activeTabs[side]
    if (activeId && ids.includes(activeId)) return itemMap.get(activeId)
    return sideItems[0]
  }

  // ── Toggle / Tab ──

  const handleToggle = useCallback((id: string) => {
    const side = leftIds.includes(id) ? 'left' : 'right'
    if (openSide === side) {
      if (activeTabs[side] === id) {
        setOpenSide(null)
      } else {
        setActiveTabs(t => ({ ...t, [side]: id }))
      }
    } else {
      setOpenSide(side)
      setActiveTabs(t => ({ ...t, [side]: id }))
    }
  }, [leftIds, openSide, activeTabs])

  const handleTabChange = useCallback((side: 'left' | 'right', id: string) => {
    setActiveTabs(t => ({ ...t, [side]: id }))
  }, [])

  const handleWidthChange = useCallback((side: 'left' | 'right', width: number) => {
    setWidths(w => ({ ...w, [side]: width }))
  }, [])

  const moveToSide = useCallback((id: string, targetSide: 'left' | 'right') => {
    const sourceSide = leftIds.includes(id) ? 'left' : 'right'
    if (sourceSide === targetSide) return
    const targetCount = targetSide === 'left' ? leftIds.length : rightIds.length
    if (targetCount >= MAX_PER_SIDE) return
    if (openSide === sourceSide && activeTabs[sourceSide] === id) {
      setOpenSide(null)
    }
    onLayoutChange({
      left: targetSide === 'left' ? [...leftIds, id] : leftIds.filter(x => x !== id),
      right: targetSide === 'right' ? [...rightIds, id] : rightIds.filter(x => x !== id),
    })
  }, [leftIds, rightIds, openSide, activeTabs, onLayoutChange])

  // ── Drag via pointer events ──

  const handleToggleRef = useRef(handleToggle)
  handleToggleRef.current = handleToggle
  const moveToSideRef = useRef(moveToSide)
  moveToSideRef.current = moveToSide

  const canDropOn = useCallback((targetSide: 'left' | 'right'): boolean => {
    if (!drag) return false
    const sourceSide = leftIds.includes(drag.id) ? 'left' : 'right'
    if (sourceSide === targetSide) return false
    const count = targetSide === 'left' ? leftIds.length : rightIds.length
    return count < MAX_PER_SIDE
  }, [drag, leftIds, rightIds])

  const getDropTarget = useCallback((x: number, y: number): 'left' | 'right' | null => {
    const check = (ref: React.RefObject<HTMLDivElement | null>): boolean => {
      const rect = ref.current?.getBoundingClientRect()
      if (!rect) return false
      const pad = 20
      return x >= rect.left - pad && x <= rect.right + pad && y >= rect.top - pad && y <= rect.bottom + pad
    }
    if (canDropOn('left') && check(leftDockerRef)) return 'left'
    if (canDropOn('right') && check(rightDockerRef)) return 'right'
    return null
  }, [canDropOn])

  const handlePointerDown = useCallback((id: string, e: React.PointerEvent) => {
    e.preventDefault()
    ;(e.target as HTMLElement).releasePointerCapture?.(e.pointerId)
    setDrag({ id, startX: e.clientX, startY: e.clientY, active: false, x: e.clientX, y: e.clientY })
  }, [])

  useEffect(() => {
    if (!drag) return

    const handleMove = (e: PointerEvent) => {
      const dx = e.clientX - drag.startX
      const dy = e.clientY - drag.startY
      if (!drag.active && Math.abs(dx) < DRAG_THRESHOLD && Math.abs(dy) < DRAG_THRESHOLD) return
      setDrag(d => d ? { ...d, active: true, x: e.clientX, y: e.clientY } : null)
    }

    const handleUp = (e: PointerEvent) => {
      if (!drag) return
      if (drag.active) {
        const target = getDropTarget(e.clientX, e.clientY)
        if (target) moveToSideRef.current(drag.id, target)
      } else {
        handleToggleRef.current(drag.id)
      }
      setDrag(null)
    }

    document.addEventListener('pointermove', handleMove)
    document.addEventListener('pointerup', handleUp)
    return () => {
      document.removeEventListener('pointermove', handleMove)
      document.removeEventListener('pointerup', handleUp)
    }
  }, [drag, getDropTarget])

  // ── Derived ──

  const dropTarget = drag?.active ? getDropTarget(drag.x, drag.y) : null
  const activeLeft = openSide === 'left' ? getActiveItem('left') : undefined
  const activeRight = openSide === 'right' ? getActiveItem('right') : undefined

  // Display items (hide dragged button during drag)
  const displayLeft = drag?.active ? leftItems.filter(i => i.id !== drag.id) : leftItems
  const displayRight = drag?.active ? rightItems.filter(i => i.id !== drag.id) : rightItems

  // Show docker bars: always if has buttons; during drag also show as drop target if can accept
  const showLeftDocker = displayLeft.length > 0 || (drag?.active && canDropOn('left'))
  const showRightDocker = displayRight.length > 0 || (drag?.active && canDropOn('right'))

  return (
    <div ref={containerRef} className="flex-1 min-h-0 flex overflow-hidden relative">
      {/* Left panel */}
      {activeLeft && (
        <DockPanel
          side="left"
          tabs={leftItems}
          activeId={activeTabs.left ?? leftIds[0] ?? ''}
          onTabChange={(id) => handleTabChange('left', id)}
          onClose={() => setOpenSide(null)}
          width={widths.left ?? DEFAULT_WIDTH}
          onWidthChange={(w) => handleWidthChange('left', w)}
        >
          {activeLeft.renderContent()}
        </DockPanel>
      )}

      {/* Main content */}
      {children}

      {/* Right panel */}
      {activeRight && (
        <DockPanel
          side="right"
          tabs={rightItems}
          activeId={activeTabs.right ?? rightIds[0] ?? ''}
          onTabChange={(id) => handleTabChange('right', id)}
          onClose={() => setOpenSide(null)}
          width={widths.right ?? DEFAULT_WIDTH}
          onWidthChange={(w) => handleWidthChange('right', w)}
        >
          {activeRight.renderContent()}
        </DockPanel>
      )}

      {/* Left docker bar */}
      {showLeftDocker && openSide !== 'left' && (
        <div
          ref={leftDockerRef}
          className={`wem-dock-bar wem-dock-bar-left${dropTarget === 'left' ? ' drop-target' : ''}`}
        >
          {displayLeft.map(item => (
            <button
              key={item.id}
              className="wem-dock-toggle"
              onPointerDown={(e) => handlePointerDown(item.id, e)}
              title={item.title}
            >
              <item.icon className="h-4 w-4" />
            </button>
          ))}
        </div>
      )}

      {/* Right docker bar */}
      {showRightDocker && openSide !== 'right' && (
        <div
          ref={rightDockerRef}
          className={`wem-dock-bar wem-dock-bar-right${dropTarget === 'right' ? ' drop-target' : ''}`}
        >
          {displayRight.map(item => (
            <button
              key={item.id}
              className="wem-dock-toggle"
              onPointerDown={(e) => handlePointerDown(item.id, e)}
              title={item.title}
            >
              <item.icon className="h-4 w-4" />
            </button>
          ))}
        </div>
      )}

      {/* Ghost icon following cursor during drag */}
      {drag?.active && (() => {
        const item = itemMap.get(drag.id)
        if (!item) return null
        return (
          <div className="wem-dock-ghost" style={{ left: drag.x - 14, top: drag.y - 14 }}>
            <item.icon className="h-4 w-4" />
          </div>
        )
      })()}
    </div>
  )
}

// ─── Panel ───

function DockPanel({ side, tabs, activeId, onTabChange, onClose, width, onWidthChange, children }: {
  side: 'left' | 'right'
  tabs: DockItemDef[]
  activeId: string
  onTabChange: (id: string) => void
  onClose: () => void
  width: number
  onWidthChange: (width: number) => void
  children: ReactNode
}) {
  const panelRef = useRef<HTMLDivElement>(null)

  const handleResizeStart = useCallback(
    (e: React.MouseEvent) => {
      e.preventDefault()
      const startX = e.clientX
      const startWidth = width

      document.body.style.cursor = 'col-resize'
      document.body.style.userSelect = 'none'

      const handleMove = (ev: MouseEvent) => {
        const delta = ev.clientX - startX
        const newWidth = side === 'left'
          ? Math.max(MIN_WIDTH, Math.min(MAX_WIDTH, startWidth + delta))
          : Math.max(MIN_WIDTH, Math.min(MAX_WIDTH, startWidth - delta))
        if (panelRef.current) panelRef.current.style.width = `${newWidth}px`
      }

      const handleUp = () => {
        document.removeEventListener('mousemove', handleMove)
        document.removeEventListener('mouseup', handleUp)
        document.body.style.cursor = ''
        document.body.style.userSelect = ''
        onWidthChange(panelRef.current?.offsetWidth ?? startWidth)
      }

      document.addEventListener('mousemove', handleMove)
      document.addEventListener('mouseup', handleUp)
    },
    [side, width, onWidthChange],
  )

  const showTabs = tabs.length > 1

  return (
    <div ref={panelRef} className={`wem-dock-panel wem-dock-panel-${side}`} style={{ width }}>
      <div className="wem-dock-resize-handle" onMouseDown={handleResizeStart} />
      <div className="wem-dock-panel-header">
        {showTabs ? (
          <div className="wem-dock-panel-tabs">
            {tabs.map(tab => (
              <button
                key={tab.id}
                className={`wem-dock-tab${tab.id === activeId ? ' active' : ''}`}
                onClick={() => onTabChange(tab.id)}
                title={tab.title}
              >
                <tab.icon className="h-3.5 w-3.5" />
              </button>
            ))}
          </div>
        ) : (
          <span className="wem-dock-panel-title">{tabs.find(t => t.id === activeId)?.title}</span>
        )}
        <button className="wem-dock-panel-close" onClick={onClose} title="关闭">
          <X className="h-3.5 w-3.5" />
        </button>
      </div>
      <div className="wem-dock-panel-content">
        {children}
      </div>
    </div>
  )
}
