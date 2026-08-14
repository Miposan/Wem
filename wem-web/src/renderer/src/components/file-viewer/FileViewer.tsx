/**
 * FileViewer — Monaco Editor 文件查看器
 *
 * 读取本地文件内容并通过 Monaco Editor 渲染。
 * 捕获用户选区，通过 CustomEvent 传递给 useUserContext。
 */

import { useState, useEffect, useCallback } from 'react'
import Editor, { type OnMount } from '@monaco-editor/react'
import type { editor as MonacoEditor } from 'monaco-editor'
import { readFileContent, languageFromPath, isBinaryPath, isElectron } from '@/api/fs'

interface FileViewerProps {
  filePath: string
}

export function FileViewer({ filePath }: FileViewerProps) {
  const [content, setContent] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  // 文件性质派生的同步错误（纯函数判断，随 filePath 变化）
  const staticError = isBinaryPath(filePath)
    ? '此文件格式不支持预览'
    : !isElectron() ? '仅在桌面端可用' : null
  // 渲染期跟随 filePath 重置（React 官方模式，无级联渲染）：
  // 切换文件清空旧内容；同步错误（二进制/非桌面端）也在此设置
  const [loadedPath, setLoadedPath] = useState(filePath)
  const [loadedStaticError, setLoadedStaticError] = useState(staticError)
  if (loadedPath !== filePath || loadedStaticError !== staticError) {
    setLoadedPath(filePath)
    setLoadedStaticError(staticError)
    setContent(null)
    setError(staticError)
  }

  const language = languageFromPath(filePath)
  const fileName = filePath.split(/[\\/]/).pop() ?? filePath

  // 异步读文件（回调里的 setState = 订阅外部系统，合法）
  useEffect(() => {
    if (staticError) return
    let cancelled = false
    readFileContent(filePath)
      .then((text) => { if (!cancelled) setContent(text) })
      .catch((err) => { if (!cancelled) setError(String(err)) })
    return () => { cancelled = true }
  }, [filePath, staticError])

  const handleEditorMount = useCallback<OnMount>((editor: MonacoEditor.IStandaloneCodeEditor) => {
    editor.onDidChangeCursorSelection(() => {
      const selection = editor.getSelection()
      if (!selection || selection.isEmpty()) {
        window.dispatchEvent(new CustomEvent('wem:file-selection', { detail: { text: undefined } }))
        return
      }
      const text = editor.getModel()?.getValueInRange(selection) ?? ''
      window.dispatchEvent(new CustomEvent('wem:file-selection', {
        detail: { text, filePath },
      }))
    })
  }, [filePath])

  if (error) {
    return (
      <div className="flex-1 flex flex-col items-center justify-center text-muted-foreground gap-2">
        <span className="text-3xl">📎</span>
        <p className="text-sm">{error}</p>
        <p className="text-xs text-muted-foreground/60">{fileName}</p>
      </div>
    )
  }

  if (content === null) {
    return (
      <div className="flex-1 flex items-center justify-center text-muted-foreground">
        <p className="text-sm">加载中…</p>
      </div>
    )
  }

  return (
    <div className="flex-1 min-h-0">
      <Editor
        height="100%"
        language={language}
        value={content}
        theme="vs-dark"
        onMount={handleEditorMount}
        options={{
          readOnly: true,
          minimap: { enabled: true },
          fontSize: 14,
          lineNumbers: 'on',
          scrollBeyondLastLine: false,
          wordWrap: 'on',
          padding: { top: 8 },
          renderLineHighlight: 'all',
          smoothScrolling: true,
          cursorBlinking: 'smooth',
        }}
      />
    </div>
  )
}
