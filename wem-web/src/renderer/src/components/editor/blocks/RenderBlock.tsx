/**
 * RenderBlock — 展示块：内容由前端画出来，图表、可交互的动画。
 *
 * content 是源码，props.renderer 说明由谁来画，props.height 是高度（像素）。
 * 现在只有一种渲染器：html。源码整段交给一个隔离的 iframe，里面可以跑脚本，
 * 但拿不到同源权限，碰不到编辑器和桌面接口。
 * 没写渲染器的块把源码原样显示出来，点「编辑」可以改。
 */
import { useState } from 'react'
import type { BlockNode } from '@/types/knowledge'
import type { BlockRendererProps } from '../core/types'

interface RenderBlockProps extends BlockRendererProps {
  block: BlockNode
}

const DEFAULT_HEIGHT = 240

export function RenderBlock({ block, readonly, onContentChange }: RenderBlockProps) {
  const source = block.content ?? ''
  const renderer = typeof block.props.renderer === 'string' ? block.props.renderer : ''
  const height =
    typeof block.props.height === 'number' && block.props.height > 0
      ? block.props.height
      : DEFAULT_HEIGHT

  const [editing, setEditing] = useState(false)
  const [draft, setDraft] = useState(source)
  const [draftFor, setDraftFor] = useState(source)
  // 源码被别处换了，编辑框里的草稿跟着换
  if (draftFor !== source) {
    setDraftFor(source)
    setDraft(source)
  }

  if (renderer === 'html') {
    return (
      <div className="my-2 overflow-hidden rounded-lg border border-border">
        <iframe
          title="展示块"
          className="block w-full"
          style={{ height }}
          sandbox="allow-scripts"
          srcDoc={source}
        />
      </div>
    )
  }

  const finish = () => {
    setEditing(false)
    if (draft !== source) onContentChange(block.id, draft)
  }

  return (
    <div className="my-2 overflow-hidden rounded-lg border border-border">
      <div className="flex items-center justify-between border-b border-border px-3 py-1 text-xs text-muted-foreground">
        <span>展示块，还没有指定渲染器，下面是源码</span>
        {!readonly && !editing && (
          <button className="underline" onClick={() => setEditing(true)}>
            编辑
          </button>
        )}
      </div>
      {editing ? (
        <textarea
          className="w-full resize-y bg-transparent p-3 font-mono text-sm outline-none"
          rows={Math.max(4, draft.split('\n').length)}
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          onBlur={finish}
          autoFocus
        />
      ) : (
        <pre className="overflow-x-auto whitespace-pre p-3 font-mono text-sm">
          {source || '（空的展示块）'}
        </pre>
      )}
    </div>
  )
}