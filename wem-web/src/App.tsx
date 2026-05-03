import { useState, useCallback, useEffect } from 'react'
import { SidebarSlot } from '@/components/layout/SlotContainer'
import { ActivityBar } from '@/components/layout/ActivityBar'
import { type TocItem } from '@/components/layout'
import { TabProvider, useTabStore } from '@/stores/tabStore'
import { LayoutProvider, useLayoutStore } from '@/stores/layoutStore'
import { SettingsProvider } from '@/stores/settingsStore'
import { TooltipProvider } from '@/components/ui/tooltip'
import { ThemeProvider } from '@/theme'
import EditorPage from '@/pages/EditorPage'
import { TabBar } from '@/components/layout'

function AppInner() {
  const [tocItems, setTocItems] = useState<TocItem[]>([])
  const { activeTabId, openTab, switchTab } = useTabStore()
  const { getSlotPanels } = useLayoutStore()

  const handleTocHeadingClick = useCallback((blockId: string) => {
    const el = document.querySelector(`[data-block-id="${blockId}"]`)
    if (el) el.scrollIntoView({ behavior: 'smooth', block: 'center' })
  }, [])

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
    tocItems,
    activeDocId: activeTabId,
    setActiveDocId: useCallback((id: string | null) => {
      if (id) switchTab(id)
    }, [switchTab]),
    onTocHeadingClick: handleTocHeadingClick,
  }

  const hasLeft = getSlotPanels('left').length > 0
  const hasRight = getSlotPanels('right').length > 0

  return (
    <div className="flex h-screen overflow-hidden bg-background text-foreground">
      {/* Left Activity Bar */}
      {hasLeft && <ActivityBar side="left" />}

      {/* Left Sidebar */}
      {hasLeft && <SidebarSlot side="left" {...contentProps} />}

      {/* Center: Tab Bar + Editor */}
      <div className="flex-1 flex flex-col min-w-0">
        <TabBar />
        <EditorPage documentId={activeTabId} onTocItemsChange={setTocItems} onNavigate={handleNavigate} />
      </div>

      {/* Right Sidebar */}
      {hasRight && <SidebarSlot side="right" {...contentProps} />}

      {/* Right Activity Bar */}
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
