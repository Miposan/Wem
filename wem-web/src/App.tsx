import { useCallback, useEffect } from 'react'
import { SidebarSlot } from '@/components/layout/SidebarSlot'
import { ActivityBar } from '@/components/layout/ActivityBar'
import { TabProvider, useTabStore } from '@/stores/tabStore'
import { LayoutProvider, useLayoutStore } from '@/stores/layoutStore'
import { WorkspaceProvider } from '@/stores/workspaceStore'
import { SettingsProvider } from '@/stores/settingsStore'
import { TooltipProvider } from '@/components/ui/tooltip'
import { ThemeProvider } from '@/theme'
import { WorkspaceLayout } from '@/components/workspace'

function AppInner() {
  const activeTabId = useTabStore(s => s.activeTabId)
  const openTab = useTabStore(s => s.openTab)
  const switchTab = useTabStore(s => s.switchTab)
  const panels = useLayoutStore(s => s.panels)
  const hasLeft = panels.some(p => p.slot === 'left')

  const handleNavigate = useCallback(
    (id: string, title: string, icon: string) => {
      openTab({ id, title, icon })
    },
    [openTab],
  )

  useEffect(() => {
    const handler = (e: Event) => {
      const { id } = (e as CustomEvent).detail
      switchTab(id)
    }
    window.addEventListener('wem:navigate-doc', handler)
    return () => window.removeEventListener('wem:navigate-doc', handler)
  }, [switchTab])

  const sidebarContentProps = {
    activeDocId: activeTabId,
    setActiveDocId: useCallback((id: string | null) => {
      if (id) switchTab(id)
    }, [switchTab]),
  }

  return (
    <div className="flex h-screen overflow-hidden bg-background text-foreground">
      {hasLeft && <ActivityBar side="left" />}
      {hasLeft && <SidebarSlot side="left" {...sidebarContentProps} />}
      <WorkspaceLayout activeDocId={activeTabId} onNavigate={handleNavigate} />
    </div>
  )
}

function App() {
  return (
    <ThemeProvider>
      <LayoutProvider>
        <TabProvider>
          <SettingsProvider>
            <WorkspaceProvider>
              <TooltipProvider>
                <AppInner />
              </TooltipProvider>
            </WorkspaceProvider>
          </SettingsProvider>
        </TabProvider>
      </LayoutProvider>
    </ThemeProvider>
  )
}

export default App
