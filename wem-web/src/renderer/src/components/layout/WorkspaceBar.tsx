/**
 * WorkspaceBar — 顶部工作空间栏
 *
 * - 左侧：工作空间选择器（显示当前目录，点击切换）
 * - 右侧：内置面板开关（Agent / 反链），点击打开/激活对应标签页
 * - 整栏作为窗口拖拽区（Electron hiddenInset 标题栏）
 */

import { Folder, Bot, Link2 } from 'lucide-react'
import { useProjectStore } from '@/stores/projectStore'
import { useTabStore, type TabType } from '@/stores/tabStore'
import { showOpenDialog, isElectron } from '@/api/fs'

/** 取路径最后一段作为显示名（兼容 Windows `\` 与 Unix `/`） */
function baseName(p: string): string {
  const parts = p.split(/[\\/]/).filter(Boolean)
  return parts[parts.length - 1] ?? p
}

/** Electron 专属的窗口拖拽 CSS 属性（React 标准类型不含） */
const DRAG_STYLE: React.CSSProperties & { WebkitAppRegion?: string } = {
  WebkitAppRegion: 'drag',
}
const NO_DRAG_STYLE: React.CSSProperties & { WebkitAppRegion?: string } = {
  WebkitAppRegion: 'no-drag',
}

const BUILTIN_TABS: { id: string; title: string; type: TabType; icon: typeof Bot }[] = [
  { id: 'agent', title: 'Agent', type: 'agent', icon: Bot },
  { id: 'backlinks', title: '反链', type: 'backlinks', icon: Link2 },
]

export function WorkspaceBar() {
  const dir = useProjectStore((s) => s.dir)
  const setDir = useProjectStore((s) => s.setDir)
  const groups = useTabStore((s) => s.groups)
  const openTab = useTabStore((s) => s.openTab)

  const pick = async () => {
    if (!isElectron()) return
    const chosen = await showOpenDialog()
    if (chosen) setDir(chosen)
  }

  return (
    <div
      className="h-9 shrink-0 flex items-center px-3 border-b border-border bg-sidebar/60 select-none"
      style={DRAG_STYLE}
    >
      <button
        onClick={pick}
        style={NO_DRAG_STYLE}
        title={dir ?? '选择工作空间目录'}
        className="flex items-center gap-1.5 max-w-[60%] text-sm text-muted-foreground hover:text-foreground hover:bg-accent/40 rounded-md px-2 py-1 cursor-pointer"
      >
        <Folder className="h-4 w-4 shrink-0" />
        <span className="truncate">{dir ? baseName(dir) : '选择工作空间'}</span>
      </button>

      <div className="flex-1" />

      {/* 内置面板开关 */}
      <div className="flex items-center gap-0.5">
        {BUILTIN_TABS.map((tab) => {
          const Icon = tab.icon
          const open = groups.some((g) => g.tabs.some((t) => t.id === tab.id))
          return (
            <button
              key={tab.id}
              onClick={() => openTab({ id: tab.id, title: tab.title, type: tab.type })}
              title={tab.title}
              style={NO_DRAG_STYLE}
              className={`flex items-center justify-center h-7 w-7 rounded-md cursor-pointer transition-colors ${
                open
                  ? 'bg-accent/60 text-foreground'
                  : 'text-muted-foreground hover:bg-accent/40 hover:text-foreground'
              }`}
            >
              <Icon className="h-4 w-4" />
            </button>
          )
        })}
      </div>
    </div>
  )
}
