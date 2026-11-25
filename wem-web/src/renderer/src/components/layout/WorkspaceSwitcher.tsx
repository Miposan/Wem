/**
 * WorkspaceSwitcher — 工作空间切换，文档侧栏顶上那一条
 *
 * 列出打开着的工作空间，点一个切过去；打开一个文件夹成为新的工作空间；关掉当前的。关掉只是不再
 * 打开它，文件夹不动；它的文档标签页一并关掉，留着也打不开。
 */
import { useState } from 'react'
import { ChevronDown, Folder, FolderOpen, FolderPlus, X } from 'lucide-react'
import { isElectron, showOpenDialog } from '@/api/fs'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { useWorkspaceStore } from '@/stores/workspaceStore'
import { useTabStore } from '@/stores/tabStore'
import { cn } from '@/lib/utils'

/** 弹系统的目录对话框选一个文件夹，选了就打开成工作空间。这个对话框只在桌面版里有。 */
export async function pickFolderToOpen(): Promise<void> {
  if (!isElectron()) return
  const path = await showOpenDialog()
  if (path) await useWorkspaceStore.getState().open(path)
}

/** 选一个文件夹，在里面初始化工作空间（建 .wem）。文件夹里原有的东西不动。 */
export async function pickFolderToInitialize(): Promise<void> {
  if (!isElectron()) return
  const path = await showOpenDialog()
  if (path) await useWorkspaceStore.getState().initialize(path)
}

const ITEM =
  'flex w-full items-center gap-2 rounded px-2 py-1.5 text-left cursor-pointer hover:bg-accent/40'

export function WorkspaceSwitcher() {
  const workspaces = useWorkspaceStore((s) => s.workspaces)
  const current = useWorkspaceStore((s) => s.current)
  const setCurrent = useWorkspaceStore((s) => s.setCurrent)
  const close = useWorkspaceStore((s) => s.close)
  const closeTabsOfWorkspace = useTabStore((s) => s.closeTabsOfWorkspace)
  const [open, setOpen] = useState(false)

  const currentWorkspace = workspaces?.find((workspace) => workspace.id === current)
  const label = workspaces === null ? '加载中…' : (currentWorkspace?.name ?? '打开一个文件夹')

  const closeCurrent = async () => {
    setOpen(false)
    if (!current) return
    closeTabsOfWorkspace(current)
    await close(current)
  }

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger
        render={
          <button
            className="flex w-full items-center gap-1.5 rounded-md px-2 py-1 text-sm text-foreground hover:bg-accent/40 cursor-pointer"
            title={currentWorkspace?.root ?? '打开一个文件夹成为工作空间'}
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
        {workspaces && workspaces.length === 0 && (
          <p className="px-2 py-3 text-xs text-muted-foreground">还没有打开的工作空间</p>
        )}
        {workspaces && workspaces.length > 0 && (
          <div className="max-h-64 overflow-y-auto">
            {workspaces.map((workspace) => (
              <button
                key={workspace.id}
                onClick={() => {
                  setOpen(false)
                  setCurrent(workspace.id)
                }}
                title={workspace.root}
                className={cn(ITEM, workspace.id === current ? 'bg-accent/60' : 'hover:bg-accent/40')}
              >
                <Folder className="h-4 w-4 shrink-0 text-muted-foreground" />
                <span className="min-w-0 flex-1">
                  <span className="block truncate text-sm font-medium">{workspace.name}</span>
                  <span className="block truncate text-[11px] text-muted-foreground">{workspace.root}</span>
                </span>
              </button>
            ))}
          </div>
        )}
        <div className="mt-1 space-y-0.5 border-t border-border pt-1">
          {isElectron() && (
            <>
              <button
                onClick={() => {
                  setOpen(false)
                  void pickFolderToOpen()
                }}
                className={cn(ITEM, 'text-muted-foreground hover:text-foreground')}
              >
                <FolderPlus className="h-3.5 w-3.5 shrink-0" />
                打开工作空间…
              </button>
              <button
                onClick={() => {
                  setOpen(false)
                  void pickFolderToInitialize()
                }}
                className={cn(ITEM, 'text-muted-foreground hover:text-foreground')}
              >
                <FolderPlus className="h-3.5 w-3.5 shrink-0" />
                在这里初始化工作空间…
              </button>
            </>
          )}
          {current && (
            <button
              onClick={() => void closeCurrent()}
              className={cn(ITEM, 'text-muted-foreground hover:text-foreground')}
            >
              <X className="h-3.5 w-3.5 shrink-0" />
              关闭这个工作空间
            </button>
          )}
        </div>
      </PopoverContent>
    </Popover>
  )
}
