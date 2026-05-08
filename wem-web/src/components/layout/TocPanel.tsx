/**
 * TocPanel — 文档目录工具
 *
 * 从编辑器的 heading 块中提取标题结构。
 * TocItem 类型和 extractTocItems 被多处引用。
 */

import type { BlockNode } from '@/types/api'

export interface TocItem {
  id: string
  level: number
  text: string
}

/** 从块树中提取所有 heading，返回扁平列表 */
export function extractTocItems(tree: BlockNode[]): TocItem[] {
  const items: TocItem[] = []

  function walk(nodes: BlockNode[]) {
    for (const node of nodes) {
      if (node.block_type.type === 'heading') {
        const level = (node.block_type as { level: number }).level
        const text = node.content?.replace(/<[^>]*>/g, '').trim() || '无标题'
        items.push({ id: node.id, level, text })
      }
      if (node.children.length > 0) {
        walk(node.children)
      }
    }
  }

  walk(tree)
  return items
}
