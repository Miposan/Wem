import { createContext, useContext } from 'react'
import type { Block } from '@/types/knowledge'
import { headingLevel } from '../core/blockTree'

/**
 * HeadingNumberingContext — 标题虚拟编号
 *
 * 提供一个 blockId → 编号字符串的只读映射。
 * 编号在渲染时实时计算，不持久化。
 */

const HeadingNumberingContext = createContext<ReadonlyMap<string, string> | null>(null)

export function useHeadingNumber(blockId: string): string | undefined {
  const map = useContext(HeadingNumberingContext)
  return map?.get(blockId)
}

export function HeadingNumberingProvider({
  map,
  children,
}: {
  map: ReadonlyMap<string, string> | null
  children: React.ReactNode
}) {
  return (
    <HeadingNumberingContext.Provider value={map}>
      {children}
    </HeadingNumberingContext.Provider>
  )
}

// ─── 编号计算 ───

/** 从 Block 物理树计算所有标题的虚拟编号 */
export function computeHeadingNumbers(blocks: Block[]): Map<string, string> {
  const map = new Map<string, string>()
  // counters[0] → H1, counters[1] → H2, ... counters[5] → H6
  const counters = [0, 0, 0, 0, 0, 0]

  walk(blocks, counters, map)
  return map
}

function walk(blocks: Block[], counters: number[], map: Map<string, string>) {
  for (const block of blocks) {
    if (block.block_type === 'heading') {
      const level = headingLevel(block)
      // 当前级别 +1，所有更深层级归零
      counters[level - 1]++
      for (let i = level; i < 6; i++) counters[i] = 0

      // 拼接编号：1 / 1.2 / 1.2.3
      const parts: string[] = []
      for (let i = 0; i < level; i++) {
        if (counters[i] > 0) parts.push(String(counters[i]))
      }
      map.set(block.block_id, parts.join('.'))
    }

    const kids = block.children ?? []
    if (kids.length > 0) {
      walk(kids, counters, map)
    }
  }
}
