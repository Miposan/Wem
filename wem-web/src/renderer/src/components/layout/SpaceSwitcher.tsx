/**
 * SpaceSwitcher — 空间切换，文档侧栏顶上那一条
 *
 * 列出打开着的空间，点一个切过去；打开一个文件夹成为新的空间；关掉当前的。关掉只是不再
 * 打开它，文件夹不动；它的文档标签页一并关掉，留着也打不开。
 */
import { useState } from 'react'
import { ChevronDown, Folder, FolderOpen, FolderPlus, X } from 'lucide-react'
import { isElectron, showOpenDialog } from '@/api/fs'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { useSpaceStore } from '@/stores/spaceStore'
import { useTabStore } from '@/stores/tabStore'
import { cn } from '@/lib/utils'

/** 弹系统的目录对话框选一个文件夹，选了就打开成空间。这个对话框只在桌面版里有。 */
export async function pickFolderToOpen(): Promise<void> {
  if (!isElectron()) return
  const path = await showOpenDialog()
  if (path) await useSpaceStore.getState().open(path)
}

const ITEM =
  'flex w-full items-center gap-2 rounded px-2 py-1.5 text-left cursor-pointer hover:bg-accent/40'

export function SpaceSwitcher() {
  const spaces = useSpaceStore((s) => s.spaces)
  const current = useSpaceStore((s) => s.current)
  const setCurrent = useSpaceStore((s) => s.setCurrent)
  const close = useSpaceStore((s) => s.close)
  const closeTabsOfSpace = useTabStore((s) => s.closeTabsOfSpace)
  const [open, setOpen] = useState(false)

  const currentSpace = spaces?.find((space) => space.id === current)
  const label = spaces === null ? '加载中…' : (currentSpace?.name ?? '打开一个文件夹')

  const closeCurrent = async () => {
    setOpen(false)
    if (!current) return
    closeTabsOfSpace(current)
    await close(current)
  }

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger
        render={
          <button
            className="flex w-full items-center gap-1.5 rounded-md px-2 py-1 text-sm text-foreground hover:bg-accent/40 cursor-pointer"
            title={currentSpace?.root ?? '打开一个文件夹成为空间'}
          />
        }
      >
        <FolderOpen className="h-4 w-4 shrink-0 text-muted-foreground" />
        <span className="min-w-0 flex-1 truncate text-left font-medium">
          {label}
        </span>
        <ChevronDown className="h-3 w-3 shrink-0 text-muted-foreground" />
      </PopoverTrigger>
      <PopoverContent align="start" className="w-72 p-1">
        {spaces && spaces.length === 0 && (
          <p className="px-2 py-3 text-xs text-muted-foreground">还没有打开的空间</p>
        )}
        {spaces && spaces.length > 0 && (
          <div className="max-h-64 overflow-y-auto">
            {spaces.map((space) => (
              <button
                key={space.id}
                onClick={() => {
                  setOpen(false)
                  setCurrent(space.id)
                }}
                title={space.root}
                className={cn(ITEM, space.id === current ? 'bg-accent/60' : 'hover:bg-accent/40')}
              >
                <Folder className="h-4 w-4 shrink-0 text-muted-foreground" />
                <span className="min-w-0 flex-1">
                  <span className="block truncate text-sm font-medium">{space.name}</span>
                  <span className="block truncate text-[11px] text-muted-foreground">{space.root}</span>
                </span>
              </button>
            ))}
          </div>
        )}
        <div className="mt-1 space-y-0.5 border-t border-border pt-1">
          {isElectron() && (
            <button
              onClick={() => {
                setOpen(false)
                void pickFolderToOpen()
              }}
              className={cn(ITEM, 'text-muted-foreground hover:text-foreground')}
            >
              <FolderPlus className="h-3.5 w-3.5 shrink-0" />
              打开文件夹…
            </button>
          )}
          {current && (
            <button
              onClick={() => void closeCurrent()}
              className={cn(ITEM, 'text-muted-foreground hover:text-foreground')}
            >
              <X className="h-3.5 w-3.5 shrink-0" />
              关闭这个空间
            </button>
          )}
        </div>
      </PopoverContent>
    </Popover>
  )
}
