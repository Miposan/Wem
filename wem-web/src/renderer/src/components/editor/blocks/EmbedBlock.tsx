/**
 * EmbedBlock — 网页块和嵌入块。
 *
 * iframe：ref 是一个网址，画在隔离的 iframe 里。
 * embed：ref 指向另一个块，这里把那一块的内容显示出来，能点开跳过去。
 *
 * 旧的写法是把正文里的 HTML 直接注入页面。文档内容可能来自 AI 或者导入，那样任何一份文档
 * 都能在编辑器里执行脚本，这里不再支持。
 */
import { useEffect, useState, type ReactNode } from 'react'
import type { BlockLookup } from '@/api/generated/BlockLookup'
import { lookupBlocks } from '@/api/knowledge'
import type { BlockNode } from '@/types/knowledge'
import { goTo, useEditorSession } from '../core/session'
import { textOf } from '../core/node'
import { useTabStore } from '@/stores/tabStore'
import { ExternalLinkIcon, LinkIcon } from 'lucide-react'

interface EmbedBlockProps {
  block: BlockNode
}

// 最多显示这么多个字，够认出是哪一块
const PREVIEW_CHARS = 300


function Empty({ icon, text }: { icon: ReactNode; text: string }) {
  return (
    <div className="wem-embedblock wem-embedblock-empty">
      {icon}
      <span className="text-sm text-muted-foreground">{text}</span>
    </div>
  )
}

export function EmbedBlock({ block }: EmbedBlockProps) {
  if (block.type === 'iframe') return <WebPage url={block.ref ?? ''} />
  const target = block.ref ?? ''
  // 换了指向就整个重来，不用手动把上一次的结果清掉
  return <Embedded key={target} target={target} />
}

function WebPage({ url }: { url: string }) {
  const icon = <ExternalLinkIcon className="h-8 w-8 text-muted-foreground/40" />
  if (!url) return <Empty icon={icon} text="网页块还没有地址" />
  if (!/^https?:\/\//.test(url)) {
    return <Empty icon={icon} text="网页块只能嵌 http 和 https 的地址" />
  }
  return (
    <div className="wem-embedblock">
      <div className="wem-embedblock-wrapper">
        <iframe
          src={url}
          className="wem-embedblock-iframe"
          sandbox="allow-scripts allow-same-origin allow-popups allow-forms"
          loading="lazy"
        />
      </div>
    </div>
  )
}

function Embedded({ target }: { target: string }) {
  const openTab = useTabStore((state) => state.openTab)
  const workspace = useEditorSession((state) => state.workspace)
  // undefined 是还在读，null 是找不到
  const [found, setFound] = useState<BlockLookup | null | undefined>(target ? undefined : null)

  useEffect(() => {
    if (!target || !workspace) return
    let cancelled = false
    lookupBlocks(workspace, [target])
      .then(([lookup]) => {
        if (!cancelled) setFound(lookup ?? null)
      })
      .catch(() => {
        if (!cancelled) setFound(null)
      })
    return () => {
      cancelled = true
    }
  }, [target, workspace])

  const icon = <LinkIcon className="h-8 w-8 text-muted-foreground/40" />
  if (!target) return <Empty icon={icon} text="嵌入块没有指向任何内容" />
  if (found === undefined) return <Empty icon={icon} text="正在读取嵌入的内容…" />
  if (!found || !found.block || !found.doc_id) {
    return <Empty icon={icon} text="引用的内容找不到，可能已经被删除" />
  }

  const docId: string = found.doc_id
  const blockId: string = found.block_id
  const docTitle = found.doc_title ?? ''
  const text = textOf(found.block)
  const open = () => {
    if (!workspace) return
    openTab({ id: docId, title: docTitle, type: 'document', workspace })
    goTo(workspace, docId, blockId)
  }

  return (
    <div className="wem-embedblock">
      <div className="wem-embedblock-header">
        <span className="text-xs text-muted-foreground">嵌入 · {docTitle || '无标题'}</span>
        <button
          className="text-xs text-muted-foreground hover:text-foreground transition-colors cursor-pointer"
          onClick={open}
        >
          打开
        </button>
      </div>
      <div className="wem-embedblock-content whitespace-pre-wrap text-sm">
        {text.length > PREVIEW_CHARS ? `${text.slice(0, PREVIEW_CHARS)}…` : text || '（这一块没有文字）'}
      </div>
    </div>
  )
}
