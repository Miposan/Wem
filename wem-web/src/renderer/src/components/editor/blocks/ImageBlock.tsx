/**
 * ImageBlock — 图片块
 *
 * 图片存在文档包里，block.ref 是资源的 ID，地址由文档和资源 ID 拼出来。
 * 说明文字和宽度是块的属性：caption 是一段文字，width 是占一行宽度的百分比。
 * 旧格式的图片把地址写在正文里，这里显示不出来，要重新选一次文件。
 *
 * 换图要先把文件存进包里，那一步带着版本号排在编辑器的队列里，所以这里只报一个动作。
 */
import { useState, useCallback, useRef, useEffect } from 'react'
import { assetUrl } from '@/api/assets'
import type { BlockNode } from '@/types/knowledge'
import type { BlockAction } from '../core/types'
import { useEditorSession } from '../core/session'
import { ImageIcon, UploadIcon } from 'lucide-react'

interface ImageBlockProps {
  block: BlockNode
  readonly: boolean
  onAction: (action: BlockAction) => void
}

// 宽度是占一行的百分比，出了这个范围的都当没设
const MIN_WIDTH = 10
const MAX_WIDTH = 100

function widthPercent(block: BlockNode): number | undefined {
  const value = Number(block.props.width)
  return Number.isFinite(value) && value >= MIN_WIDTH && value <= MAX_WIDTH
    ? Math.round(value)
    : undefined
}

export function ImageBlock({ block, readonly, onAction }: ImageBlockProps) {
  const docId = useEditorSession((state) => state.docId)
  const workspace = useEditorSession((state) => state.workspace)
  const caption = typeof block.props.caption === 'string' ? block.props.caption : ''
  const assetId = block.ref ?? ''
  const url = workspace && docId && assetId ? assetUrl(workspace, docId, assetId) : ''
  const widthPct = widthPercent(block)
  // 旧格式的图片把地址写在正文里
  const legacy = !assetId && (block.content ?? '').startsWith('!')

  const [loaded, setLoaded] = useState(false)
  const [failed, setFailed] = useState(false)
  const [shownUrl, setShownUrl] = useState(url)
  // 换了图片，加载状态从头算
  if (shownUrl !== url) {
    setShownUrl(url)
    setLoaded(false)
    setFailed(false)
  }
  const imgRef = useRef<HTMLImageElement>(null)
  const captionRef = useRef<HTMLParagraphElement>(null)
  const wrapperRef = useRef<HTMLDivElement>(null)
  const fileInputRef = useRef<HTMLInputElement>(null)

  // 浏览器已经缓存了这张图时 load 事件不会再触发，挂上去的那一刻就得看出来
  const attachImage = useCallback((img: HTMLImageElement | null) => {
    imgRef.current = img
    if (img?.complete && img.naturalWidth > 0) setLoaded(true)
  }, [])

  // 说明文字的 DOM 由用户直接改，外面换了文字才需要同步进去
  useEffect(() => {
    if (captionRef.current && captionRef.current.textContent !== caption) {
      captionRef.current.textContent = caption
    }
  }, [block.id, caption])

  const handleCaptionBlur = useCallback(() => {
    const next = captionRef.current?.textContent ?? ''
    if (next !== caption) onAction({ type: 'update-block', blockId: block.id, props: { caption: next } })
  }, [block.id, caption, onAction])

  const store = useCallback(
    (file: File | undefined) => {
      if (readonly || !file || !file.type.startsWith('image/')) return
      onAction({ type: 'set-image', blockId: block.id, file })
    },
    [block.id, onAction, readonly],
  )

  const handleFileSelect = useCallback(
    (e: React.ChangeEvent<HTMLInputElement>) => {
      store(e.target.files?.[0])
      e.target.value = ''
    },
    [store],
  )

  const handleDrop = useCallback(
    (e: React.DragEvent) => {
      e.preventDefault()
      e.stopPropagation()
      store(e.dataTransfer.files[0])
    },
    [store],
  )

  const handleDragOver = useCallback((e: React.DragEvent) => {
    e.preventDefault()
  }, [])

  // ─── 宽度调整 ────────────────────────────────────────────────

  const handleResizeStart = useCallback(
    (e: React.MouseEvent, side: 'left' | 'right') => {
      e.preventDefault()
      const wrapper = wrapperRef.current
      if (!wrapper) return
      const startX = e.clientX
      const startWidth = wrapper.getBoundingClientRect().width
      const editorWidth = wrapper.parentElement?.getBoundingClientRect().width ?? startWidth
      const direction = side === 'left' ? -2 : 2

      document.body.style.cursor = 'col-resize'
      document.body.style.userSelect = 'none'

      const handleMove = (ev: MouseEvent) => {
        const next = Math.max(
          MIN_WIDTH,
          Math.min(MAX_WIDTH, ((startWidth + (ev.clientX - startX) * direction) / editorWidth) * 100),
        )
        wrapper.style.width = `${next}%`
      }

      const handleUp = () => {
        document.removeEventListener('mousemove', handleMove)
        document.removeEventListener('mouseup', handleUp)
        document.body.style.cursor = ''
        document.body.style.userSelect = ''
        const finalWidth = wrapper.getBoundingClientRect().width
        const percent = Math.round(
          Math.max(MIN_WIDTH, Math.min(MAX_WIDTH, (finalWidth / editorWidth) * 100)),
        )
        onAction({ type: 'update-block', blockId: block.id, props: { width: percent } })
      }

      document.addEventListener('mousemove', handleMove)
      document.addEventListener('mouseup', handleUp)
    },
    [block.id, onAction],
  )

  // ─── 还没有图片 ──────────────────────────────────────────────

  if (!url) {
    return (
      <div className="wem-imageblock wem-imageblock-empty" onDrop={handleDrop} onDragOver={handleDragOver}>
        <input
          ref={fileInputRef}
          type="file"
          accept="image/*"
          className="hidden"
          onChange={handleFileSelect}
        />
        <ImageIcon className="h-8 w-8 text-muted-foreground/40" />
        <span className="text-sm text-muted-foreground">
          {legacy ? '这张图片是旧格式存的，重新选一次文件才会存进文档包' : '拖拽图片到这里，或者选一个文件'}
        </span>
        {!readonly && (
          <button
            className="mt-2 px-3 py-1.5 text-sm text-muted-foreground hover:text-foreground border border-border rounded hover:bg-accent transition-colors cursor-pointer"
            onClick={() => fileInputRef.current?.click()}
          >
            <UploadIcon className="h-3.5 w-3.5 inline mr-1" />
            选择文件
          </button>
        )}
      </div>
    )
  }

  // ─── 有图片 ──────────────────────────────────────────────────

  return (
    <figure className="wem-imageblock" onDrop={handleDrop} onDragOver={handleDragOver}>
      <div
        ref={wrapperRef}
        className="wem-imageblock-wrapper"
        style={widthPct ? { width: `${widthPct}%` } : undefined}
      >
        {/* 图片一直留在 DOM 里，缓存命中时靠挂载那一刻读 complete */}
        {!failed && (
          <img
            ref={attachImage}
            src={url}
            alt={caption || '图片'}
            className="wem-imageblock-img"
            onLoad={() => setLoaded(true)}
            onError={() => setFailed(true)}
          />
        )}

        {!loaded && !failed && (
          <div className="wem-imageblock-loading">
            <div className="wem-imageblock-spinner" />
          </div>
        )}

        {failed && (
          <div className="wem-imageblock-error">
            <ImageIcon className="h-8 w-8 text-muted-foreground/40" />
            <span className="text-sm text-muted-foreground">图片加载失败</span>
          </div>
        )}

        {!readonly && loaded && !failed && (
          <>
            <div
              className="wem-imageblock-resize-handle left"
              onMouseDown={(e) => handleResizeStart(e, 'left')}
            />
            <div
              className="wem-imageblock-resize-handle right"
              onMouseDown={(e) => handleResizeStart(e, 'right')}
            />
          </>
        )}
      </div>

      {!readonly ? (
        <p
          ref={captionRef}
          className={`wem-imageblock-caption ${caption ? 'visible' : ''}`}
          contentEditable
          suppressContentEditableWarning
          onBlur={handleCaptionBlur}
          onKeyDown={(e) => {
            if (e.key === 'Enter') {
              e.preventDefault()
              ;(e.target as HTMLElement).blur()
            }
          }}
          data-placeholder="添加图片说明…"
        />
      ) : caption ? (
        <p className="wem-imageblock-caption visible">{caption}</p>
      ) : null}
    </figure>
  )
}
