import type { TextBlockProps } from '../core/types'
import { useTextBlock, textBlockEditableProps } from '../hooks/useTextBlock'

export function CalloutBlock(props: TextBlockProps) {
  const tb = useTextBlock(props)
  const icon = (props.block.properties?.icon as string) || '💡'

  return (
    <div className="wem-callout">
      <span className="wem-callout-icon" contentEditable={false}>{icon}</span>
      <div
        ref={tb.ref as React.RefObject<HTMLDivElement>}
        className="wem-callout-body"
        {...textBlockEditableProps(tb, props.readonly, props.placeholder || '提示内容…')}
      />
    </div>
  )
}
