/**
 * PanelWindow — 单个工作区面板窗口
 *
 * 标题栏（图标 + 标题 + 关闭按钮）+ 内容区。
 * 标题栏可拖拽以与其他面板交换位置。
 */

import { memo, type ComponentType, type ReactNode } from 'react'
import { X } from 'lucide-react'

interface PanelWindowProps {
  icon: ComponentType<{ className?: string }>
  title: string
  onClose: () => void
  onDragStart: (e: React.PointerEvent) => void
  isDragOver: boolean
  isDragging: boolean
  children: ReactNode
}

export const PanelWindow = memo(function PanelWindow({
  icon: Icon,
  title,
  onClose,
  onDragStart,
  isDragOver,
  isDragging,
  children,
}: PanelWindowProps) {
  return (
    <div
      className={`
        flex flex-col flex-1 min-h-0 rounded-tl-md
        transition-shadow duration-150
        ${isDragOver ? 'ring-2 ring-primary/40 ring-inset shadow-inner' : ''}
        ${isDragging ? 'opacity-40' : ''}
      `}
    >
      {/* Title bar */}
      <div
        className="flex items-center h-7 px-2 bg-sidebar/80 border-b border-border/40 shrink-0 cursor-grab select-none active:cursor-grabbing"
        onPointerDown={(e) => {
          if ((e.target as HTMLElement).closest('button')) return
          onDragStart(e)
        }}
      >
        <Icon className="h-3.5 w-3.5 mr-1.5 text-muted-foreground/70 shrink-0" />
        <span className="text-xs font-medium text-muted-foreground/80 truncate">{title}</span>
        <div className="flex-1" />
        <button
          className="p-0.5 rounded-sm hover:bg-accent/50 text-muted-foreground/40 hover:text-foreground transition-colors"
          onClick={(e) => { e.stopPropagation(); onClose() }}
          title="关闭面板"
        >
          <X className="h-3 w-3" />
        </button>
      </div>

      {/* Content */}
      <div className="flex-1 min-h-0 flex flex-col overflow-hidden">
        {children}
      </div>
    </div>
  )
})
