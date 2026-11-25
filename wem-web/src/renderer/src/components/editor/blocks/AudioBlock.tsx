import { useState } from 'react'
import type { BlockNode } from '@/types/knowledge'
import { mediaUrl } from '@/api/assets'
import { useEditorSession } from '../core/session'
import { Music } from 'lucide-react'

interface AudioBlockProps {
  block: BlockNode
}

export function AudioBlock({ block }: AudioBlockProps) {
  const docId = useEditorSession((state) => state.docId)
  const workspace = useEditorSession((state) => state.workspace)
  const url = mediaUrl(workspace, docId, block.ref)
  const [error, setError] = useState(false)
  // url 变化时在渲染期重置错误态（官方模式，无级联渲染）
  const [loadedUrl, setLoadedUrl] = useState(url)
  if (loadedUrl !== url) {
    setLoadedUrl(url)
    setError(false)
  }

  if (!url) {
    return (
      <div className="wem-audioblock wem-audioblock-empty">
        <Music className="h-8 w-8 text-muted-foreground/40" />
        <span className="text-sm text-muted-foreground">音频 URL 为空</span>
      </div>
    )
  }

  if (error) {
    return (
      <div className="wem-audioblock wem-audioblock-error">
        <Music className="h-8 w-8 text-muted-foreground/40" />
        <span className="text-sm text-muted-foreground">音频加载失败</span>
      </div>
    )
  }

  return (
    <div className="wem-audioblock">
      <audio
        src={url}
        className="wem-audioblock-player"
        controls
        onError={() => setError(true)}
      />
    </div>
  )
}
