/**
 * FileTree — 文件夹面板（本地文件夹树）
 *
 * 文件功能即文件夹功能：顶部是文件夹对话入口（chat session——该文件夹与 AI
 * 协作的会话，点击打开对话标签页），下方懒加载递归列出目录
 * （展开时才 readdir）。点击文件 → openTab({ type: 'file' })。
 * 无文件夹时提示选择目录。
 */

import { useEffect, useState } from 'react'
import { ChevronRight, File, Folder, FolderOpen, MessagesSquare } from 'lucide-react'
import { readDir, type DirEntry } from '@/api/fs'
import { useFolderStore } from '@/stores/folderStore'
import { useTabStore, AGENT_TAB } from '@/stores/tabStore'
import { useAgentStore } from '@/stores/agentStore'

/** 单个目录/文件节点（懒加载：展开时才读 children） */
function TreeNode({ entry, depth }: { entry: DirEntry; depth: number }) {
  const [expanded, setExpanded] = useState(false)
  const [children, setChildren] = useState<DirEntry[] | null>(null)
  const openTab = useTabStore((s) => s.openTab)

  // 是否当前活跃的文件 tab（高亮）
  const isActive = useTabStore((s) => {
    const g = s.groups.find((x) => x.id === s.activeGroupId)
    const t = g?.tabs.find((x) => x.id === g.activeTabId)
    return t?.type === 'file' && t.filePath === entry.path
  })

  const toggle = async () => {
    // 文件：直接打开
    if (!entry.isDirectory) {
      openTab({ id: entry.path, title: entry.name, type: 'file', filePath: entry.path })
      return
    }
    // 目录：展开时懒加载 children
    if (!expanded && children === null) {
      try {
        setChildren(await readDir(entry.path))
      } catch {
        setChildren([])
      }
    }
    setExpanded(!expanded)
  }

  const Icon = entry.isDirectory ? (expanded ? FolderOpen : Folder) : File

  return (
    <div>
      <div
        className={`group flex items-center rounded-md text-sm transition-colors ${
          isActive ? 'bg-accent/60 text-foreground' : 'hover:bg-accent/30 text-foreground'
        }`}
        style={{ paddingLeft: `${depth * 14 + 8}px`, paddingRight: '4px' }}
      >
        {entry.isDirectory ? (
          <span className="shrink-0 w-5 flex items-center justify-center text-muted-foreground">
            <ChevronRight className={`h-3 w-3 transition-transform ${expanded ? 'rotate-90' : ''}`} />
          </span>
        ) : (
          <span className="shrink-0 w-5" />
        )}
        <Icon className="h-3.5 w-3.5 shrink-0 mr-1.5 text-muted-foreground" />
        <button
          onClick={toggle}
          className="flex-1 text-left py-1.5 truncate cursor-pointer"
          title={entry.name}
        >
          {entry.name}
        </button>
      </div>
      {expanded && children?.map((c) => <TreeNode key={c.path} entry={c} depth={depth + 1} />)}
    </div>
  )
}

/** 文件夹目录树顶层：读 folderStore.dir 列出根条目 */
export function FileTree() {
  const dir = useFolderStore((s) => s.dir)
  const openTab = useTabStore((s) => s.openTab)
  const [roots, setRoots] = useState<DirEntry[] | null>(null)
  // 切换目录时在渲染期清空旧树（官方模式，无级联渲染）
  const [loadedDir, setLoadedDir] = useState(dir)
  if (loadedDir !== dir) {
    setLoadedDir(dir)
    setRoots(null)
  }

  // 异步列目录（回调里的 setState = 订阅外部系统，合法）
  useEffect(() => {
    if (!dir) return
    let cancelled = false
    readDir(dir)
      .then((entries) => { if (!cancelled) setRoots(entries) })
      .catch(() => { if (!cancelled) setRoots([]) })
    return () => { cancelled = true }
  }, [dir])

  if (!dir) {
    return (
      <div className="px-2 py-4 text-center">
        <p className="text-sm text-muted-foreground mb-2">尚未打开文件夹</p>
        <p className="text-xs text-muted-foreground/60">点击顶部「打开文件夹」打开本地目录</p>
      </div>
    )
  }

  if (roots === null) {
    return <p className="text-sm text-muted-foreground px-3 py-2">加载中…</p>
  }

  return (
    <div className="p-2">
      {/* 文件夹对话入口：恢复本文件夹会话并打开文件夹对话 tab（与助手 tab 分开） */}
      <button
        onClick={() => {
          void useAgentStore.getState().ensureFolder()
          openTab(AGENT_TAB)
        }}
        className="mb-2 w-full flex items-center gap-2 rounded-md border border-primary/40 bg-primary/10 px-2.5 py-2 text-sm text-foreground hover:bg-primary/20 transition-colors cursor-pointer"
        title="打开本文件夹的对话"
      >
        <MessagesSquare className="h-4 w-4 shrink-0 text-primary" />
        <span className="font-medium">对话</span>
      </button>
      {roots.length === 0 && (
        <p className="text-sm text-muted-foreground px-1 py-2">（空目录）</p>
      )}
      <div className="space-y-0.5">
        {roots.map((e) => (
          <TreeNode key={e.path} entry={e} depth={0} />
        ))}
      </div>
    </div>
  )
}
