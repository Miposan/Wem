/**
 * 编辑器和面板之间传当前文档的状态。
 *
 * 编辑器把打开的文档写进来，停靠面板从这里读。面板要跳到某个块也经由这里：先用自己的
 * 办法打开那一篇，再写下要停的块，编辑器拿到树之后滚过去、聚焦。
 */
import { create } from 'zustand'
import type { BlockNode } from '@/types/knowledge'

interface EditorSession {
  /** 打开的文档。没有打开的是 null。 */
  docId: string | null
  /** 它所在的工作空间。没有打开的是 null。 */
  workspace: string | null
  title: string
  /** 文档根下的块。 */
  tree: BlockNode[]
  /** 光标所在的块。 */
  focusBlockId: string | null
  /** 要跳过去停下的块。 */
  target: { workspace: string; docId: string; blockId: string | null } | null
}

export const useEditorSession = create<EditorSession>(() => ({
  docId: null,
  workspace: null,
  title: '',
  tree: [],
  focusBlockId: null,
  target: null,
}))

/** 请求停到某一篇文档的某个块上。blockId 不给就停在开头。 */
export function goTo(workspace: string, docId: string, blockId: string | null = null): void {
  useEditorSession.setState({ target: { workspace, docId, blockId } })
}

/** 编辑器到位之后调用，请求作废。 */
export function clearTarget(): void {
  useEditorSession.setState({ target: null })
}