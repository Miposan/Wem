/**
 * FolderBar — 顶部文件夹栏
 *
 * - 文件夹切换器（最近文件夹列表 + 打开其他文件夹；文件夹 = 会话聚合的工作目录）。
 *   对话（chat session）入口在左侧文件面板的文件区内，不在顶栏
 * - 整栏作为窗口拖拽区（Electron hiddenInset 标题栏）
 */

import { useEffect, useState } from 'react'
import { ChevronDown, Folder, FolderPlus } from 'lucide-react'
import { useFolderStore } from '@/stores/folderStore'
import { useAgentStore } from '@/stores/agentStore'
import { showOpenDialog, isElectron } from '@/api/fs'
import { listFolders } from '@/api/agent'
import type { FolderSummary } from '@/api/types'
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

export function FolderBar() {
  const dir = useFolderStore((s) => s.dir)
  const openFolder = useAgentStore((s) => s.openFolder)
  const [open, setOpen] = useState(false)
  const [folder, setFolders] = useState<FolderSummary[]>([])

  // 打开时拉文件夹聚合（会话产生的目录，按最近活跃倒序）
  useEffect(() => {
    if (!open) return
    listFolders().then(setFolders).catch(() => setFolders([]))
  }, [open])

  const pickOther = async () => {
    setOpen(false)
    if (!isElectron()) return
    const chosen = await showOpenDialog()
    if (chosen && chosen !== dir) {
      await openFolder(chosen)
    }
  }

  // 列表里看不到当前目录（还没会话）时，头部补一条「当前目录」
  const currentMissing = dir && !folder.some((p) => p.folder === dir)
  const currentEntry: FolderSummary | null =
    currentMissing && dir ? { folder: dir, session_count: 0, last_active: '' } : null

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
              title={dir ?? '打开文件夹'}
              className="flex items-center gap-1.5 max-w-[60%] text-sm text-foreground hover:bg-accent/40 rounded-md px-2 py-1 cursor-pointer"
            />
          }
        >
          <Folder className="h-4 w-4 shrink-0 text-muted-foreground" />
          <span className="truncate font-medium">{dir ? baseName(dir) : '打开文件夹'}</span>
          <ChevronDown className="h-3 w-3 shrink-0 text-muted-foreground" />
        </PopoverTrigger>
        <PopoverContent align="start" className="w-80 p-1">
          <p className="px-2 pt-1 pb-1.5 text-[11px] font-medium text-muted-foreground">文件夹</p>
          <div className="max-h-72 overflow-y-auto">
            {currentEntry && (
              <FolderRow
                p={currentEntry}
                current
                onPick={() => {
                  setOpen(false)
                }}
              />
            )}
            {folder.length === 0 && !currentEntry && (
              <p className="px-2 py-4 text-xs text-muted-foreground text-center">
                还没有文件夹会话——打开一个目录开始
              </p>
            )}
            {folder.map((p) => (
              <FolderRow
                key={p.folder}
                p={p}
                current={p.folder === dir}
                onPick={() => {
                  setOpen(false)
                  if (p.folder !== dir) void openFolder(p.folder)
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
              打开其他文件夹…
            </button>
          </div>
        </PopoverContent>
      </Popover>

      <div className="flex-1" />
    </div>
  )
}

/** 文件夹条目：图标 + 名称（粗）+ 全路径（muted 小字）+ 右侧统计列 */
function FolderRow({
  p,
  current,
  onPick,
}: {
  p: FolderSummary
  current: boolean
  onPick: () => void
}) {
  return (
    <button
      onClick={onPick}
      title={p.folder}
      className={`w-full flex items-center gap-2 rounded px-2 py-1.5 cursor-pointer text-left ${
        current ? 'bg-accent/60' : 'hover:bg-accent/40'
      }`}
    >
      <Folder className="h-4 w-4 shrink-0 text-muted-foreground" />
      <div className="flex-1 min-w-0">
        <p className="text-sm font-medium text-foreground truncate">{baseName(p.folder)}</p>
        <p className="text-[11px] text-muted-foreground truncate">{p.folder}</p>
      </div>
      <div className="shrink-0 text-right">
        <p className="text-[10px] text-muted-foreground">{p.session_count} 会话</p>
        {p.last_active && (
          <p className="text-[10px] text-muted-foreground/70">{formatActive(p.last_active)}</p>
        )}
      </div>
    </button>
  )
}
