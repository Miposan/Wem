/**
 * ActivityBar — VS Code 风格活动栏
 *
 * 固定在侧边的窄栏（48px），永远可见。
 * - 内置面板：显示属于该侧的图标，点击切换侧边栏 activeTab（再次点击折叠）
 * - 插件入口：来自 manifest 贡献点（panels 侧边栏面板 / pages 主区域页面），
 *   未加载也显示图标；点击时按需加载插件，面板切侧栏、页面开主区域 tab
 * - 图标可拖拽到对侧 ActivityBar 来移动面板（内置面板）
 * - 左侧底部显示设置按钮
 */

import { useState, useCallback } from 'react'
import { Settings, Sparkles } from 'lucide-react'
import { useLayoutStore, type SlotPosition } from '@/stores/layoutStore'
import { useTabStore, AGENT_TAB } from '@/stores/tabStore'
import { usePluginStore } from '@/stores/pluginStore'
import { ensurePluginLoaded, openPluginPage, pluginPageTabId } from '@/plugins/host'
import { useAgentStore } from '@/stores/agentStore'
import { getPanelDefinition } from './panelRegistry'
import { SettingsDialog } from '@/components/settings/SettingsDialog'

// ─── Props ───

export interface ActivityBarProps {
  side: SlotPosition
}

// ─── 单个图标按钮（拖拽源） ───

function ActivityIcon({
  panelId,
  panelType,
  side,
  isActive,
  onClick,
  dragging,
  onDragStart,
  onDragEnd,
}: {
  panelId: string
  panelType: string
  side: SlotPosition
  isActive: boolean
  onClick: () => void
  dragging: boolean
  onDragStart: () => void
  onDragEnd: () => void
}) {
  const def = getPanelDefinition(panelType)
  const Icon = def?.icon
  const title = def?.title ?? panelId

  const handleDragStart = useCallback(
    (e: React.DragEvent) => {
      e.dataTransfer.effectAllowed = 'move'
      e.dataTransfer.setData('application/wem-panel', panelId)
      e.dataTransfer.setData('application/wem-panel-source', side)
      onDragStart()
    },
    [onDragStart, panelId, side],
  )

  const indicatorSide = side === 'left' ? 'left-0' : 'right-0'

  return (
    <button
      type="button"
      title={title}
      aria-label={title}
      aria-pressed={isActive}
      draggable
      onClick={onClick}
      onDragStart={handleDragStart}
      onDragEnd={onDragEnd}
      className={`
        group relative flex items-center justify-center h-10 w-10 rounded-md p-0
        border-none bg-transparent cursor-pointer outline-none
        transition-[background-color,color,opacity] duration-100
        ${isActive
          ? 'text-foreground'
          : 'text-muted-foreground/60 hover:text-muted-foreground hover:bg-accent/50'
        }
        ${dragging ? 'opacity-40' : 'opacity-100'}
        focus-visible:ring-2 focus-visible:ring-ring
      `}
    >
      {/* active 指示条 */}
      <span
        className={`
          absolute ${indicatorSide} top-1/2 -translate-y-1/2 w-[3px] h-4 rounded-full
          bg-foreground/70 transition-opacity
          ${isActive ? 'opacity-100' : 'opacity-0'}
        `}
      />
      {Icon && <Icon className="h-5 w-5 shrink-0 pointer-events-none" />}
    </button>
  )
}

// ─── 插件入口图标（面板 + 页面，manifest 声明，点击按需加载） ───

function PluginEntryIcon({
  title,
  icon,
  isActive,
  onClick,
}: {
  title: string
  icon?: string
  isActive: boolean
  onClick: () => void
}) {
  return (
    <button
      type="button"
      title={title}
      aria-label={title}
      aria-pressed={isActive}
      onClick={onClick}
      className={`
        flex items-center justify-center h-10 w-10 rounded-lg border-none bg-transparent
        cursor-pointer outline-none transition-[background-color,color] duration-150
        focus-visible:ring-2 focus-visible:ring-ring
        ${isActive
          ? 'text-foreground bg-accent/60'
          : 'text-muted-foreground/50 hover:text-muted-foreground hover:bg-accent/40'}
      `}
    >
      <span className="text-sm font-medium">{icon ?? title.slice(0, 2)}</span>
    </button>
  )
}

// ─── 当前激活 tab id（插件页面入口的 active 判断用）────────────

function useActiveTabId(): string | null {
  const activeGroupId = useTabStore(s => s.activeGroupId)
  return useTabStore(s => s.groups.find(g => g.id === activeGroupId)?.activeTabId ?? null)
}

// ─── 活动栏组件（drop 目标） ───

export function ActivityBar({ side }: ActivityBarProps) {
  const panels = useLayoutStore(s => s.panels)
  const sidebar = useLayoutStore(s => s.sidebars[side])
  const setSidebarActiveTab = useLayoutStore(s => s.setSidebarActiveTab)
  const movePanel = useLayoutStore(s => s.movePanel)
  const sidePanels = panels.filter(p => p.slot === side).sort((a, b) => a.order - b.order)
  // 插件入口：manifest 贡献点（未加载也显示；面板进侧栏、页面开主区域 tab）
  const manifests = usePluginStore(s => s.manifests)
  const activeTabId = useActiveTabId()
  const [dragOver, setDragOver] = useState(false)
  const [draggingPanelId, setDraggingPanelId] = useState<string | null>(null)
  const [settingsOpen, setSettingsOpen] = useState(false)

  const handleDragOver = useCallback(
    (e: React.DragEvent) => {
      if (!e.dataTransfer.types.includes('application/wem-panel')) return
      e.preventDefault()
      e.dataTransfer.dropEffect = 'move'
      setDragOver(true)
    },
    [],
  )

  const handleDragLeave = useCallback((e: React.DragEvent) => {
    const rect = e.currentTarget.getBoundingClientRect()
    const { clientX, clientY } = e
    if (clientX < rect.left || clientX > rect.right || clientY < rect.top || clientY > rect.bottom) {
      setDragOver(false)
    }
  }, [])

  const handleDrop = useCallback(
    (e: React.DragEvent) => {
      e.preventDefault()
      setDragOver(false)
      const panelId = e.dataTransfer.getData('application/wem-panel')
      const source = e.dataTransfer.getData('application/wem-panel-source')
      if (panelId && source !== side) {
        movePanel(panelId, side)
      }
    },
    [movePanel, side],
  )

  // 插件面板入口点击：加载插件 + 切侧栏 tab（再点折叠）
  const handlePluginPanelClick = useCallback(
    (pluginName: string, pageId: string) => {
      const panelId = `plugin:${pluginName}:${pageId}`
      const active = sidebar.activeTab === panelId && !sidebar.collapsed
      if (active) {
        setSidebarActiveTab(side, null)
      } else {
        void ensurePluginLoaded(pluginName).then(() => {
          setSidebarActiveTab(side, panelId)
        })
      }
    },
    [sidebar.activeTab, sidebar.collapsed, setSidebarActiveTab, side],
  )

  // 插件页面入口点击：加载插件 + 打开主区域 tab
  const handlePluginPageClick = useCallback(
    (pluginName: string, pageId: string) => {
      void openPluginPage(pluginName, pageId)
    },
    [],
  )

  return (
    <div
      className={`
        relative h-full w-12 shrink-0 select-none flex flex-col items-center
        bg-sidebar transition-colors duration-150
        ${dragOver ? 'bg-accent' : ''}
      `}
      aria-label={side === 'left' ? '左侧活动栏' : '右侧活动栏'}
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
    >
      {/* 全局 AI 对话入口（仅左栏）：不绑项目的随手交互，与面板区
          隔开——面板是项目作用域，它是全局的 */}
      {side === 'left' && (
        <button
          type="button"
          title="AI 对话（全局）"
          aria-label="AI 对话（全局）"
          onClick={() => {
            void useAgentStore.getState().openGlobalSession()
            useTabStore.getState().openTab(AGENT_TAB)
          }}
          className={`
            flex items-center justify-center h-10 w-10 mb-2 rounded-md border-none
            bg-primary/10 cursor-pointer outline-none
            text-primary hover:bg-primary/20
            transition-[background-color] duration-100
            focus-visible:ring-2 focus-visible:ring-ring
          `}
        >
          <Sparkles className="h-5 w-5 shrink-0" />
        </button>
      )}

      {/* 内置面板图标列表 */}
      <div className="flex flex-col items-center gap-0.5 pt-1">
        {sidePanels.map((panel) => (
          <ActivityIcon
            key={panel.id}
            panelId={panel.id}
            panelType={panel.type}
            side={side}
            isActive={sidebar.activeTab === panel.id && !sidebar.collapsed}
            onClick={() => setSidebarActiveTab(side, panel.id)}
            dragging={draggingPanelId === panel.id}
            onDragStart={() => setDraggingPanelId(panel.id)}
            onDragEnd={() => {
              setDraggingPanelId(null)
              setDragOver(false)
            }}
          />
        ))}
      </div>

      {/* 插件入口（仅左侧；manifest 声明，点击才加载） */}
      {side === 'left' && manifests.map((m) => (
        <div key={m.name} className="flex flex-col items-center gap-0.5 pt-1">
          {m.panels?.map((p) => (
            <PluginEntryIcon
              key={p.id}
              title={p.title}
              icon={p.icon}
              isActive={sidebar.activeTab === `plugin:${m.name}:${p.id}` && !sidebar.collapsed}
              onClick={() => handlePluginPanelClick(m.name, p.id)}
            />
          ))}
          {m.pages?.map((p) => (
            <PluginEntryIcon
              key={p.id}
              title={p.title}
              icon={p.icon}
              isActive={activeTabId === pluginPageTabId(m.name, p.id)}
              onClick={() => handlePluginPageClick(m.name, p.id)}
            />
          ))}
        </div>
      ))}

      {/* 空侧占位 */}
      {sidePanels.length === 0 && (
        <div className="mt-2 h-10 w-10 rounded-lg border border-dashed border-border/80 opacity-60" aria-hidden="true" />
      )}

      {/* 底部：设置按钮（仅左侧） */}
      {side === 'left' && (
        <div className="mt-auto pb-2 flex flex-col items-center gap-0.5">
          <button
            type="button"
            title="设置"
            onClick={() => setSettingsOpen(true)}
            className="flex items-center justify-center h-10 w-10 rounded-lg
              text-muted-foreground/50 hover:text-muted-foreground hover:bg-accent/40
              border-none bg-transparent cursor-pointer outline-none
              transition-[background-color,color] duration-150
              focus-visible:ring-2 focus-visible:ring-ring"
          >
            <Settings className="h-5 w-5 shrink-0" />
          </button>
          <SettingsDialog open={settingsOpen} onOpenChange={setSettingsOpen} />
        </div>
      )}

      {/* Drop 指示器 */}
      {dragOver && (
        <div className="absolute inset-0 border-2 border-dashed border-primary/50 rounded pointer-events-none z-30" />
      )}
    </div>
  )
}
