/**
 * FileViewer — Monaco Editor 文件查看器
 *
 * 读取本地文件内容并通过 Monaco Editor 渲染。
 * 捕获用户选区，通过 CustomEvent 传递给 useUserContext。
 */

import { useState, useEffect, useCallback } from 'react'
import Editor from '@monaco-editor/react'
import { readFileContent, languageFromPath, isBinaryPath, isElectron } from '@/api/fs'

interface FileViewerProps {
  filePath: string
}

export function FileViewer({ filePath }: FileViewerProps) {
  const [content, setContent] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)

  const language = languageFromPath(filePath)
  const fileName = filePath.split(/[\\/]/).pop() ?? filePath

  useEffect(() => {
    let cancelled = false
    setContent(null)
    setError(null)

    if (isBinaryPath(filePath)) {
      setError('此文件格式不支持预览')
      return
    }

    if (!isElectron()) {
      setError('仅在桌面端可用')
      return
    }

    readFileContent(filePath)
      .then((text) => { if (!cancelled) setContent(text) })
      .catch((err) => { if (!cancelled) setError(String(err)) })

    return () => { cancelled = true }
  }, [filePath])

  const handleEditorMount = useCallback((editor: any) => {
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
