/**
 * panelRegistry — 面板注册表（只保留 file-tree 文档树）
 *
 * 老 panel（explorer/search/tags/copilot）已移 _archive/，待按新架构重做。
 */

import type { ComponentType } from 'react'
import { Files } from 'lucide-react'
import { Sidebar } from './Sidebar'

export type PanelType = 'file-tree'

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

function FileTreeContent(props: PanelContentProps) {
  return <Sidebar activeId={props.activeDocId} onActiveChange={props.setActiveDocId} />
}

const registryMap = {
  'file-tree': {
    type: 'file-tree' as const,
    title: '文档',
    icon: Files,
    render: FileTreeContent,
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
