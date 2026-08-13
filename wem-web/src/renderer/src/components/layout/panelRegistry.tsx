/**
 * panelRegistry — 侧边栏面板注册表
 *
 * 左侧侧边栏（ActivityBar + SidebarSlot）的面板定义集中在此。
 * 两个面板：
 *   - files：工作空间本地目录树（projectStore.dir 为根）
 *   - documents：知识库文档树（SQLite documents）
 *
 * 老 panel（explorer/search/tags/copilot）已移 _archive/，待按新架构重做。
 */

import type { ComponentType } from 'react'
import { FileText, FolderTree } from 'lucide-react'
import { Sidebar } from './Sidebar'
import { FileTree } from './FileTree'

export type PanelType = 'files' | 'documents'

export interface PanelContentProps {
  activeDocId: string | null
  setActiveDocId: (id: string | null) => void
}

export interface PanelDefinition {
  type: PanelType
  title: string
  icon: ComponentType<{ className?: string }>
  render: ComponentType<PanelContentProps>
  defaultSlot: 'left' | 'right'
}

/** 文件面板：工作空间本地目录（自身读 projectStore，不依赖 contentProps） */
function FilesContent() {
  return <FileTree />
}

/** 文档面板：知识库文档树 */
function DocumentsContent(props: PanelContentProps) {
  return <Sidebar activeId={props.activeDocId} onActiveChange={props.setActiveDocId} />
}

const registryMap = {
  files: {
    type: 'files' as const,
    title: '文件',
    icon: FolderTree,
    render: FilesContent,
    defaultSlot: 'left' as const,
  },
  documents: {
    type: 'documents' as const,
    title: '文档',
    icon: FileText,
    render: DocumentsContent,
    defaultSlot: 'left' as const,
  },
} satisfies Record<PanelType, PanelDefinition>

export const PANEL_REGISTRY = registryMap

export function getPanelDefinition(type: string): PanelDefinition | undefined {
  return registryMap[type as PanelType]
}

export function getRegisteredPanelTypes(): PanelType[] {
  return Object.keys(registryMap) as PanelType[]
}
