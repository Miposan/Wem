/**
 * ChatApp — VSCode 面板的聊天组装
 *
 * 复用 wem-web 的 agentStore（会话状态机）+ ChatView（渲染）：
 * - 宿主告知 workspace 根后写进 projectStore，agentStore 按它锚定会话
 * - IDE 上下文经本组件节流上报（宿主采集、webview 上报——宿主不知道会话）
 * - 选区命令的 prefill 消息直接发送（引用块 + 问题）
 */
import { useEffect, useState } from 'react'
import { useAgentStore } from '@/stores/agentStore'
import { useModelStore } from '@/stores/modelStore'
import { useProjectStore } from '@/stores/projectStore'
import { ChatView, type ChatCommand } from '@/components/agent/ChatView'
import {
  currentHostState,
  onHostState,
  onIdeContext,
  onPrefill,
  rpc,
  setSessionId,
} from './bridge'

const COMMANDS: ChatCommand[] = [
  { name: '/new', desc: '新建会话' },
  { name: '/compact', desc: '压缩上下文' },
  { name: '/permissions', desc: '查看权限规则' },
  { name: '/clear', desc: '清空视图' },
]

/** Codex 形状的 IDE 上下文 → <wem_context source="ide"> 文本块 */
function renderIdeContext(ctx: unknown): string {
  const c = ctx as {
    activeFile?: {
      label: string
      path: string
      selection?: { start: { line: number; character: number } }
      activeSelectionContent?: string
    }
    openTabs?: Array<{ path: string }>
  }
  const lines: string[] = []
  if (c.activeFile) {
    lines.push(`active_file: ${c.activeFile.label}`)
    const sel = c.activeFile.activeSelectionContent
    if (sel && sel.trim()) {
      lines.push('active_selection:')
      lines.push(sel)
    } else if (c.activeFile.selection) {
      const s = c.activeFile.selection.start
      lines.push(`cursor: ${c.activeFile.path} line ${s.line}, column ${s.character}`)
    }
  }
  if (c.openTabs && c.openTabs.length > 0) {
    lines.push('open_tabs:')
    for (const t of c.openTabs.slice(0, 100)) lines.push(`- ${t.path}`)
  }
  if (lines.length === 0) return ''
  return `<wem_context source="ide">\n${lines.join('\n')}\n</wem_context>`
}

export function ChatApp(): React.ReactElement {
  const store = useAgentStore()
  const modelStore = useModelStore()
  const [ready, setReady] = useState(false)

  // 宿主状态：workspace 根写进 projectStore（agentStore 的会话锚定依赖它）
  useEffect(() => {
    let inited = false
    const tryInit = (s: { workspace: string | null; daemon: string }): void => {
      if (s.workspace) useProjectStore.setState({ dir: s.workspace })
      if (s.daemon === 'connected' && s.workspace && !inited) {
        inited = true
        void useAgentStore
          .getState()
          .init()
          .then(() => {
            setSessionId(useAgentStore.getState().ctx.sessionId)
            setReady(true)
          })
      }
    }
    const off = onHostState(tryInit)
    tryInit(currentHostState())
    return off
  }, [])

  // 会话切换同步给 bridge（electronFS.readdir 的寻址）
  useEffect(() => {
    setSessionId(store.ctx.sessionId)
  }, [store.ctx.sessionId])

  // IDE 上下文上报（节流 800ms；会话存在才报）
  useEffect(() => {
    let last = 0
    return onIdeContext((ctx) => {
      const sid = useAgentStore.getState().ctx.sessionId
      if (!sid) return
      const now = Date.now()
      if (now - last < 800) return
      last = now
      const text = renderIdeContext(ctx)
      if (!text) return
      void rpc('session.update_context', {
        session_id: sid,
        context: { ide_context: text },
      }).catch(() => {})
    })
  }, [])

  // 选区命令的预填 → 直接发送（引用块消息）
  useEffect(() => {
    return onPrefill((text) => {
      void useAgentStore.getState().send(text)
    })
  }, [])

  if (!ready) {
    const s = currentHostState()
    const hint =
      s.daemon === 'connected'
        ? '正在准备会话…'
        : s.error
          ? `daemon 未连接：${s.error}`
          : '正在连接 Wem daemon…'
    return (
      <div className="flex h-screen items-center justify-center p-4 text-sm text-muted-foreground">
        {hint}
      </div>
    )
  }

  return (
    <ChatView
      ctx={store.ctx}
      variant="project"
      header={null}
      commands={COMMANDS}
      models={modelStore.models}
      model={store.model}
      thinking={store.thinking}
      placeholder="给 Wem 下指令…（/ 命令 · @ 引用）"
      emptyTitle="Wem"
      emptyHint="描述任务、粘贴代码，或在编辑器里右键把选区发给它"
      onSend={(t) => void store.send(t)}
      onAbort={() => void store.abort()}
      onApprove={(d) => void store.approve(d)}
      onToggleEntry={store.toggleEntry}
      onCommand={(name) => {
        const s = useAgentStore.getState()
        if (name === '/new') void s.newSession()
        else if (name === '/compact') void s.compact()
        else if (name === '/permissions') void s.showPermissions()
        else if (name === '/clear') s.clearEntries()
      }}
      onSetModel={(m) => void store.setModel(m)}
      onSetThinking={(l) => void store.setThinking(l)}
    />
  )
}
