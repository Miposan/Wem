export interface TocItem { id: string; level: number; text: string }
/**
 * EditorTocContent — 大纲面板内容
 *
 * 纯内容渲染组件，面板外壳由 EditorDock 提供。
 */



interface EditorTocContentProps {
  items: TocItem[]
  activeHeadingId?: string
  onHeadingClick: (blockId: string) => void
}

export function EditorTocContent({ items, activeHeadingId, onHeadingClick }: EditorTocContentProps) {
  if (items.length === 0) {
    return (
      <div className="p-4 text-sm text-muted-foreground">
        暂无标题
      </div>
    )
  }

  return (
    <nav className="wem-toc-panel-nav">
      {items.map((item) => {
        const isActive = item.id === activeHeadingId
        const indent = Math.max(0, item.level - 1) * 12
        return (
          <button
            key={item.id}
            className={`wem-toc-panel-item${isActive ? ' active' : ''}`}
            style={{ paddingLeft: `${indent + 12}px` }}
            onClick={() => onHeadingClick(item.id)}
            title={item.text}
          >
            {item.text}
          </button>
        )
      })}
    </nav>
  )
}
