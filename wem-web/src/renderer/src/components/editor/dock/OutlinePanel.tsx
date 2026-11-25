/**
 * 大全面板：当前文档的标题块按级别缩进列出来，点一项请编辑器停到那个块上。
 * 编号用的是编辑器正文里那套算法，也只在编辑器开了标题编号时才显示；高亮的是光标所在的那一节。
 */
import { useMemo } from 'react'
import { EditorTocContent, type TocItem } from '@/components/editor/components/EditorToc'
import { headingLevel } from '@/components/editor/core/node'
import { goTo, useEditorSession } from '@/components/editor/core/session'
import { computeHeadingNumbers } from '@/components/editor/contexts/HeadingNumbering'
import { useSettingsStore } from '@/stores/settingsStore'
import type { BlockNode } from '@/types/knowledge'

interface Outline {
  items: TocItem[]
  /** 光标所在的那一节的标题块；光标在第一个标题之前或是没打开文档时为空。 */
  activeId: string | undefined
}

/** 标题的正文存的是行内 Markdown，大纲里只要文字。 */
function plainText(markdown: string): string {
  return markdown
    .replace(/`([^`]+)`/g, '$1')
    .replace(/\*\*([^*]+)\*\*/g, '$1')
    .replace(/\*([^*]+)\*/g, '$1')
    .replace(/==([^=]+)==/g, '$1')
    .replace(/\+\+([^+]+)\+\+/g, '$1')
    .replace(/\s+/g, ' ')
    .trim()
}

/** 标题按出现顺序列成大纲；编号对整棵树算一次，子块接着上面的编号往下数。 */
function collectOutline(blocks: BlockNode[], focusBlockId: string | null, numbered: boolean): Outline {
  const outline: Outline = { items: [], activeId: undefined }
  const numbers = numbered ? computeHeadingNumbers(blocks) : null
  // section 是当前所在的标题块，往下传给子块
  const walk = (blocks: BlockNode[], section: string | undefined) => {
    for (const block of blocks) {
      const current = block.type === 'heading' ? block.id : section
      if (block.type === 'heading') {
        const number = numbers?.get(block.id)
        const text = plainText(block.content ?? '') || '（空标题）'
        outline.items.push({ id: block.id, level: headingLevel(block), text: number ? `${number} ${text}` : text })
      }
      if (block.id === focusBlockId) outline.activeId = current
      if (block.children.length > 0) walk(block.children, current)
    }
  }
  walk(blocks, undefined)
  return outline
}

export function OutlinePanel() {
  const docId = useEditorSession((s) => s.docId)
  const workspace = useEditorSession((s) => s.workspace)
  const tree = useEditorSession((s) => s.tree)
  const focusBlockId = useEditorSession((s) => s.focusBlockId)
  const numbered = useSettingsStore((s) => s.settings.editor.headingNumbering)

  const { items, activeId } = useMemo(
    () => collectOutline(tree, focusBlockId, numbered),
    [tree, focusBlockId, numbered],
  )

  if (!docId || !workspace) {
    return <p className="px-3 py-4 text-center text-xs text-muted-foreground">没有打开的文档</p>
  }
  return <EditorTocContent items={items} activeHeadingId={activeId} onHeadingClick={(id) => goTo(workspace, docId, id)} />
}
