import { memo } from 'react'
import type { Block } from '@/types/knowledge'
import type { BlockRendererProps } from '../core/types'
import { BlockContainer } from './BlockContainer'

/**
 * 递归渲染 Block[] 物理树
 */
const BlockTreeRenderer = memo(function BlockTreeRenderer({
  blocks,
  ...props
}: { blocks: Block[] } & BlockRendererProps) {
  return (
    <div className="wem-block-tree">
      {blocks.map((block) => (
        <BlockContainer key={block.block_id} block={block} {...props} />
      ))}
    </div>
  )
})

export { BlockTreeRenderer }
