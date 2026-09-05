/**
 * meeting-notes 插件入口
 *
 * IIFE 产物被宿主 new Function 求值，调用宿主注入的 __wemPlugin
 * 注册入口；activate 时注册主区域页面（manifest pages 声明的
 * meeting-notes 页）。React root 的生命周期跟挂载点走。
 */
import { createRoot, type Root } from 'react-dom/client'
import { MeetingNotes } from './MeetingNotes'
import type { PluginContext } from './context'
// ?inline：CSS 打进 JS（宿主只求值一个 index.js，单独的 css 文件没人加载）
import styleText from './style.css?inline'

__wemPlugin({
  name: 'meeting-notes',
  activate(ctx: PluginContext) {
    ctx.registerPage({
      id: 'meeting-notes',
      title: '会议纪要',
      mount: (el: HTMLElement) => {
        const style = document.createElement('style')
        style.textContent = styleText
        el.appendChild(style)
        const root: Root = createRoot(el)
        root.render(<MeetingNotes ctx={ctx} />)
        return () => {
          root.unmount()
          style.remove()
        }
      },
    })

    ctx.registerCommand({
      name: '/meeting',
      description: '打开会议纪要',
      handler: () => ctx.ui.openPage('meeting-notes'),
    })
  },
})
