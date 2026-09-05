/**
 * PluginPage — 插件页面的主区域挂载点
 *
 * 占满编辑区一个 tab 的 DOM 容器，插件经 registerPage 注册的 mount
 * 在这里执行（与 PluginPanel 同构，插件自带渲染框架，不进宿主 React 树）。
 * 页面实现未就绪（插件未加载完）时显示加载占位。
 */

import { useEffect, useRef } from 'react'
import { usePluginStore } from '@/stores/pluginStore'
import { PluginErrorBoundary } from './PluginPanel'

export function PluginPage({ pageId }: { pageId: string }) {
  const page = usePluginStore((s) => s.pages.find((p) => p.pageId === pageId))
  const hostRef = useRef<HTMLDivElement>(null)

  useEffect(() => {
    const el = hostRef.current
    if (!el || !page) return
    let cleanup: (() => void) | void
    try {
      cleanup = page.config.mount(el)
    } catch (err) {
      console.error(`插件页面 ${pageId} mount 出错:`, err)
      el.textContent = `页面加载失败: ${err instanceof Error ? err.message : String(err)}`
      return
    }
    return () => {
      try {
        cleanup?.()
      } catch (err) {
        console.error(`插件页面 ${pageId} unmount 出错:`, err)
      }
      el.replaceChildren()
    }
  }, [page, pageId])

  // 页面实现未就绪：插件加载失败或 activate 没注册这个页面
  if (!page) {
    return (
      <div className="flex flex-col items-center justify-center h-full gap-2 p-4 text-center">
        <p className="text-sm text-muted-foreground">页面实现未就绪</p>
        <p className="text-xs text-muted-foreground/70">
          插件可能加载失败，看 console 的 [plugins] 输出排查（入口: {pageId}）
        </p>
      </div>
    )
  }

  return (
    <PluginErrorBoundary pluginName={page.pluginName}>
      <div ref={hostRef} className="w-full h-full min-h-0 overflow-auto" />
    </PluginErrorBoundary>
  )
}
