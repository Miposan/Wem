/**
 * WorkspaceLayout — 窗口化工作区布局
 *
 * 右侧弹性区域，最多 4 个 slot：
 *   slot 0: 中列上   slot 1: 中列下
 *   slot 2: 右列上   slot 3: 右列下
 *
 * - 右列为空时，中列自动占满
 * - 面板标题栏可拖拽交换位置
 * - 底部栏切换面板开关
 * - 列宽、分栏比例可调
 */

import { memo, useCallback, useRef, useState, useEffect } from 'react'
import { useWorkspaceStore, type SlotIndex } from '@/stores/workspaceStore'
import { getWorkspacePanelDef, getWorkspacePanelDefs, type WorkspacePanelContentProps } from './registry'
import { PanelWindow } from './PanelWindow'
import { useResize } from '@/hooks/useResize'

const DRAG_THRESHOLD = 4
const MIN_COL_WIDTH = 200

// ─── Drag State ───

interface DragInfo {
  panelId: string
  sourceSlot: SlotIndex
  startX: number
  startY: number
  active: boolean
  x: number
  y: number
}

// ─── Resize Handles ───

function VerticalSplitHandle({
  containerRef,
  ratio,
  onRatioChange,
}: {
  containerRef: React.RefObject<HTMLDivElement | null>
  ratio: number
  onRatioChange: (r: number) => void
}) {
  const handleMouseDown = useResize({
    direction: 'vertical',
    getInitial: (e) => e.clientY,
    getSize: () => containerRef.current?.offsetHeight ?? 1,
    compute: (height, dy) => Math.max(0.15, Math.min(0.85, ratio + dy / height)),
    onMove: onRatioChange,
    onEnd: onRatioChange,
  })

  return (
    <div className="h-[3px] shrink-0 cursor-row-resize hover:bg-primary/25 transition-colors relative"
         onMouseDown={handleMouseDown}>
      <div className="absolute -top-2 -bottom-2 left-0 right-0" />
    </div>
  )
}

function ColumnSplitHandle({
  width,
  onWidthChange,
}: {
  width: number
  onWidthChange: (w: number) => void
}) {
  const handleMouseDown = useResize({
    direction: 'horizontal',
    getInitial: (e) => e.clientX,
    getSize: () => width,
    compute: (startWidth, dx) => Math.max(MIN_COL_WIDTH, startWidth - dx),
    onMove: onWidthChange,
    onEnd: onWidthChange,
  })

  return (
    <div className="w-[3px] shrink-0 cursor-col-resize hover:bg-primary/25 transition-colors relative"
         onMouseDown={handleMouseDown}>
      <div className="absolute top-0 bottom-0 -left-2 -right-2" />
    </div>
  )
}

// ─── Bottom Bar ───

function BottomBar() {
  const slots = useWorkspaceStore(s => s.slots)
  const openPanel = useWorkspaceStore(s => s.openPanel)
  const closePanel = useWorkspaceStore(s => s.closePanel)
  const panelDefs = getWorkspacePanelDefs()

  return (
    <div className="h-9 shrink-0 flex items-center gap-0.5 px-1 bg-sidebar/80 border-t border-border/40 select-none">
      {panelDefs.map((def) => {
        const open = slots.includes(def.id)
        return (
          <button
            key={def.id}
            title={def.title}
            onClick={() => (open ? closePanel(def.id) : openPanel(def.id))}
            className={`
              relative flex items-center justify-center h-7 px-2.5 rounded-md
              text-xs font-medium transition-colors border-none outline-none cursor-pointer
              ${open
                ? 'bg-accent/60 text-foreground'
                : 'text-muted-foreground/60 hover:text-muted-foreground hover:bg-accent/30'
              }
            `}
          >
            <def.icon className="h-3.5 w-3.5 mr-1.5 shrink-0" />
            <span>{def.title}</span>
            {open && (
              <span className="absolute bottom-0 left-2 right-2 h-[2px] rounded-full bg-primary/60" />
            )}
          </button>
        )
      })}
    </div>
  )
}

// ─── Main Layout ───

export function WorkspaceLayout(props: WorkspacePanelContentProps) {
  const slots = useWorkspaceStore(s => s.slots)
  const centerSplit = useWorkspaceStore(s => s.centerSplit)
  const rightSplit = useWorkspaceStore(s => s.rightSplit)
  const rightColumnWidth = useWorkspaceStore(s => s.rightColumnWidth)
  const swapPanels = useWorkspaceStore(s => s.swapPanels)
  const setCenterSplit = useWorkspaceStore(s => s.setCenterSplit)
  const setRightSplit = useWorkspaceStore(s => s.setRightSplit)
  const setRightColumnWidth = useWorkspaceStore(s => s.setRightColumnWidth)

  const [drag, setDrag] = useState<DragInfo | null>(null)
  const [dropTarget, setDropTarget] = useState<SlotIndex | null>(null)
  const dropTargetRef = useRef<SlotIndex | null>(null)

  const centerColRef = useRef<HTMLDivElement>(null)
  const rightColRef = useRef<HTMLDivElement>(null)
  const slotRefs = useRef<Map<SlotIndex, HTMLDivElement>>(new Map())

  // ── Drag logic ──

  const handleDragStart = useCallback((panelId: string, slot: SlotIndex, e: React.PointerEvent) => {
    e.preventDefault()
    ;(e.target as HTMLElement).releasePointerCapture?.(e.pointerId)
    setDrag({ panelId, sourceSlot: slot, startX: e.clientX, startY: e.clientY, active: false, x: e.clientX, y: e.clientY })
  }, [])

  useEffect(() => {
    if (!drag) return

    const onMove = (e: PointerEvent) => {
      const dx = e.clientX - drag.startX
      const dy = e.clientY - drag.startY
      if (!drag.active && Math.abs(dx) < DRAG_THRESHOLD && Math.abs(dy) < DRAG_THRESHOLD) return

      setDrag(d => d ? { ...d, active: true, x: e.clientX, y: e.clientY } : null)

      let target: SlotIndex | null = null
      for (const [slotIdx, el] of slotRefs.current) {
        if (slotIdx === drag.sourceSlot) continue
        const rect = el.getBoundingClientRect()
        if (e.clientX >= rect.left && e.clientX <= rect.right && e.clientY >= rect.top && e.clientY <= rect.bottom) {
          target = slotIdx
          break
        }
      }
      dropTargetRef.current = target
      setDropTarget(target)
    }

    const onUp = () => {
      if (drag?.active && dropTargetRef.current !== null) {
        swapPanels(drag.sourceSlot, dropTargetRef.current)
      }
      setDrag(null)
      setDropTarget(null)
      dropTargetRef.current = null
    }

    document.addEventListener('pointermove', onMove)
    document.addEventListener('pointerup', onUp)
    return () => {
      document.removeEventListener('pointermove', onMove)
      document.removeEventListener('pointerup', onUp)
    }
  }, [drag, swapPanels])

  // ── Derived ───

  const hasCenterTop = slots[0] !== null
  const hasCenterBottom = slots[1] !== null
  const hasRightTop = slots[2] !== null
  const hasRightBottom = slots[3] !== null
  const hasRightColumn = hasRightTop || hasRightBottom

  // ── Render panel in slot ──

  const dragActive = drag?.active ?? false
  const dragSourceSlot = drag?.active ? drag.sourceSlot : null

  return (
    <div className="flex-1 flex flex-col min-w-0 overflow-hidden">
      {/* Panel area */}
      <div className="flex-1 flex overflow-hidden relative">
        {/* Center column */}
        <div ref={centerColRef} className="flex flex-col flex-1 min-w-0">
          <SlotRenderer slotIndex={0} slots={slots} splitRatio={centerSplit} dropTarget={dropTarget} dragActive={dragActive} dragSourceSlot={dragSourceSlot} slotRefs={slotRefs} contentProps={props} onDragStart={handleDragStart} />
          {hasCenterTop && hasCenterBottom && (
            <VerticalSplitHandle containerRef={centerColRef} ratio={centerSplit} onRatioChange={setCenterSplit} />
          )}
          <SlotRenderer slotIndex={1} slots={slots} splitRatio={centerSplit} dropTarget={dropTarget} dragActive={dragActive} dragSourceSlot={dragSourceSlot} slotRefs={slotRefs} contentProps={props} onDragStart={handleDragStart} />
        </div>

        {/* Right column */}
        {hasRightColumn && (
          <>
            <ColumnSplitHandle width={rightColumnWidth} onWidthChange={setRightColumnWidth} />
            <div ref={rightColRef} className="flex flex-col shrink-0" style={{ width: rightColumnWidth }}>
              <SlotRenderer slotIndex={2} slots={slots} splitRatio={rightSplit} dropTarget={dropTarget} dragActive={dragActive} dragSourceSlot={dragSourceSlot} slotRefs={slotRefs} contentProps={props} onDragStart={handleDragStart} />
              {hasRightTop && hasRightBottom && (
                <VerticalSplitHandle containerRef={rightColRef} ratio={rightSplit} onRatioChange={setRightSplit} />
              )}
              <SlotRenderer slotIndex={3} slots={slots} splitRatio={rightSplit} dropTarget={dropTarget} dragActive={dragActive} dragSourceSlot={dragSourceSlot} slotRefs={slotRefs} contentProps={props} onDragStart={handleDragStart} />
            </div>
          </>
        )}

        {/* Ghost icon during drag */}
        {drag?.active && (() => {
          const def = getWorkspacePanelDef(drag.panelId)
          if (!def) return null
          const Icon = def.icon
          return (
            <div className="fixed pointer-events-none z-50 w-7 h-7 flex items-center justify-center rounded bg-background shadow-lg border border-border/60 opacity-80"
                 style={{ left: drag.x - 14, top: drag.y - 14 }}>
              <Icon className="h-4 w-4" />
            </div>
          )
        })()}
      </div>

      {/* Bottom bar */}
      <BottomBar />
    </div>
  )
}

// ─── Slot Renderer ───

interface SlotRendererProps {
  slotIndex: SlotIndex
  slots: [string | null, string | null, string | null, string | null]
  splitRatio: number
  dropTarget: SlotIndex | null
  dragActive: boolean
  dragSourceSlot: SlotIndex | null
  slotRefs: React.RefObject<Map<SlotIndex, HTMLDivElement>>
  contentProps: WorkspacePanelContentProps
  onDragStart: (panelId: string, slot: SlotIndex, e: React.PointerEvent) => void
}

const SlotRenderer = memo(function SlotRenderer({
  slotIndex, slots, splitRatio, dropTarget, dragActive, dragSourceSlot, slotRefs, contentProps, onDragStart,
}: SlotRendererProps) {
  const panelId = slots[slotIndex]
  const closePanel = useWorkspaceStore(s => s.closePanel)

  if (!panelId) return null
  const def = getWorkspacePanelDef(panelId)
  if (!def) return null

  const isTop = slotIndex % 2 === 0
  const hasSibling = isTop ? slots[slotIndex + 1] !== null : slots[slotIndex - 1] !== null
  const flexStyle = hasSibling
    ? { flex: `${isTop ? splitRatio : 1 - splitRatio} 0 0` }
    : undefined

  return (
    <div
      ref={(el) => { if (el) slotRefs.current.set(slotIndex, el); else slotRefs.current.delete(slotIndex) }}
      className="flex-1 min-h-0 flex flex-col"
      style={flexStyle}
    >
      <PanelWindow
        icon={def.icon}
        title={def.title}
        onClose={() => closePanel(panelId)}
        onDragStart={(e) => onDragStart(panelId, slotIndex, e)}
        isDragOver={dropTarget === slotIndex}
        isDragging={dragActive && dragSourceSlot === slotIndex}
      >
        {def.renderContent(contentProps)}
      </PanelWindow>
    </div>
  )
})
