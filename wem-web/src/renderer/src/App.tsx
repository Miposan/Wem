import { useCallback, useEffect, useState } from 'react'
import { SidebarSlot } from '@/components/layout/SidebarSlot'
import { ActivityBar } from '@/components/layout/ActivityBar'
import { WorkspaceBar } from '@/components/layout/WorkspaceBar'
import { CommandPalette } from '@/components/CommandPalette'
import { useTabStore } from '@/stores/tabStore'
import { useLayoutStore } from '@/stores/layoutStore'
import { useSettingsStore } from '@/stores/settingsStore'
import { TooltipProvider } from '@/components/ui/tooltip'
import { ThemeProvider } from '@/theme'
import { EditorArea } from '@/components/workspace'
import { loadPluginsFromMain } from '@/plugins'

function AppInner() {
  const groups = useTabStore((s) => s.groups)
  const activeGroupId = useTabStore((s) => s.activeGroupId)
  const switchTab = useTabStore((s) => s.switchTab)
  const panels = useLayoutStore((s) => s.panels)
  const hasLeft = panels.some((p) => p.slot === 'left')
  const [cmdOpen, setCmdOpen] = useState(false)

  // 激活的 document tab id（左侧文档树高亮用）
  const activeGroup = groups.find((g) => g.id === activeGroupId)
  const activeTab = activeGroup?.tabs.find((t) => t.id === activeGroup?.activeTabId)
  const activeDocId = activeTab?.type === 'document' ? activeTab.id : null

  // Cmd/Ctrl+K → 命令面板
  useEffect(() => {
    const handler = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key === 'k') {
        e.preventDefault()
        setCmdOpen((v) => !v)
      }
    }
    window.addEventListener('keydown', handler)
    return () => window.removeEventListener('keydown', handler)
  }, [])

  useEffect(() => {
    const handler = (e: Event) => {
      const { id } = (e as CustomEvent).detail
      switchTab(id)
    }
    window.addEventListener('wem:navigate-doc', handler)
    return () => window.removeEventListener('wem:navigate-doc', handler)
  }, [switchTab])

  const loadRemote = useSettingsStore((s) => s.loadRemote)
  useEffect(() => {
    loadRemote()
    // 加载桌面端插件（Electron main 扫描 ~/.wem/plugins/ 后送来）
    const load = async () => {
      const plugins = await window.electronFS?.getPlugins?.()
      if (plugins && plugins.length > 0) {
        await loadPluginsFromMain(plugins)
      }
    }
    void load()
  }, [loadRemote])

  const setActiveDocId = useCallback(
    (id: string | null) => {
      if (id) switchTab(id)
    },
    [switchTab],
  )

  const sidebarContentProps = { activeDocId, setActiveDocId }

  return (
    <div className="flex flex-col h-screen overflow-hidden bg-background text-foreground">
      <WorkspaceBar />
      <div className="flex flex-1 min-h-0">
        {hasLeft && <ActivityBar side="left" />}
        {hasLeft && <SidebarSlot side="left" {...sidebarContentProps} />}
        <EditorArea />
      </div>
      <CommandPalette open={cmdOpen} onClose={() => setCmdOpen(false)} />
    </div>
  )
}

function App() {
  return (
    <ThemeProvider>
      <TooltipProvider>
        <AppInner />
      </TooltipProvider>
    </ThemeProvider>
  )
}

export default App
