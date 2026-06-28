import { useState, useCallback, useEffect } from 'react'
import { useSettingsStore } from '@/stores/settingsStore'
import { useShortcuts } from '@/components/editor/core/shortcuts/useShortcuts'
import { SHORTCUT_CATEGORIES, type ShortcutBinding } from '@/components/editor/core/shortcuts/types'
import * as R from '@/components/editor/core/shortcuts/registry'

// ─── 键帽组件 ──────────────────────────────────────────────────

function KeyCap({ children }: { children: React.ReactNode }) {
  return (
    <kbd className="inline-flex items-center justify-center h-6 min-w-[24px] px-1.5 text-xs font-mono bg-muted rounded border border-border">
      {children}
    </kbd>
  )
}

function BindingDisplay({ binding }: { binding: ShortcutBinding }) {
  const parts = R.bindingToParts(binding)
  return (
    <div className="flex items-center gap-0.5">
      {parts.map((part, i) => (
        <span key={i} className="flex items-center gap-0.5">
          {i > 0 && <span className="text-xs text-muted-foreground mx-0.5">+</span>}
          <KeyCap>{part}</KeyCap>
        </span>
      ))}
    </div>
  )
}

// ─── 录制输入组件 ──────────────────────────────────────────────

function RecordingInput({
  onCapture,
  onCancel,
}: {
  onCapture: (binding: ShortcutBinding) => void
  onCancel: () => void
}) {
  useEffect(() => {
    const handler = (e: KeyboardEvent) => {
      e.preventDefault()
      e.stopPropagation()
      if (e.key === 'Escape') { onCancel(); return }
      const binding = R.eventToBinding(e)
      if (binding) onCapture(binding)
    }
    window.addEventListener('keydown', handler, true)
    return () => window.removeEventListener('keydown', handler, true)
  }, [onCapture, onCancel])

  return (
    <div className="flex items-center gap-2 h-7 px-2 rounded border border-primary bg-primary/5 text-xs text-primary animate-pulse">
      按下快捷键…
      <span className="ml-auto text-primary/60">Esc 取消</span>
    </div>
  )
}

// ─── 单行快捷键 ────────────────────────────────────────────────

function ShortcutRow({ id, label, binding, modified }: {
  id: string
  label: string
  binding: ShortcutBinding
  modified: boolean
}) {
  const updateKeybindings = useSettingsStore(s => s.updateKeybindings)
  const [recording, setRecording] = useState(false)
  const [conflict, setConflict] = useState<R.ConflictResult | null>(null)
  const [pendingBinding, setPendingBinding] = useState<ShortcutBinding | null>(null)

  const saveBinding = useCallback((newBinding: ShortcutBinding, force = false) => {
    const result = R.setBinding(id, newBinding, force)
    if (result.conflict) {
      setPendingBinding(newBinding)
      setConflict(result)
      return
    }
    setConflict(null)
    setPendingBinding(null)
    setRecording(false)
    updateKeybindings(R.exportCustomBindings())
  }, [id, updateKeybindings])

  const handleCapture = useCallback((newBinding: ShortcutBinding) => {
    saveBinding(newBinding)
  }, [saveBinding])

  const handleOverride = useCallback(() => {
    if (pendingBinding && conflict?.conflictingId) {
      // 先重置被冲突的快捷键，再强制保存当前绑定
      R.resetBinding(conflict.conflictingId)
      saveBinding(pendingBinding, true)
    }
  }, [pendingBinding, conflict, saveBinding])

  const handleCancel = useCallback(() => {
    setConflict(null)
    setPendingBinding(null)
    setRecording(false)
  }, [])

  const handleReset = useCallback(() => {
    R.resetBinding(id)
    updateKeybindings(R.exportCustomBindings())
  }, [id, updateKeybindings])

  if (conflict?.conflict) {
    return (
      <div className="flex items-center justify-between gap-4 py-1.5 px-2 -mx-2 rounded bg-destructive/5 border border-destructive/20">
        <div className="min-w-0">
          <span className="text-sm">{label}</span>
          {pendingBinding && <span className="ml-2 text-xs"><BindingDisplay binding={pendingBinding} /></span>}
          <p className="text-xs text-destructive">
            与「{conflict.conflictingWith}」冲突
          </p>
        </div>
        <div className="flex items-center gap-2 shrink-0">
          <button
            onClick={handleOverride}
            className="text-xs px-2 py-1 rounded bg-destructive/10 text-destructive hover:bg-destructive/20 cursor-pointer"
          >
            覆盖
          </button>
          <button
            onClick={handleCancel}
            className="text-xs px-2 py-1 rounded bg-muted text-muted-foreground hover:text-foreground cursor-pointer"
          >
            取消
          </button>
        </div>
      </div>
    )
  }

  return (
    <div className="flex items-center justify-between gap-4 py-1.5">
      <span className="text-sm">{label}</span>
      <div className="flex items-center gap-2 shrink-0">
        {recording ? (
          <RecordingInput
            onCapture={handleCapture}
            onCancel={() => setRecording(false)}
          />
        ) : (
          <>
            <button
              onClick={() => setRecording(true)}
              className="cursor-pointer hover:opacity-70 transition-opacity"
              title="点击修改快捷键"
            >
              <BindingDisplay binding={binding} />
            </button>
            {modified && (
              <button
                onClick={handleReset}
                className="text-xs text-muted-foreground hover:text-foreground cursor-pointer"
                title="恢复默认"
              >
                重置
              </button>
            )}
          </>
        )}
      </div>
    </div>
  )
}

// ─── 快捷键面板 ────────────────────────────────────────────────

export function ShortcutPanel() {
  const resetKeybindings = useSettingsStore(s => s.resetKeybindings)
  const all = useShortcuts()

  return (
    <div className="space-y-6">
      {SHORTCUT_CATEGORIES.map(cat => {
        const items = all.filter(s => s.category === cat.id)
        return (
          <div key={cat.id}>
            <h3 className="text-sm font-medium text-foreground/80 mb-3">{cat.label}</h3>
            <div className="space-y-1">
              {items.map(s => (
                <ShortcutRow
                  key={s.id}
                  id={s.id}
                  label={s.label}
                  binding={s.binding}
                  modified={R.isModified(s.id)}
                />
              ))}
            </div>
          </div>
        )
      })}

      <div className="pt-2">
        <button
          type="button"
          onClick={resetKeybindings}
          className="text-xs text-muted-foreground hover:text-foreground transition-colors cursor-pointer"
        >
          恢复全部默认快捷键
        </button>
      </div>
    </div>
  )
}
