import { useCallback, useEffect, useState } from 'react'
import { SidebarSlot } from '@/components/layout/SidebarSlot'
import { ActivityBar } from '@/components/layout/ActivityBar'
import { CommandPalette } from '@/components/CommandPalette'
import { useTabStore } from '@/stores/tabStore'
import { useLayoutStore } from '@/stores/layoutStore'
import { useSettingsStore } from '@/stores/settingsStore'
import { TooltipProvider } from '@/components/ui/tooltip'
import { ThemeProvider } from '@/theme'
import { WorkspaceLayout } from '@/components/workspace'

function AppInner() {
  const activeTabId = useTabStore(s => s.activeTabId)
  const openTab = useTabStore(s => s.openTab)
  const switchTab = useTabStore(s => s.switchTab)
  const panels = useLayoutStore(s => s.panels)
  const hasLeft = panels.some(p => p.slot === 'left')
  const [cmdOpen, setCmdOpen] = useState(false)

  const handleNavigate = useCallback(
    (id: string, title: string, icon: string) => {
      openTab({ id, title, icon, type: 'document' })
    },
    [openTab],
  )

  // Cmd/Ctrl+K → 命令面板
  useEffect(() => {
    const handler = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key === 'k') {
        e.preventDefault()
        setCmdOpen(v => !v)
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

  // 启动时从后端拉取设置（后端优先 + localStorage 缓存）
  const loadRemote = useSettingsStore(s => s.loadRemote)
  useEffect(() => { loadRemote() }, [loadRemote])

  const setActiveDocId = useCallback((id: string | null) => {
    if (id) switchTab(id)
  }, [switchTab])

  const sidebarContentProps = {
    activeDocId: activeTabId,
    setActiveDocId,
  }

  return (
    <div className="flex h-screen overflow-hidden bg-background text-foreground">
      {hasLeft && <ActivityBar side="left" />}
      {hasLeft && <SidebarSlot side="left" {...sidebarContentProps} />}
      <WorkspaceLayout activeDocId={activeTabId} onNavigate={handleNavigate} />
      <CommandPalette
        open={cmdOpen}
        onClose={() => setCmdOpen(false)}
        onActiveChange={setActiveDocId}
      />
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
