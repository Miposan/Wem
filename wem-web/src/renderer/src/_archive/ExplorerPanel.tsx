/**
 * ExplorerPanel — 本地文件浏览器侧边栏
 *
 * VS Code 风格：打开文件夹 → 展示目录树 → 双击文件在 Tab 中打开。
 * 通过 Electron preload 的 fs API 访问本地文件系统。
 */

import { useState, useCallback, useRef, memo } from 'react'
import { ChevronRight, FolderOpen, Folder, FileIcon } from 'lucide-react'
import { readDir, showOpenDialog, isElectron, type DirEntry } from '@/api/fs'
import { useTabStore } from '@/stores/tabStore'

// ─── 树节点 ────────────────────────────────────────────────────

interface FileNode {
  name: string
  path: string
  isDirectory: boolean
  isFile: boolean
  children?: FileNode[]
  loaded?: boolean
}

function dirEntryToNode(entry: DirEntry): FileNode {
  return {
    name: entry.name,
    path: entry.path,
    isDirectory: entry.isDirectory,
    isFile: entry.isFile,
    children: entry.isDirectory ? [] : undefined,
    loaded: false,
  }
}

function updateTree(
  nodes: FileNode[],
  dirPath: string,
  children: FileNode[],
): FileNode[] {
  return nodes.map((n) => {
    if (n.path === dirPath) return { ...n, children, loaded: true }
    if (n.children) return { ...n, children: updateTree(n.children, dirPath, children) }
    return n
  })
}

// ─── 文件项组件 ────────────────────────────────────────────────

const FileItem = memo(function FileItem({
  node,
  depth,
  expandedPaths,
  onToggle,
  onOpenFile,
}: {
  node: FileNode
  depth: number
  expandedPaths: Set<string>
  onToggle: (path: string) => void
  onOpenFile: (node: FileNode) => void
}) {
  const isExpanded = expandedPaths.has(node.path)
  const pl = depth * 16 + 8

  return (
    <div>
      <div
        className="group flex items-center rounded-md text-sm transition-colors hover:bg-accent/30 text-foreground cursor-pointer"
        style={{ paddingLeft: `${pl}px`, paddingRight: '4px' }}
        onClick={() => (node.isDirectory ? onToggle(node.path) : onOpenFile(node))}
      >
        {/* 展开箭头 */}
        <span
          className="shrink-0 w-5 h-7 flex items-center justify-center text-muted-foreground"
        >
          {node.isDirectory && (
            <ChevronRight className={`h-3 w-3 transition-transform ${isExpanded ? 'rotate-90' : ''}`} />
          )}
        </span>

        {/* 图标 */}
        <span className="shrink-0 mr-1.5">
          {node.isDirectory ? (
            isExpanded ? (
              <FolderOpen className="h-4 w-4 text-amber-500" />
            ) : (
              <Folder className="h-4 w-4 text-amber-500" />
            )
          ) : (
            <FileIcon className="h-4 w-4 text-muted-foreground" />
          )}
        </span>

        {/* 文件名 */}
        <span className="flex-1 py-1.5 truncate">{node.name}</span>
      </div>

      {/* 子节点 */}
      {isExpanded && node.loaded && node.children && node.children.length > 0 && (
        <div>
          {node.children.map((child) => (
            <FileItem
              key={child.path}
              node={child}
              depth={depth + 1}
              expandedPaths={expandedPaths}
              onToggle={onToggle}
              onOpenFile={onOpenFile}
            />
          ))}
        </div>
      )}
    </div>
  )
})

// ─── Explorer 主组件 ───────────────────────────────────────────

export function ExplorerPanel() {
  const [rootPath, setRootPath] = useState<string | null>(null)
  const [rootName, setRootName] = useState<string>('')
  const [tree, setTree] = useState<FileNode[]>([])
  const [expandedPaths, setExpandedPaths] = useState<Set<string>>(new Set())
  const [loading, setLoading] = useState(false)
  const openTab = useTabStore(s => s.openTab)
  const treeRef = useRef(tree)
  treeRef.current = tree

  const handleOpenFolder = useCallback(async () => {
    const dirPath = await showOpenDialog()
    if (!dirPath) return
    setRootPath(dirPath)
    setRootName(dirPath.split(/[\\/]/).pop() ?? dirPath)
    setLoading(true)
    const entries = await readDir(dirPath)
    setTree(entries.map(dirEntryToNode))
    setExpandedPaths(new Set())
    setLoading(false)
  }, [])

  const handleToggle = useCallback(async (dirPath: string) => {
    setExpandedPaths((prev) => {
      const next = new Set(prev)
      if (next.has(dirPath)) {
        next.delete(dirPath)
      } else {
        next.add(dirPath)
        // 懒加载子目录
        const node = findNode(treeRef.current, dirPath)
        if (node && !node.loaded) {
          readDir(dirPath).then((entries) => {
            const children = entries.map(dirEntryToNode)
            setTree((prev) => updateTree(prev, dirPath, children))
          })
        }
      }
      return next
    })
  }, [])

  const handleOpenFile = useCallback(
    (node: FileNode) => {
      openTab({
        id: `file:${node.path}`,
        title: node.name,
        icon: undefined,
        type: 'file',
        filePath: node.path,
      })
    },
    [openTab],
  )

  // 非 Electron 环境
  if (!isElectron()) {
    return (
      <div className="p-4 text-sm text-muted-foreground">
        <p>本地文件浏览器仅在桌面端可用。</p>
      </div>
    )
  }

  // 未打开文件夹
  if (!rootPath) {
    return (
      <div className="flex flex-col items-center justify-center h-full gap-3 p-4">
        <Folder className="h-8 w-8 text-muted-foreground/40" />
        <p className="text-sm text-muted-foreground">尚未打开文件夹</p>
        <button
          onClick={handleOpenFolder}
          className="px-3 py-1.5 text-sm rounded-md bg-primary text-primary-foreground hover:bg-primary/90 transition-colors cursor-pointer"
        >
          打开文件夹
        </button>
      </div>
    )
  }

  return (
    <div className="flex flex-col h-full">
      {/* 标题栏 */}
      <div className="flex items-center justify-between px-3 h-8 shrink-0">
        <span className="text-xs font-medium text-muted-foreground truncate" title={rootPath}>
          {rootName}
        </span>
        <button
          onClick={handleOpenFolder}
          className="w-5 h-5 flex items-center justify-center rounded hover:bg-accent text-muted-foreground hover:text-foreground transition-colors cursor-pointer text-sm"
          title="切换文件夹"
        >
          <FolderOpen className="h-3.5 w-3.5" />
        </button>
      </div>

      {/* 文件树 */}
      <nav className="flex-1 overflow-y-auto p-2 space-y-0.5">
        {loading && <p className="text-sm text-muted-foreground px-2">加载中…</p>}
        {!loading && tree.length === 0 && (
          <p className="text-sm text-muted-foreground px-2">空文件夹</p>
        )}
        {tree.map((node) => (
          <FileItem
            key={node.path}
            node={node}
            depth={0}
            expandedPaths={expandedPaths}
            onToggle={handleToggle}
            onOpenFile={handleOpenFile}
          />
        ))}
      </nav>
    </div>
  )
}

function findNode(nodes: FileNode[], path: string): FileNode | null {
  for (const n of nodes) {
    if (n.path === path) return n
    if (n.children) {
      const found = findNode(n.children, path)
      if (found) return found
    }
  }
  return null
}
