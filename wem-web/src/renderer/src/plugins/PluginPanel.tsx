/**
 * PluginPanel — 插件面板的 React 包装
 *
 * 渲染一个 div 挂载点，mount 时调插件的 mount(el)，
 * unmount 时调插件返回的清理函数。插件自己决定往 el 里渲染什么
 * （mount 函数在 activate 闭包里已拿到 PluginContext）。
 *
 * ErrorBoundary 包裹：插件崩了只显示错误提示，不连累主界面。
 */

import { useEffect, useRef, Component, type ReactNode, type ErrorInfo } from 'react'
import type { PanelConfig } from './types'

// ─── ErrorBoundary（插件崩溃兜底）────────────────────────────

interface ErrorBoundaryState {
  hasError: boolean
  error: Error | null
}

export class PluginErrorBoundary extends Component<
  { pluginName: string; children: ReactNode },
  ErrorBoundaryState
> {
  state: ErrorBoundaryState = { hasError: false, error: null }

  static getDerivedStateFromError(error: Error): ErrorBoundaryState {
    return { hasError: true, error }
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error(`插件面板错误:`, error, info)
  }

  render() {
    if (this.state.hasError) {
      return (
        <div className="flex flex-col items-center justify-center h-full gap-2 p-4 text-center">
          <p className="text-sm text-destructive font-medium">插件「{this.props.pluginName}」出错</p>
          <p className="text-xs text-muted-foreground">{this.state.error?.message}</p>
        </div>
      )
    }
    return this.props.children
  }
}

// ─── PluginPanel ─────────────────────────────────────────────

interface PluginPanelProps {
  config: PanelConfig
  pluginName: string
}

/** 插件面板：DOM 挂载点 + 生命周期管理 */
export function PluginPanel({ config, pluginName }: PluginPanelProps) {
  const ref = useRef<HTMLDivElement>(null)
  const cleanupRef = useRef<(() => void) | null>(null)

  useEffect(() => {
    const el = ref.current
    if (!el) return

    // 调插件的 mount，拿到清理函数（ctx 在 activate 闭包里，不用传参）
    const cleanup = config.mount(el)
    cleanupRef.current = typeof cleanup === 'function' ? cleanup : null

    // unmount 时执行清理
    return () => {
      cleanupRef.current?.()
      cleanupRef.current = null
      // 兜底清空 DOM（插件没清干净也不残留）
      el.innerHTML = ''
    }
  }, [config])

  return (
    <PluginErrorBoundary pluginName={pluginName}>
      <div
        ref={ref}
        className="w-full h-full overflow-auto"
        data-plugin-panel={config.id}
      />
    </PluginErrorBoundary>
  )
}
