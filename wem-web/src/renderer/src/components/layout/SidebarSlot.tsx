/**
 * SidebarSlot — 侧边栏面板区域
 *
 * 显示 ActivityBar 选中的活跃面板内容。
 * 支持折叠（隐藏）和宽度拖拽调整。
 */

import { useCallback, useRef } from 'react'
import { useLayoutStore, type SlotPosition } from '@/stores/layoutStore'
import { usePluginStore } from '@/stores/pluginStore'
import { getPanelDefinition } from './panelRegistry'
import type { PanelContentProps } from './panelRegistry'
import { useResize } from '@/hooks/useResize'
import { PluginPanel } from '@/plugins/PluginPanel'

interface SidebarSlotProps extends PanelContentProps {
  side: SlotPosition
}

export function SidebarSlot({ side, ...contentProps }: SidebarSlotProps) {
  const panels = useLayoutStore(s => s.panels)
  const sidebar = useLayoutStore(s => s.sidebars[side])
  const setSidebarSize = useLayoutStore(s => s.setSidebarSize)
  const slotRef = useRef<HTMLDivElement>(null)

  const handleResizeStart = useResize({
    direction: 'horizontal',
    getInitial: (e) => e.clientX,
    getSize: () => sidebar.size,
    compute: (startSize, dx) => {
      const newSize = side === 'left' ? startSize + dx : startSize - dx
      return Math.max(180, newSize)
    },
    onMove: useCallback((size: number) => {
      if (slotRef.current) slotRef.current.style.width = `${size}px`
    }, []),
    onEnd: useCallback((size: number) => {
      setSidebarSize(side, size)
    }, [setSidebarSize, side]),
  })

  // 折叠状态 — 不渲染
  if (sidebar.collapsed || !sidebar.activeTab) {
    return null
  }

  // 插件面板：activeTab 是 plugin:<name>:<panelId> 形态
  if (sidebar.activeTab.startsWith('plugin:')) {
    const panelId = sidebar.activeTab
    const pluginPanel = usePluginStore.getState().panels.find((p) => p.panelId === panelId)
    // 标题从 manifest 声明读（面板实现未注册时也有标题）
    const segs = panelId.split(':')
    const manifest = usePluginStore.getState().manifests.find((m) => m.name === segs[1])
    const title =
      pluginPanel?.config.title ?? manifest?.panels?.find((p) => `plugin:${manifest.name}:${p.id}` === panelId)?.title ?? panelId
    return (
      <div
        ref={slotRef}
        className="relative h-full shrink-0 bg-sidebar flex flex-col border-border/30"
        style={{ width: `${sidebar.size}px` }}
      >
        <div className="flex items-center px-2 h-8 shrink-0 text-xs font-medium text-muted-foreground/70 select-none uppercase tracking-wide">
          {title}
        </div>
        <div className="flex-1 overflow-y-auto overflow-x-hidden">
          {pluginPanel
            ? <PluginPanel config={pluginPanel.config} pluginName={pluginPanel.pluginName} />
            : <div className="p-3 text-xs text-muted-foreground">面板加载中…</div>}
        </div>
        <div
          className={`absolute top-0 bottom-0 w-1 cursor-col-resize hover:bg-primary/30 transition-colors z-10 ${side === 'left' ? 'right-0' : 'left-0'}`}
          onMouseDown={handleResizeStart}
        />
      </div>
    )
  }

  // 内置面板
  const activePanel = panels.filter(p => p.slot === side).sort((a, b) => a.order - b.order).find(p => p.id === sidebar.activeTab)
  if (!activePanel) return null

  const def = getPanelDefinition(activePanel.type)
  if (!def) return null

  const Panel = def.render

  return (
    <div
      ref={slotRef}
      className="relative h-full shrink-0 bg-sidebar flex flex-col border-border/30"
      style={{ width: `${sidebar.size}px` }}
    >
      {/* 面板标题 */}
      <div className="flex items-center px-2 h-8 shrink-0 text-xs font-medium text-muted-foreground/70 select-none uppercase tracking-wide">
        {def.title}
      </div>

      {/* 面板内容 */}
      <div className="flex-1 overflow-y-auto overflow-x-hidden">
        <Panel {...contentProps} />
      </div>

      {/* 宽度调整手柄 */}
      <div
        className={`absolute top-0 bottom-0 w-1 cursor-col-resize hover:bg-primary/30 transition-colors z-10 ${side === 'left' ? 'right-0' : 'left-0'}`}
        onMouseDown={handleResizeStart}
      />
    </div>
  )
}
