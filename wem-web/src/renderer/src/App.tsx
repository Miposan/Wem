import { useCallback, useEffect, useState } from 'react'
import { SidebarSlot } from '@/components/layout/SidebarSlot'
import { ActivityBar } from '@/components/layout/ActivityBar'
import { FolderBar } from '@/components/layout/FolderBar'
import { CommandPalette } from '@/components/CommandPalette'
import { useTabStore } from '@/stores/tabStore'
import { useLayoutStore } from '@/stores/layoutStore'
import { useWorkspaceStore } from '@/stores/workspaceStore'
import { useSettingsStore } from '@/stores/settingsStore'
import { TooltipProvider } from '@/components/ui/tooltip'
import { ThemeProvider } from '@/theme'
import { EditorArea } from '@/components/editor-area'
import { setManifests } from '@/plugins'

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

  // 工作空间列表是全局的：文档侧栏、命令面板、对话里的 @ 引用都要知道当前在哪一个工作空间里，
  // 所以在这里起一次，不等哪个面板挂载
  const initWorkspaces = useWorkspaceStore((s) => s.init)
  useEffect(() => {
    void initWorkspaces()
  }, [initWorkspaces])

  const loadRemote = useSettingsStore((s) => s.loadRemote)
  useEffect(() => {
    loadRemote()
    // 注册插件入口（manifest 贡献点：ActivityBar 图标 + 设置表单，代码零执行；
    // 点击入口时才经 plugins:getCode 按需加载）
    const register = async () => {
      const manifests = await window.electronFS?.getPlugins?.()
      if (manifests) setManifests(manifests)
    }
    void register()
  }, [loadRemote])

  // 热加载：插件目录变化时 main 重扫推送 manifest 列表，宿主自行比对
  useEffect(() => {
    const off = window.electronFS?.onPluginList?.((manifests) => setManifests(manifests as never[]))
    return () => off?.()
  }, [])

  const setActiveDocId = useCallback(
    (id: string | null) => {
      if (id) switchTab(id)
    },
    [switchTab],
  )

  const sidebarContentProps = { activeDocId, setActiveDocId }

  return (
    <div className="flex flex-col h-screen overflow-hidden bg-background text-foreground">
      <FolderBar />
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
