/**
 * registry — Workspace 面板注册表
 *
 * 右侧弹性区域的面板定义集中在此。
 * 每个面板包含：id、图标、标题、内容渲染函数。
 */

import type { ComponentType, ReactNode } from 'react'
import { FileText, Bot, Link2 } from 'lucide-react'
import { TabBar } from '@/components/layout/TabBar'
import { useTabStore } from '@/stores/tabStore'
import EditorPage from '@/pages/EditorPage'
import { FileViewer } from '@/components/file-viewer/FileViewer'
import { CopilotPanel } from '@/components/layout/CopilotPanel'

export interface WorkspacePanelContentProps {
  activeDocId: string | null
  onNavigate: (id: string, title: string, icon: string) => void
}

export interface WorkspacePanelDef {
  id: string
  icon: ComponentType<{ className?: string }>
  title: string
  renderContent: (props: WorkspacePanelContentProps) => ReactNode
}

function DocumentContent({ activeDocId, onNavigate }: WorkspacePanelContentProps) {
  const activeTabId = useTabStore(s => s.activeTabId)
  const tabs = useTabStore(s => s.tabs)
  const activeTab = tabs.find(t => t.id === activeTabId)

  return (
    <div className="flex-1 flex flex-col min-w-0 min-h-0 overflow-hidden">
      <TabBar />
      {activeTab?.type === 'file' && activeTab.filePath ? (
        <FileViewer filePath={activeTab.filePath} />
      ) : (
        <EditorPage documentId={activeDocId} onNavigate={onNavigate} />
      )}
    </div>
  )
}

const registryMap: Record<string, WorkspacePanelDef> = {
  document: {
    id: 'document',
    icon: FileText,
    title: '文档',
    renderContent: (props) => <DocumentContent {...props} />,
  },
  copilot: {
    id: 'copilot',
    icon: Bot,
    title: 'Copilot',
    renderContent: () => <CopilotPanel />,
  },
  backlinks: {
    id: 'backlinks',
    icon: Link2,
    title: '反链',
    renderContent: () => (
      <div className="p-4 text-sm text-muted-foreground">
        <p className="mb-2 font-medium">反向链接</p>
        <p className="text-xs">实现双向链接后，这里会显示引用当前文档的其他文档。</p>
      </div>
    ),
  },
}

export function getWorkspacePanelDef(id: string): WorkspacePanelDef | undefined {
  return registryMap[id]
}

export function getWorkspacePanelDefs(): WorkspacePanelDef[] {
  return Object.values(registryMap)
}
