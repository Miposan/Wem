/**
 * panelRegistry — 面板注册表
 *
 * 所有面板的静态定义集中在此：类型、图标、标题、渲染组件、所属侧边栏。
 */

import type { ComponentType } from 'react'
import { Files, Search, Tags, FolderSearch } from 'lucide-react'
import { Sidebar } from './Sidebar'
import { SearchPanel } from './SearchPanel'
import { TagsPanel } from './TagsPanel'
import { ExplorerPanel } from './ExplorerPanel'

// ─── 面板类型联合 ───

export type PanelType = 'file-tree' | 'search' | 'tags' | 'explorer'

// ─── 面板注册类型 ───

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

// ─── 面板内容组件 ───

function FileTreeContent(props: PanelContentProps) {
  return <Sidebar activeId={props.activeDocId} onActiveChange={props.setActiveDocId} />
}

function ExplorerContent(_props: PanelContentProps) {
  return <ExplorerPanel />
}

function SearchContent(_props: PanelContentProps) {
  return <SearchPanel />
}

function TagsContent(props: PanelContentProps) {
  return <TagsPanel setActiveDocId={props.setActiveDocId} />
}

// ─── 注册表 ───

const registryMap = {
  'file-tree': { type: 'file-tree' as const, title: '文件', icon: Files, render: FileTreeContent, defaultSlot: 'left' as const },
  'explorer':  { type: 'explorer' as const,  title: '资源管理器', icon: FolderSearch, render: ExplorerContent, defaultSlot: 'left' as const },
  'search':    { type: 'search' as const,    title: '搜索', icon: Search, render: SearchContent,    defaultSlot: 'left' as const },
  'tags':      { type: 'tags' as const,      title: '标签', icon: Tags,   render: TagsContent,      defaultSlot: 'left' as const },
} satisfies Record<PanelType, PanelDefinition>

export const PANEL_REGISTRY = registryMap

export function getPanelDefinition(type: string): PanelDefinition | undefined {
  return registryMap[type as PanelType]
}

export function getRegisteredPanelTypes(): PanelType[] {
  return Object.keys(registryMap) as PanelType[]
}
