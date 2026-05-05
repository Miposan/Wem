/**
 * panelRegistry — 面板注册表
 *
 * 所有面板的静态定义集中在此：类型、图标、标题、渲染组件、所属侧边栏。
 */

import type { ComponentType } from 'react'
import { Files, Search, Tags, List, Link2, Bot } from 'lucide-react'
import type { TocItem } from './TocPanel'
import { Sidebar } from './Sidebar'
import { TocPanel } from './TocPanel'
import { CopilotPanel } from './CopilotPanel'
import { SearchPanel } from './SearchPanel'
import { TagsPanel } from './TagsPanel'

// ─── 面板类型联合 ───

export type PanelType = 'file-tree' | 'search' | 'tags' | 'toc' | 'backlinks' | 'copilot'

// ─── 面板注册类型 ───

export interface PanelContentProps {
  tocItems: TocItem[]
  activeHeadingId?: string
  activeDocId: string | null
  setActiveDocId: (id: string | null) => void
  onTocHeadingClick: (blockId: string) => void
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

function SearchContent(_props: PanelContentProps) {
  return <SearchPanel />
}

function TagsContent(props: PanelContentProps) {
  return <TagsPanel activeDocId={props.activeDocId} setActiveDocId={props.setActiveDocId} />
}

function TocContent(props: PanelContentProps) {
  return <TocPanel items={props.tocItems} activeHeadingId={props.activeHeadingId} onHeadingClick={props.onTocHeadingClick} />
}

function BacklinksContent(_props: PanelContentProps) {
  return (
    <div className="p-4 text-sm text-muted-foreground">
      <p className="mb-2 font-medium">反向链接</p>
      <p className="text-xs">实现双向链接后，这里会显示引用当前文档的其他文档。</p>
    </div>
  )
}

function CopilotContent(_props: PanelContentProps) {
  return <CopilotPanel />
}

// ─── 注册表 ───

const registryMap = {
  'file-tree': { type: 'file-tree' as const, title: '文件', icon: Files, render: FileTreeContent, defaultSlot: 'left' as const },
  'search':    { type: 'search' as const,    title: '搜索', icon: Search, render: SearchContent,    defaultSlot: 'left' as const },
  'tags':      { type: 'tags' as const,      title: '标签', icon: Tags,   render: TagsContent,      defaultSlot: 'left' as const },
  'toc':       { type: 'toc' as const,       title: '大纲', icon: List,   render: TocContent,       defaultSlot: 'right' as const },
  'backlinks': { type: 'backlinks' as const, title: '反链', icon: Link2,  render: BacklinksContent, defaultSlot: 'right' as const },
  'copilot':   { type: 'copilot' as const,   title: 'Copilot', icon: Bot, render: CopilotContent, defaultSlot: 'right' as const },
} satisfies Record<PanelType, PanelDefinition>

export const PANEL_REGISTRY = registryMap

export function getPanelDefinition(type: string): PanelDefinition | undefined {
  return registryMap[type as PanelType]
}

export function getRegisteredPanelTypes(): PanelType[] {
  return Object.keys(registryMap) as PanelType[]
}

// ─── 面板内容渲染器 ───

interface PanelContentRendererProps extends PanelContentProps {
  panel: { type: string }
}

export function PanelContentRenderer({ panel, ...props }: PanelContentRendererProps) {
  const def = getPanelDefinition(panel.type)
  if (!def) {
    return <div className="p-4 text-sm text-muted-foreground">未知面板类型：{panel.type}</div>
  }
  const Render = def.render
  return <Render {...props} />
}
