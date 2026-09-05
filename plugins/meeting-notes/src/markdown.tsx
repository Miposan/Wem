/**
 * Markdown — 纪要的极简 markdown 渲染
 *
 * 纪要是 agent 按固定提示词生成的受控 markdown（标题/列表/粗体/行内
 * 代码/分割线），先转义再做行级解析：连续的列表行归组渲染成一个
 * ul/ol，其余行各自成块。不引完整 md 库。
 */
import { Fragment, type ReactNode } from 'react'

/** 行内标记：行内代码、粗体（输入已转义） */
function inline(text: string): ReactNode[] {
  const parts = text.split(/(`[^`]+`|\*\*[^*]+\*\*)/g)
  return parts.map((p, i) => {
    if (p.startsWith('`') && p.endsWith('`') && p.length > 2) return <code key={i}>{p.slice(1, -1)}</code>
    if (p.startsWith('**') && p.endsWith('**') && p.length > 4) return <strong key={i}>{p.slice(2, -2)}</strong>
    return <Fragment key={i}>{p}</Fragment>
  })
}

const escapeHtml = (s: string) => s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')

export function Markdown({ src }: { src: string }) {
  const lines = escapeHtml(src).split('\n')
  const blocks: ReactNode[] = []
  let listItems: ReactNode[] = []
  let listKind: 'ul' | 'ol' | null = null
  let key = 0

  const flushList = () => {
    if (listKind && listItems.length > 0) {
      const items = listItems
      blocks.push(listKind === 'ul' ? <ul key={key++}>{items}</ul> : <ol key={key++}>{items}</ol>)
    }
    listItems = []
    listKind = null
  }

  for (const raw of lines) {
    const line = raw.trimEnd()
    const ulMatch = /^[-*]\s+(.*)$/.exec(line)
    const olMatch = /^(\d+)\.\s+(.*)$/.exec(line)
    if (ulMatch) {
      if (listKind !== 'ul') { flushList(); listKind = 'ul' }
      listItems.push(<li key={key++}>{inline(ulMatch[1])}</li>)
    } else if (olMatch) {
      if (listKind !== 'ol') { flushList(); listKind = 'ol' }
      listItems.push(<li key={key++}>{inline(olMatch[2])}</li>)
    } else {
      flushList()
      if (/^###\s+/.test(line)) blocks.push(<h3 key={key++}>{inline(line.slice(4))}</h3>)
      else if (/^##\s+/.test(line)) blocks.push(<h2 key={key++}>{inline(line.slice(3))}</h2>)
      else if (/^#\s+/.test(line)) blocks.push(<h1 key={key++}>{inline(line.slice(2))}</h1>)
      else if (/^(---|\*\*\*)$/.test(line)) blocks.push(<hr key={key++} />)
      else if (line !== '') blocks.push(<p key={key++}>{inline(line)}</p>)
    }
  }
  flushList()

  return <div className="mn-md">{blocks}</div>
}
