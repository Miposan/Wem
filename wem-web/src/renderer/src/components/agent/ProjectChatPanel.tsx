/**
 * ProjectChatPanel — 项目对话面板（● tab 容器）
 *
 * 多会话流程（agentStore）：绑定当前工作空间，可切换 / 新建 / 删除，
 * 可跨项目查看全部会话（助手会话不在视野内）。渲染委托 ChatView。
 */
import { useEffect, useState } from 'react'
import { Sparkles, History, Plus, Trash2, Folder } from 'lucide-react'
import { useAgentStore } from '@/stores/agentStore'
import { useModelStore } from '@/stores/modelStore'
import { useProjectStore } from '@/stores/projectStore'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { ChatView, type ChatCommand } from './ChatView'
import type { SessionSummary } from '@/api/types'

const PROJECT_COMMANDS: ChatCommand[] = [
  { name: '/new', desc: '新建会话' },
  { name: '/model', desc: '切换模型 / 思考' },
  { name: '/compact', desc: '压缩上下文' },
  { name: '/permissions', desc: '查看权限规则' },
  { name: '/clear', desc: '清空当前对话' },
]

export function ProjectChatPanel() {
  const store = useAgentStore()
  const models = useModelStore((s) => s.models)
  const dir = useProjectStore((s) => s.dir)

  useEffect(() => {
    void useAgentStore.getState().init()
  }, [])

  // 项目 tab 未选工作空间：引导（助手 tab 不受影响——这正是双入口的意义）
  if (!dir) {
    return (
      <div className="flex-1 flex flex-col items-center justify-center text-center gap-3 bg-background">
        <div className="w-12 h-12 rounded-xl bg-primary/10 flex items-center justify-center">
          <Sparkles className="h-6 w-6 text-primary/40" />
        </div>
        <div>
          <p className="text-sm font-medium text-foreground">项目对话需要一个工作空间</p>
          <p className="text-xs text-muted-foreground mt-1">
            点左上角选择或打开一个项目目录；随时可用的<span className="text-foreground">助手</span>不依赖项目（✦）
          </p>
        </div>
      </div>
    )
  }

  const onCommand = (name: string) => {
    const s = useAgentStore.getState()
    if (name === '/new') void s.newSession()
    else if (name === '/compact') void s.compact()
    else if (name === '/permissions') void s.showPermissions()
    else if (name === '/clear') s.clearEntries()
  }

  return (
    <ChatView
      ctx={store.ctx}
      variant="project"
      models={models}
      model={store.model}
      thinking={store.thinking}
      commands={PROJECT_COMMANDS}
      placeholder="发送消息…（/ 命令 · @ 引用）"
      emptyTitle="开始对话"
      emptyHint="可以读写文件、编辑知识库文档、执行命令、搜索网页"
      header={<SessionHeader />}
      onSend={(text) => void store.send(text)}
      onAbort={() => void store.abort()}
      onApprove={(d) => void store.approve(d)}
      onAnswerQuestions={(answers) => void store.answerQuestions(answers)}
      onToggleEntry={(id) => store.toggleEntry(id)}
      onCommand={onCommand}
      onSetModel={(m) => void store.setModel(m)}
      onSetThinking={(t) => void store.setThinking(t)}
    />
  )
}

/** 头部：会话切换 Popover + 新建（项目多会话专属） */
function SessionHeader() {
  const store = useAgentStore()
  const dir = useProjectStore((s) => s.dir)
  const [open, setOpen] = useState(false)
  const [scopeAll, setScopeAll] = useState(false)
  const sep = /[\\/]/
  const projectName = dir ? dir.split(sep).filter(Boolean).pop() : null
  const current = store.sessions.find((s) => s.id === store.ctx.sessionId)

  return (
    <>
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger
          render={
            <button
              className="flex-1 flex items-center gap-1.5 text-sm px-2 py-1 rounded-md hover:bg-accent/40 cursor-pointer text-left min-w-0"
              title={store.ctx.sessionId ?? ''}
            />
          }
        >
          <History className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
          <span className="truncate">{current?.title || `对话 · ${projectName ?? '未选项目'}`}</span>
          {current && (
            <span className="text-[11px] text-muted-foreground shrink-0">（{current.message_count}）</span>
          )}
        </PopoverTrigger>
        <PopoverContent align="start" className="p-0">
          <SessionList
            sessions={store.sessions}
            currentId={store.ctx.sessionId}
            scopeAll={scopeAll}
            onPick={async (id) => { setOpen(false); await store.switchSession(id) }}
            onDelete={async (id) => { await store.destroySession(id) }}
            onToggleScope={() => {
              const next = !scopeAll
              setScopeAll(next)
              void store.refreshSessions(next ? 'all' : 'project')
            }}
          />
        </PopoverContent>
      </Popover>
      {store.agents.length > 1 && (
        <select
          value={store.selectedAgent}
          onChange={(event) => void store.selectAgent(event.target.value)}
          className="shrink-0 max-w-[128px] rounded-md border border-border bg-background px-1.5 py-1 text-[11px]"
          title="切换主/子 Agent"
        >
          {store.agents.map((agent) => (
            <option key={agent.id} value={agent.id}>
              {agent.id === 'main'
                ? '主 Agent'
                : agent.name || agent.summary || agent.id.slice(0, 8)}
            </option>
          ))}
        </select>
      )}
      <button
        onClick={() => void store.newSession()}
        title="新建会话"
        className="shrink-0 w-7 h-7 flex items-center justify-center rounded-md text-muted-foreground hover:bg-accent hover:text-foreground transition-colors cursor-pointer"
      >
        <Plus className="h-4 w-4" />
      </button>
      {/* 项目 chip（ZCode 顶部上下文条；分支数据无 RPC 暂缺） */}
      {projectName && (
        <span
          className="shrink-0 flex items-center gap-1 text-[11px] text-muted-foreground bg-muted/40 rounded-md px-1.5 py-1 max-w-[140px] mr-1"
          title={dir ?? undefined}
        >
          <Folder className="h-3 w-3 shrink-0" />
          <span className="truncate">{projectName}</span>
        </span>
      )}
    </>
  )
}

/** 会话列表（项目会话；跨项目视图标注项目名） */
function SessionList({
  sessions, currentId, scopeAll, onPick, onDelete, onToggleScope,
}: {
  sessions: SessionSummary[]
  currentId: string | null
  scopeAll: boolean
  onPick: (id: string) => void
  onDelete: (id: string) => void
  onToggleScope: () => void
}) {
  const dir = useProjectStore((s) => s.dir)
  const sep = /[\\/]/
  const projectName = dir ? dir.split(sep).filter(Boolean).pop() ?? dir : null

  const sorted = [...sessions].sort((a, b) => b.updated_at.localeCompare(a.updated_at))
  // agentStore 已过滤助手会话（workspace NULL）；这里按当前视图再分
  const projectSessions = sorted.filter((s) => (scopeAll ? true : s.workspace === dir))

  return (
    <div className="w-80 p-1">
      <div className="flex items-center justify-between px-2 pt-1 pb-1.5">
        <p className="text-[11px] font-medium text-muted-foreground">
          {scopeAll ? '全部项目的会话' : `项目：${projectName ?? '—'}（${projectSessions.length}）`}
        </p>
        <button
          onClick={onToggleScope}
          className="text-[11px] text-muted-foreground hover:text-foreground cursor-pointer"
        >
          {scopeAll ? '只看本项目' : '显示全部项目'}
        </button>
      </div>
      <div className="max-h-72 overflow-y-auto">
        {projectSessions.map((s) => (
          <div
            key={s.id}
            className={`group flex items-center gap-2 rounded px-2 py-1.5 cursor-pointer ${
              s.id === currentId ? 'bg-accent/60' : 'hover:bg-accent/40'
            }`}
            onClick={() => onPick(s.id)}
          >
            <div className="flex-1 min-w-0">
              <p className="text-xs truncate text-foreground">{s.title || s.id.slice(0, 12)}</p>
              <p className="text-[10px] text-muted-foreground truncate">
                {scopeAll && s.workspace ? `${s.workspace.split(sep).pop()} · ` : ''}
                {s.message_count} 条 · {s.updated_at.slice(5, 16).replace('T', ' ')}
              </p>
            </div>
            <button
              onClick={(e) => { e.stopPropagation(); onDelete(s.id) }}
              title="删除会话"
              className="opacity-0 group-hover:opacity-100 shrink-0 w-6 h-6 flex items-center justify-center rounded text-muted-foreground hover:text-destructive transition-all cursor-pointer"
            >
              <Trash2 className="h-3.5 w-3.5" />
            </button>
          </div>
        ))}
        {projectSessions.length === 0 && (
          <p className="text-xs text-muted-foreground px-2 py-3 text-center">没有会话</p>
        )}
      </div>
    </div>
  )
}
