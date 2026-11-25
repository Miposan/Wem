/**
 * CommandPalette — 命令面板（Cmd+K，VS Code/Codex 范式）
 *
 * memory `no_url_routing`：Wem 不用 URL 路由，复杂度走 VS Code 命令/视图状态范式。
 * Cmd+K 打开全局命令面板：搜索命令 + 搜索/打开文档 + 新建文档。
 */
import { useState, useEffect, useMemo, useCallback } from 'react'
import { FilePlus, FileText, MessagesSquare, Puzzle, Search, Sparkles } from 'lucide-react'
import * as knowledgeApi from '@/api/knowledge'
import { useTabStore, AGENT_TAB, ASSISTANT_TAB } from '@/stores/tabStore'
import { useWorkspaceStore } from '@/stores/workspaceStore'
import { usePluginStore } from '@/stores/pluginStore'
import { useAgentStore } from '@/stores/agentStore'
import { ensurePluginLoaded, openPluginPage } from '@/plugins/host'
import type { DocumentSummary } from '@/types/knowledge'

interface Command {
  id: string
  label: string
  icon: React.ComponentType<{ className?: string }>
  action: () => void
  hint?: string
}

export function CommandPalette({
  open,
  onClose,
}: {
  open: boolean
  onClose: () => void
}) {
  const [query, setQuery] = useState('')
  const [selectedIndex, setSelectedIndex] = useState(0)
  // 记录上次打开状态：open 由 false→true 时在渲染期重置输入态（官方模式，无级联渲染）
  const [wasOpen, setWasOpen] = useState(open)
  if (wasOpen !== open) {
    setWasOpen(open)
    if (open) {
      setQuery('')
      setSelectedIndex(0)
    }
  }
  const openTab = useTabStore((s) => s.openTab)
  const workspace = useWorkspaceStore((s) => s.current)

  // 插件命令：manifest 声明的页面（未加载也可打开）+ 已注册命令（已加载插件）
  const pluginManifests = usePluginStore((s) => s.manifests)
  const pluginCommands = usePluginStore((s) => s.commands)
  const pluginCmds: Command[] = useMemo(() => {
    const pageCmds: Command[] = pluginManifests.flatMap((m) =>
      (m.pages ?? []).map((p) => ({
        id: `plugin-page-${m.name}-${p.id}`,
        label: `打开${p.title}`,
        icon: Puzzle,
        hint: '插件',
        action: () => { void openPluginPage(m.name, p.id); onClose() },
      })),
    )
    const regCmds: Command[] = pluginCommands.map((c) => ({
      id: `plugin-cmd-${c.config.name}`,
      label: c.config.name,
      icon: Puzzle,
      hint: c.config.description,
      action: () => {
        void ensurePluginLoaded(c.pluginName).then(() => c.config.handler())
        onClose()
      },
    }))
    return [...pageCmds, ...regCmds]
  }, [pluginManifests, pluginCommands, onClose])

  // 列出来的文档和它们所在的工作空间；换工作空间后旧的那份不显示
  const [docList, setDocList] = useState<{ workspace: string | null; docs: DocumentSummary[] }>({
    workspace: null,
    docs: [],
  })
  const docs = useMemo(() => (docList.workspace === workspace ? docList.docs : []), [docList, workspace])

  // 打开时拉取当前工作空间的文档列表（外部系统订阅，setState 在回调里 = 合法）
  useEffect(() => {
    if (!open || !workspace) return
    let cancelled = false
    knowledgeApi.listDocuments(workspace).then((docs) => { if (!cancelled) setDocList({ workspace, docs }) }).catch(() => {})
    return () => { cancelled = true }
  }, [open, workspace])

  const handleCreateDoc = useCallback(async (workspace: string) => {
    const { document: doc } = await knowledgeApi.createDocument(workspace, '无标题文档')
    openTab({ id: doc.id, title: doc.title || '无标题', icon: '📄', type: 'document', workspace })
    onClose()
  }, [openTab, onClose])

  const handleOpenDoc = useCallback(
    (workspace: string, doc: DocumentSummary) => {
      openTab({ id: doc.doc_id, title: doc.title || '无标题', icon: '📄', type: 'document', workspace })
      onClose()
    },
    [openTab, onClose],
  )

  const commands: Command[] = useMemo(() => {
    // 对话入口（与 ActivityBar/文件面板一致；命令面板可达）
    const chatCmds: Command[] = [
      {
        id: 'chat-assistant',
        label: '助手（全局对话）',
        icon: Sparkles,
        hint: '对话',
        action: () => {
          openTab(ASSISTANT_TAB)
          onClose()
        },
      },
      {
        id: 'chat-folder',
        label: '文件夹对话',
        icon: MessagesSquare,
        hint: '对话',
        action: () => {
          void useAgentStore.getState().ensureFolder()
          openTab(AGENT_TAB)
          onClose()
        },
      },
    ]
    // 没有打开的工作空间，就没有文档可建、可列
    const builtIn: Command[] = workspace
      ? [{ id: 'new-doc', label: '新建文档', icon: FilePlus, action: () => handleCreateDoc(workspace) }]
      : []
    const docCmds: Command[] = workspace
      ? docs.map((d) => ({
          id: `doc-${d.doc_id}`,
          label: d.title || '无标题',
          icon: FileText,
          action: () => handleOpenDoc(workspace, d),
          hint: '文档',
        }))
      : []
    return [...builtIn, ...chatCmds, ...docCmds, ...pluginCmds]
  }, [workspace, docs, handleCreateDoc, handleOpenDoc, pluginCmds, openTab, onClose])

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase()
    if (!q) return commands
    return commands.filter((c) => c.label.toLowerCase().includes(q))
  }, [commands, query])

  // 输入变化时重置选中项（渲染期调整 state，与 filtered 同步无级联）
  const [lastQuery, setLastQuery] = useState(query)
  if (lastQuery !== query) {
    setLastQuery(query)
    setSelectedIndex(0)
  }

  const handleKeyDown = useCallback(
    (e: React.KeyboardEvent) => {
      if (e.key === 'ArrowDown') {
        e.preventDefault()
        setSelectedIndex((i) => Math.min(i + 1, filtered.length - 1))
      } else if (e.key === 'ArrowUp') {
        e.preventDefault()
        setSelectedIndex((i) => Math.max(i - 1, 0))
      } else if (e.key === 'Enter') {
        e.preventDefault()
        filtered[selectedIndex]?.action()
      } else if (e.key === 'Escape') {
        e.preventDefault()
        onClose()
      }
    },
    [filtered, selectedIndex, onClose],
  )

  if (!open) return null

  return (
    <div
      className="fixed inset-0 z-50 flex items-start justify-center pt-[15vh] bg-background/40 backdrop-blur-sm"
      onClick={onClose}
    >
      <div
        className="w-full max-w-lg bg-background border border-border rounded-xl shadow-2xl overflow-hidden"
        onClick={(e) => e.stopPropagation()}
        onKeyDown={handleKeyDown}
      >
        {/* 搜索输入 */}
        <div className="flex items-center gap-2 px-4 py-3 border-b border-border">
          <Search className="h-4 w-4 shrink-0 text-muted-foreground" />
          <input
            autoFocus
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="输入命令或搜索文档…"
            className="flex-1 bg-transparent outline-none text-sm text-foreground placeholder:text-muted-foreground"
          />
          <kbd className="text-xs text-muted-foreground bg-muted/50 px-1.5 py-0.5 rounded">ESC</kbd>
        </div>

        {/* 命令列表 */}
        <div className="max-h-80 overflow-y-auto p-1">
          {filtered.map((cmd, i) => {
            const Icon = cmd.icon
            const isActive = i === selectedIndex
            return (
              <button
                key={cmd.id}
                onMouseEnter={() => setSelectedIndex(i)}
                onClick={cmd.action}
                className={`w-full flex items-center gap-2.5 px-3 py-2 rounded-md text-sm transition-colors text-left cursor-pointer ${
                  isActive ? 'bg-accent text-foreground' : 'text-muted-foreground hover:bg-accent/50'
                }`}
              >
                <Icon className="h-4 w-4 shrink-0" />
                <span className="flex-1 truncate">{cmd.label}</span>
                {cmd.hint && <span className="text-xs text-muted-foreground/60">{cmd.hint}</span>}
              </button>
            )
          })}
          {filtered.length === 0 && (
            <p className="px-3 py-6 text-sm text-muted-foreground text-center">无匹配</p>
          )}
        </div>
      </div>
    </div>
  )
}
