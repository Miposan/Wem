/**
 * IDE 上下文采集（事件驱动快照 + 500ms 防抖）
 *
 * 采集当前活动文件 / 光标 / 选区 / 打开的标签，产出 Codex 形状 JSON
 *（wem-tui/src/ide_context.rs 的客户端就是这个形状——两条链路共用一种形状）。
 * 去向二：IPC server 响应本地客户端（TUI）的拉取；
 * 去向一（上报 daemon）由 webview 侧完成（它持有当前会话 id——宿主不知道会话）。
 */
import * as vscode from 'vscode'

interface Position {
  line: number
  character: number
}
interface Range {
  start: Position
  end: Position
}
interface FileDescriptor {
  label: string
  path: string
  fsPath: string
}
interface ActiveFile extends FileDescriptor {
  selection: Range
  activeSelectionContent: string
  selections: Range[]
}
export interface IdeContextJson {
  activeFile?: ActiveFile
  openTabs: FileDescriptor[]
}

/** 选区内容上限（防超大选择拖垮消息；对齐 TUI 侧渲染上限的量级） */
const MAX_SELECTION_CHARS = 40_000
const MAX_OPEN_TABS = 100

export class IdeContextCollector {
  private timer?: NodeJS.Timeout

  constructor(private readonly onUpdate: (ctx: IdeContextJson) => void) {
    const schedule = () => this.schedule()
    vscode.window.onDidChangeTextEditorSelection(schedule)
    vscode.window.onDidChangeActiveTextEditor(schedule)
    vscode.window.onDidChangeVisibleTextEditors(schedule)
  }

  private schedule(): void {
    if (this.timer) clearTimeout(this.timer)
    // 500ms 防抖：拖动选择、连续切文件只算一次
    this.timer = setTimeout(() => {
      this.timer = undefined
      this.onUpdate(this.current())
    }, 500)
  }

  /** 当前快照（IPC 拉取与推送共用同一产出） */
  current(): IdeContextJson {
    const editor = vscode.window.activeTextEditor
    let activeFile: ActiveFile | undefined
    if (editor) {
      const doc = editor.document
      const desc = describe(doc.uri)
      const sel = editor.selection
      let content = doc.getText(sel)
      if (content.length > MAX_SELECTION_CHARS) content = content.slice(0, MAX_SELECTION_CHARS)
      activeFile = {
        ...desc,
        selection: {
          start: { line: sel.start.line, character: sel.start.character },
          end: { line: sel.end.line, character: sel.end.character },
        },
        activeSelectionContent: content,
        // 多光标取全部选区（无多光标时即 [主选区]）
        selections: editor.selections.map((s) => ({
          start: { line: s.start.line, character: s.start.character },
          end: { line: s.end.line, character: s.end.character },
        })),
      }
    }
    const openTabs: FileDescriptor[] = vscode.window.visibleTextEditors
      .slice(0, MAX_OPEN_TABS)
      .map((e) => describe(e.document.uri))
    return { activeFile, openTabs }
  }
}

/** 文件描述：label = 文件名、path = 工作区相对、fsPath = 绝对（Codex 形状） */
function describe(uri: vscode.Uri): FileDescriptor {
  const base = uri.path.split('/').pop() ?? uri.path
  let rel = base
  const root = vscode.workspace.getWorkspaceFolder(uri)
  if (root) {
    rel = vscode.workspace.asRelativePath(uri, false)
  }
  return { label: base, path: rel, fsPath: uri.fsPath }
}
