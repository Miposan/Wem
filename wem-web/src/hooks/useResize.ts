import { useCallback } from 'react'

interface UseResizeOptions {
  direction: 'horizontal' | 'vertical'
  getInitial: (e: React.MouseEvent) => number
  getSize: () => number
  compute: (startSize: number, delta: number) => number
  /** 拖拽过程中每帧回调（用于实时 DOM 更新） */
  onMove?: (size: number) => void
  /** 松开时回调最终值（用于持久化） */
  onEnd: (size: number) => void
}

export function useResize({ direction, getInitial, getSize, compute, onMove, onEnd }: UseResizeOptions) {
  return useCallback(
    (e: React.MouseEvent) => {
      e.preventDefault()
      const startPos = getInitial(e)
      const startSize = getSize()

      document.body.style.cursor = direction === 'vertical' ? 'row-resize' : 'col-resize'
      document.body.style.userSelect = 'none'

      let lastSize = startSize

      const handleMove = (ev: MouseEvent) => {
        const delta = direction === 'vertical' ? ev.clientY - startPos : ev.clientX - startPos
        lastSize = compute(startSize, delta)
        if (onMove) onMove(lastSize)
      }

      const handleUp = () => {
        document.removeEventListener('mousemove', handleMove)
        document.removeEventListener('mouseup', handleUp)
        document.body.style.cursor = ''
        document.body.style.userSelect = ''
        onEnd(lastSize)
      }

      document.addEventListener('mousemove', handleMove)
      document.addEventListener('mouseup', handleUp)
    },
    [direction, getInitial, getSize, compute, onMove, onEnd],
  )
}
