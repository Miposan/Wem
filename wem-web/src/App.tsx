import { useCallback, useEffect } from 'react'
import { SidebarSlot } from '@/components/layout/SlotContainer'
import { ActivityBar } from '@/components/layout/ActivityBar'
import { TabProvider, useTabStore } from '@/stores/tabStore'
import { LayoutProvider, useLayoutStore } from '@/stores/layoutStore'
import { SettingsProvider } from '@/stores/settingsStore'
import { TooltipProvider } from '@/components/ui/tooltip'
import { ThemeProvider } from '@/theme'
import EditorPage from '@/pages/EditorPage'
import { TabBar } from '@/components/layout'

function AppInner() {
  const { activeTabId, openTab, switchTab } = useTabStore()
  const { getSlotPanels } = useLayoutStore()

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

  const contentProps = {
    activeDocId: activeTabId,
    setActiveDocId: useCallback((id: string | null) => {
      if (id) switchTab(id)
    }, [switchTab]),
  }

  const hasLeft = getSlotPanels('left').length > 0
  const hasRight = getSlotPanels('right').length > 0

  return (
    <div className="flex h-screen overflow-hidden bg-background text-foreground">
      {hasLeft && <ActivityBar side="left" />}
      {hasLeft && <SidebarSlot side="left" {...contentProps} />}
      <div className="flex-1 flex flex-col min-w-0">
        <TabBar />
        <EditorPage documentId={activeTabId} onNavigate={handleNavigate} />
      </div>
      {hasRight && <SidebarSlot side="right" {...contentProps} />}
      {hasRight && <ActivityBar side="right" />}
    </div>
  )
}

function App() {
  return (
    <ThemeProvider>
      <LayoutProvider>
        <TabProvider>
          <SettingsProvider>
            <TooltipProvider>
              <AppInner />
            </TooltipProvider>
          </SettingsProvider>
        </TabProvider>
      </LayoutProvider>
    </ThemeProvider>
  )
}

export default App
