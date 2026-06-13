/**
 * WorkspaceLayout — 窗口化工作区布局
 *
 * 两列 × 上下分栏，面板拖拽使用列级三区罗盘：
 *   上方 / 占据 / 下方
 *
 * - 拖拽面板到目标列上 → 整列显示三区罗盘
 *   - 上方：放在本列上方（本列已有窗口时分栏）
 *   - 占据：直接占据本列
 *   - 下方：放在本列下方（本列已有窗口时分栏）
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

// ─── Types ───

interface DragInfo {
  panelId: string
  sourceSlot: SlotIndex
  startX: number
  startY: number
  active: boolean
  x: number
  y: number
}

type ColumnId = 'center' | 'right'
type CompassDir = 'top' | 'center' | 'bottom'

// ─── Resize Handles ───

function VerticalSplitHandle({ containerRef, ratio, onRatioChange }: {
  containerRef: React.RefObject<HTMLDivElement | null>
  ratio: number
  onRatioChange: (r: number) => void
}) {
  const handleMouseDown = useResize({
    direction: 'vertical', getInitial: (e) => e.clientY,
    getSize: () => containerRef.current?.offsetHeight ?? 1,
    compute: (height, dy) => Math.max(0.15, Math.min(0.85, ratio + dy / height)),
    onMove: onRatioChange, onEnd: onRatioChange,
  })
  return (
    <div className="h-[3px] shrink-0 cursor-row-resize hover:bg-primary/25 transition-colors relative" onMouseDown={handleMouseDown}>
      <div className="absolute -top-2 -bottom-2 left-0 right-0" />
    </div>
  )
}

function ColumnSplitHandle({ width, onWidthChange }: { width: number; onWidthChange: (w: number) => void }) {
  const handleMouseDown = useResize({
    direction: 'horizontal', getInitial: (e) => e.clientX, getSize: () => width,
    compute: (w, dx) => Math.max(MIN_COL_WIDTH, w - dx),
    onMove: onWidthChange, onEnd: onWidthChange,
  })
  return (
    <div className="w-[3px] shrink-0 cursor-col-resize hover:bg-primary/25 transition-colors relative" onMouseDown={handleMouseDown}>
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
          <button key={def.id} title={def.title}
            onClick={() => (open ? closePanel(def.id) : openPanel(def.id))}
            className={`relative flex items-center justify-center h-7 px-2.5 rounded-md
              text-xs font-medium transition-colors border-none outline-none cursor-pointer
              ${open ? 'bg-accent/60 text-foreground' : 'text-muted-foreground/60 hover:text-muted-foreground hover:bg-accent/30'}`}
          >
            <def.icon className="h-3.5 w-3.5 mr-1.5 shrink-0" />
            <span>{def.title}</span>
            {open && <span className="absolute bottom-0 left-2 right-2 h-[2px] rounded-full bg-primary/60" />}
          </button>
        )
      })}
    </div>
  )
}

// ─── 列级三区罗盘 ───

function ColumnCompass({
  active,
  colSlots,
  onDirChange,
}: {
  active: boolean
  colSlots: [string | null, string | null] // [topSlot, bottomSlot] of this column
  onDirChange: (dir: CompassDir | null) => void
}) {
  if (!active) return null

  const hasBoth = colSlots[0] !== null && colSlots[1] !== null
  const zone = 'absolute left-0 right-0 z-30 flex items-center justify-center pointer-events-auto cursor-pointer'

  const label = (text: string) => (
    <div className="flex items-center justify-center rounded-md bg-background/80 border border-border/40 px-3 py-1.5 shadow-sm">
      <span className="text-xs text-muted-foreground font-medium">{text}</span>
    </div>
  )

  return (
    <div className="absolute inset-0 z-30">
      <div className="absolute inset-0 bg-background/50 backdrop-blur-[2px] rounded-sm" />

      {hasBoth && (
        <div className={`${zone} top-0 h-1/3`}
             onPointerEnter={() => onDirChange('top')} onPointerLeave={() => onDirChange(null)}>
          {label('↑ 上方')}
        </div>
      )}

      <div className={`${zone} ${hasBoth ? 'top-1/3 h-1/3' : 'inset-0'}`}
           onPointerEnter={() => onDirChange('center')} onPointerLeave={() => onDirChange(null)}>
        {label('占据本列')}
      </div>

      {hasBoth && (
        <div className={`${zone} bottom-0 h-1/3`}
             onPointerEnter={() => onDirChange('bottom')} onPointerLeave={() => onDirChange(null)}>
          {label('↓ 下方')}
        </div>
      )}
    </div>
  )
}

// ─── 放置预览（列级半分割）──────────────────────────────

function DropPreview({ dir }: { dir: CompassDir }) {
  if (dir === 'center') return null
  const pos = dir === 'top' ? 'top-0 left-0 right-0 h-1/2' : 'bottom-0 left-0 right-0 h-1/2'
  const slide = dir === 'top' ? 'slide-in-from-top-2' : 'slide-in-from-bottom-2'
  return (
    <div className={`absolute z-10 pointer-events-none rounded-sm
      border-2 border-dashed border-primary/50 bg-primary/10
      animate-in fade-in duration-100 ${slide} ${pos}`} />
  )
}

// ─── Main Layout ───

export function WorkspaceLayout(props: WorkspacePanelContentProps) {
  const slots = useWorkspaceStore(s => s.slots)
  const centerSplit = useWorkspaceStore(s => s.centerSplit)
  const rightSplit = useWorkspaceStore(s => s.rightSplit)
  const rightColumnWidth = useWorkspaceStore(s => s.rightColumnWidth)
  const swapPanels = useWorkspaceStore(s => s.swapPanels)
  const movePanelToSlot = useWorkspaceStore(s => s.movePanelToSlot)
  const setCenterSplit = useWorkspaceStore(s => s.setCenterSplit)
  const setRightSplit = useWorkspaceStore(s => s.setRightSplit)
  const setRightColumnWidth = useWorkspaceStore(s => s.setRightColumnWidth)

  const [drag, setDrag] = useState<DragInfo | null>(null)
  // 罗盘目标列
  const [compassCol, setCompassCol] = useState<ColumnId | null>(null)
  const [compassDir, setCompassDir] = useState<CompassDir | null>(null)
  const compassColRef = useRef<ColumnId | null>(null)
  const compassDirRef = useRef<CompassDir | null>(null)

  const panelAreaRef = useRef<HTMLDivElement>(null)
  const centerColRef = useRef<HTMLDivElement>(null)
  const rightColRef = useRef<HTMLDivElement>(null)
  const slotRefs = useRef<Map<SlotIndex, HTMLDivElement>>(new Map())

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

      // 检测悬停在哪一列
      let col: ColumnId | null = null

      // 先检查右列（如果存在）
      if (rightColRef.current) {
        const rect = rightColRef.current.getBoundingClientRect()
        if (e.clientX >= rect.left && e.clientX <= rect.right && e.clientY >= rect.top && e.clientY <= rect.bottom) {
          col = 'right'
        }
      }

      // 再检查中列
      if (col === null && centerColRef.current) {
        const rect = centerColRef.current.getBoundingClientRect()
        if (e.clientX >= rect.left && e.clientX <= rect.right && e.clientY >= rect.top && e.clientY <= rect.bottom) {
          col = 'center'
        }
      }

      compassColRef.current = col
      setCompassCol(col)
      if (col === null) {
        compassDirRef.current = null
        setCompassDir(null)
      }
    }

    const onUp = () => {
      if (drag?.active) {
        const col = compassColRef.current
        const dir = compassDirRef.current

        if (col && dir) {
          const sourceIsCenter = drag.sourceSlot < 2
          // 如果拖到源列且方向是占据，不做操作
          if (col === 'center' && sourceIsCenter && dir === 'center') {
            // 同列占据 = 无操作
          } else {
            const topSlot: SlotIndex = col === 'center' ? 0 : 2
            const botSlot: SlotIndex = col === 'center' ? 1 : 3

            if (dir === 'center') {
              // 占据本列：找空位移入，满位交换
              const emptySlot = slots[topSlot] === null ? topSlot
                : slots[botSlot] === null ? botSlot : null
              if (emptySlot !== null) {
                movePanelToSlot(drag.sourceSlot, emptySlot)
              } else {
                swapPanels(drag.sourceSlot, topSlot)
              }
            } else if (dir === 'top') {
              if (slots[topSlot] === null) {
                movePanelToSlot(drag.sourceSlot, topSlot)
              } else {
                swapPanels(drag.sourceSlot, topSlot)
              }
            } else {
              if (slots[botSlot] === null) {
                movePanelToSlot(drag.sourceSlot, botSlot)
              } else {
                swapPanels(drag.sourceSlot, botSlot)
              }
            }
          }
        }
      }
      setDrag(null)
      setCompassCol(null)
      setCompassDir(null)
      compassColRef.current = null
      compassDirRef.current = null
    }

    document.addEventListener('pointermove', onMove)
    document.addEventListener('pointerup', onUp)
    return () => {
      document.removeEventListener('pointermove', onMove)
      document.removeEventListener('pointerup', onUp)
    }
  }, [drag, swapPanels, movePanelToSlot, slots])

  const handleDirChange = useCallback((dir: CompassDir | null) => {
    compassDirRef.current = dir
    setCompassDir(dir)
  }, [])

  // ── Derived ──

  const hasCenterTop = slots[0] !== null
  const hasCenterBottom = slots[1] !== null
  const hasRightTop = slots[2] !== null
  const hasRightBottom = slots[3] !== null
  const hasRightColumn = hasRightTop || hasRightBottom

  const dragActive = drag?.active ?? false
  const dragSourceSlot = drag?.active ? drag.sourceSlot : null
  const sourceIsCenter = drag?.active ? drag.sourceSlot < 2 : true

  // 罗盘是否在目标列上激活（排除源列的"占据"场景）
  const centerCompassActive = dragActive && compassCol === 'center' && !(sourceIsCenter && compassDir === 'center')
  const rightCompassActive = dragActive && compassCol === 'right' && !(!sourceIsCenter && compassDir === 'center')

  return (
    <div className="flex-1 flex flex-col min-w-0 overflow-hidden">
      <div ref={panelAreaRef} className="flex-1 flex overflow-hidden relative">

        {/* Center column */}
        <div ref={centerColRef} className="flex flex-col flex-1 min-w-0 relative">
          <SlotRenderer slotIndex={0} slots={slots} splitRatio={centerSplit} dragActive={dragActive} dragSourceSlot={dragSourceSlot} slotRefs={slotRefs} contentProps={props} onDragStart={handleDragStart} />
          {hasCenterTop && hasCenterBottom && (
            <VerticalSplitHandle containerRef={centerColRef} ratio={centerSplit} onRatioChange={setCenterSplit} />
          )}
          <SlotRenderer slotIndex={1} slots={slots} splitRatio={centerSplit} dragActive={dragActive} dragSourceSlot={dragSourceSlot} slotRefs={slotRefs} contentProps={props} onDragStart={handleDragStart} />
          <ColumnCompass active={centerCompassActive} colSlots={[slots[0], slots[1]]} onDirChange={handleDirChange} />
          {centerCompassActive && compassDir && compassDir !== 'center' && <DropPreview dir={compassDir} />}
        </div>

        {/* Right column */}
        {hasRightColumn && (
          <>
            <ColumnSplitHandle width={rightColumnWidth} onWidthChange={setRightColumnWidth} />
            <div ref={rightColRef} className="flex flex-col shrink-0 relative" style={{ width: rightColumnWidth }}>
              <SlotRenderer slotIndex={2} slots={slots} splitRatio={rightSplit} dragActive={dragActive} dragSourceSlot={dragSourceSlot} slotRefs={slotRefs} contentProps={props} onDragStart={handleDragStart} />
              {hasRightTop && hasRightBottom && (
                <VerticalSplitHandle containerRef={rightColRef} ratio={rightSplit} onRatioChange={setRightSplit} />
              )}
              <SlotRenderer slotIndex={3} slots={slots} splitRatio={rightSplit} dragActive={dragActive} dragSourceSlot={dragSourceSlot} slotRefs={slotRefs} contentProps={props} onDragStart={handleDragStart} />
              <ColumnCompass active={rightCompassActive} colSlots={[slots[2], slots[3]]} onDirChange={handleDirChange} />
              {rightCompassActive && compassDir && compassDir !== 'center' && <DropPreview dir={compassDir} />}
            </div>
          </>
        )}

        {/* Ghost icon */}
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
      <BottomBar />
    </div>
  )
}

// ─── Slot Renderer ───

interface SlotRendererProps {
  slotIndex: SlotIndex
  slots: [string | null, string | null, string | null, string | null]
  splitRatio: number
  dragActive: boolean
  dragSourceSlot: SlotIndex | null
  slotRefs: React.RefObject<Map<SlotIndex, HTMLDivElement>>
  contentProps: WorkspacePanelContentProps
  onDragStart: (panelId: string, slot: SlotIndex, e: React.PointerEvent) => void
}

const SlotRenderer = memo(function SlotRenderer({
  slotIndex, slots, splitRatio, dragActive, dragSourceSlot,
  slotRefs, contentProps, onDragStart,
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
        isDragOver={false}
        isDragging={dragActive && dragSourceSlot === slotIndex}
      >
        {def.renderContent(contentProps)}
      </PanelWindow>
    </div>
  )
})
