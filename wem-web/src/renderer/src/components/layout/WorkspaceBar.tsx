/**
 * WorkspaceBar — 顶部工作空间栏
 *
 * - 左侧：项目切换器（最近项目列表 + 打开其他项目；项目 = 会话聚合的工作目录）
 * - 右侧：内置面板开关（Agent / 反链），点击打开/激活对应标签页
 * - 整栏作为窗口拖拽区（Electron hiddenInset 标题栏）
 */

import { useEffect, useState } from 'react'
import { Bot, ChevronDown, Folder, FolderPlus, Link2 } from 'lucide-react'
import { useProjectStore } from '@/stores/projectStore'
import { useAgentStore } from '@/stores/agentStore'
import { useTabStore, type TabType } from '@/stores/tabStore'
import { showOpenDialog, isElectron } from '@/api/fs'
import { listProjects } from '@/api/agent'
import type { ProjectSummary } from '@/api/types'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'

/** 取路径最后一段作为显示名（兼容 Windows 与 Unix 分隔符） */
function baseName(p: string): string {
  const parts = p.split(/[\\/]/).filter(Boolean)
  return parts[parts.length - 1] ?? p
}

/** ISO 8601 → "MM-DD HH:mm"（列表统计列的时间形态） */
function formatActive(iso: string): string {
  return iso.length >= 16 ? `${iso.slice(5, 10)} ${iso.slice(11, 16)}` : iso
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
  const switchProject = useAgentStore((s) => s.switchProject)
  const groups = useTabStore((s) => s.groups)
  const openTab = useTabStore((s) => s.openTab)
  const [open, setOpen] = useState(false)
  const [projects, setProjects] = useState<ProjectSummary[]>([])

  // 打开时拉项目聚合（会话产生的目录，按最近活跃倒序）
  useEffect(() => {
    if (!open) return
    listProjects().then(setProjects).catch(() => setProjects([]))
  }, [open])

  const pickOther = async () => {
    setOpen(false)
    if (!isElectron()) return
    const chosen = await showOpenDialog()
    if (chosen && chosen !== dir) {
      await switchProject(chosen)
    }
  }

  // 列表里看不到当前目录（还没会话）时，头部补一条「当前目录」
  const currentMissing = dir && !projects.some((p) => p.workspace === dir)
  const currentEntry: ProjectSummary | null =
    currentMissing && dir ? { workspace: dir, room_count: 0, last_active: '' } : null

  return (
    <div
      className="h-9 shrink-0 flex items-center px-3 border-b border-border bg-sidebar/60 select-none"
      style={DRAG_STYLE}
    >
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger
          render={
            <button
              style={NO_DRAG_STYLE}
              title={dir ?? '选择工作空间目录'}
              className="flex items-center gap-1.5 max-w-[60%] text-sm text-foreground hover:bg-accent/40 rounded-md px-2 py-1 cursor-pointer"
            />
          }
        >
          <Folder className="h-4 w-4 shrink-0 text-muted-foreground" />
          <span className="truncate font-medium">{dir ? baseName(dir) : '选择工作空间'}</span>
          <ChevronDown className="h-3 w-3 shrink-0 text-muted-foreground" />
        </PopoverTrigger>
        <PopoverContent align="start" className="w-80 p-1">
          <p className="px-2 pt-1 pb-1.5 text-[11px] font-medium text-muted-foreground">项目</p>
          <div className="max-h-72 overflow-y-auto">
            {currentEntry && (
              <ProjectRow
                p={currentEntry}
                current
                onPick={() => {
                  setOpen(false)
                }}
              />
            )}
            {projects.length === 0 && !currentEntry && (
              <p className="px-2 py-4 text-xs text-muted-foreground text-center">
                还没有项目会话——打开一个目录开始
              </p>
            )}
            {projects.map((p) => (
              <ProjectRow
                key={p.workspace}
                p={p}
                current={p.workspace === dir}
                onPick={() => {
                  setOpen(false)
                  if (p.workspace !== dir) void switchProject(p.workspace)
                }}
              />
            ))}
          </div>
          <div className="mt-1 border-t border-border pt-1">
            <button
              onClick={pickOther}
              className="w-full flex items-center gap-2 rounded px-2 py-1.5 text-xs text-muted-foreground hover:bg-accent/40 hover:text-foreground cursor-pointer"
            >
              <FolderPlus className="h-3.5 w-3.5" />
              打开其他项目…
            </button>
          </div>
        </PopoverContent>
      </Popover>

      <div className="flex-1" />

      {/* 内置面板开关 */}
      <div className="flex items-center gap-0.5">
        {BUILTIN_TABS.map((tab) => {
          const Icon = tab.icon
          const isOpen = groups.some((g) => g.tabs.some((t) => t.id === tab.id))
          return (
            <button
              key={tab.id}
              onClick={() => openTab({ id: tab.id, title: tab.title, type: tab.type })}
              title={tab.title}
              style={NO_DRAG_STYLE}
              className={`flex items-center justify-center h-7 w-7 rounded-md cursor-pointer transition-colors ${
                isOpen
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

/** 项目条目：图标 + 名称（粗）+ 全路径（muted 小字）+ 右侧统计列 */
function ProjectRow({
  p,
  current,
  onPick,
}: {
  p: ProjectSummary
  current: boolean
  onPick: () => void
}) {
  return (
    <button
      onClick={onPick}
      title={p.workspace}
      className={`w-full flex items-center gap-2 rounded px-2 py-1.5 cursor-pointer text-left ${
        current ? 'bg-accent/60' : 'hover:bg-accent/40'
      }`}
    >
      <Folder className="h-4 w-4 shrink-0 text-muted-foreground" />
      <div className="flex-1 min-w-0">
        <p className="text-sm font-medium text-foreground truncate">{baseName(p.workspace)}</p>
        <p className="text-[11px] text-muted-foreground truncate">{p.workspace}</p>
      </div>
      <div className="shrink-0 text-right">
        <p className="text-[10px] text-muted-foreground">{p.room_count} 会话</p>
        {p.last_active && (
          <p className="text-[10px] text-muted-foreground/70">{formatActive(p.last_active)}</p>
        )}
      </div>
    </button>
  )
}
