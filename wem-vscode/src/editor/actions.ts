/**
 * 编辑器动作：选区 → 面板消息（引用块在前、问题在后）
 *
 * 选区文本以引用块形式进消息（带 文件:行号 头），模型读起来与 Claude Code
 * 的引用习惯一致；结构化快照（起止行列 + 完整选区）同时走 ide-context
 * 通道上报，两处都能拿到，不依赖拼接格式。
 */
import * as vscode from 'vscode'

/** 引用块 + 问题（无问题时的默认文案由命令给） */
export function selectionMessage(question: string): string | null {
  const editor = vscode.window.activeTextEditor
  if (!editor || editor.selection.isEmpty) return null
  const doc = editor.document
  const sel = editor.selection
  const text = doc.getText(sel)
  if (!text.trim()) return null
  const file = vscode.workspace.asRelativePath(doc.uri, false)
  const startLine = sel.start.line + 1
  const endLine = sel.end.line + 1
  const lang = doc.languageId
  const header = startLine === endLine ? `${file}:${startLine}` : `${file}:${startLine}-${endLine}`
  return `> ${header}\n\`\`\`${lang}\n${text}\n\`\`\`\n\n${question}`
}
