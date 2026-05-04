/**
 * settingsStore — 统一设置管理
 *
 * 策略B：后端优先 + localStorage 缓存。
 * 启动时从后端加载 → 存 localStorage 缓存 → 修改时先写后端，成功后更新缓存。
 * keybindings 作为 settings 的一部分存储在同一个 settings.json 中。
 */

import {
  createContext,
  useContext,
  useState,
  useCallback,
  useEffect,
  useMemo,
  type ReactNode,
} from 'react'
import * as settingsApi from '@/api/settings'
import * as shortcutRegistry from '@/components/editor/core/shortcuts/registry'
import type { ShortcutBinding } from '@/components/editor/core/shortcuts/types'

// ─── Settings 类型 ────────────────────────────────────────────

export interface EditorSettings {
  headingNumbering: boolean
  codeBlockWrap: boolean
  fontSize: number
  lineHeight: number
}

export interface AgentSettings {
  model: string
  temperature: number
  maxSteps: number
  maxContextTokens: number
  systemPrompt: string
}

export interface WemSettings {
  editor: EditorSettings
  agent: AgentSettings
  keybindings?: Record<string, ShortcutBinding>
}

const DEFAULT_EDITOR: EditorSettings = {
  headingNumbering: false,
  codeBlockWrap: false,
  fontSize: 16,
  lineHeight: 1.6,
}

const DEFAULT_AGENT: AgentSettings = {
  model: '',
  temperature: 0.3,
  maxSteps: 50,
  maxContextTokens: 200_000,
  systemPrompt: '',
}

const DEFAULT_SETTINGS: WemSettings = {
  editor: DEFAULT_EDITOR,
  agent: DEFAULT_AGENT,
}

// ─── 持久化（localStorage 缓存） ─────────────────────────────

const CACHE_KEY = 'wem-settings-cache'

function loadCache(): WemSettings {
  try {
    const raw = localStorage.getItem(CACHE_KEY)
    if (!raw) return DEFAULT_SETTINGS
    const parsed = JSON.parse(raw)
    return {
      editor: { ...DEFAULT_EDITOR, ...parsed.editor },
      agent: { ...DEFAULT_AGENT, ...parsed.agent },
      keybindings: parsed.keybindings,
    }
  } catch {
    return DEFAULT_SETTINGS
  }
}

function saveCache(settings: WemSettings) {
  try {
    localStorage.setItem(CACHE_KEY, JSON.stringify(settings))
  } catch { /* ignore */ }
}

// ─── Context ──────────────────────────────────────────────────

interface SettingsContextValue {
  settings: WemSettings
  loaded: boolean
  updateEditor: <K extends keyof EditorSettings>(key: K, value: EditorSettings[K]) => void
  updateAgent: <K extends keyof AgentSettings>(key: K, value: AgentSettings[K]) => void
  updateKeybindings: (bindings: Record<string, ShortcutBinding>) => void
  resetEditor: () => void
  resetAgent: () => void
  resetKeybindings: () => void
}

const SettingsContext = createContext<SettingsContextValue | null>(null)

// ─── Provider ─────────────────────────────────────────────────

export function SettingsProvider({ children }: { children: ReactNode }) {
  const [settings, setSettings] = useState<WemSettings>(loadCache)
  const [loaded, setLoaded] = useState(false)

  // 启动时从后端加载（仅一次）
  useEffect(() => {
    settingsApi.getSettings().then((remote) => {
      const merged: WemSettings = {
        editor: { ...DEFAULT_EDITOR, ...(remote.editor as Partial<EditorSettings>) },
        agent: { ...DEFAULT_AGENT, ...(remote.agent as Partial<AgentSettings>) },
        keybindings: remote.keybindings as Record<string, ShortcutBinding> | undefined,
      }
      setSettings(merged)
      saveCache(merged)
      if (merged.keybindings) {
        shortcutRegistry.importCustomBindings(merged.keybindings)
      }
      setLoaded(true)
    }).catch(() => {
      setLoaded(true)
    })
  }, [])

  // settings 变化时同步到 localStorage
  useEffect(() => { saveCache(settings) }, [settings])

  // 后端写入（不阻塞 UI）
  const persistToBackend = useCallback((s: WemSettings) => {
    settingsApi.saveSettings(s as unknown as Record<string, unknown>).catch(() => {})
  }, [])

  const updateEditor = useCallback(
    <K extends keyof EditorSettings>(key: K, value: EditorSettings[K]) => {
      setSettings(prev => {
        const next = { ...prev, editor: { ...prev.editor, [key]: value } }
        persistToBackend(next)
        return next
      })
    },
    [persistToBackend],
  )

  const updateAgent = useCallback(
    <K extends keyof AgentSettings>(key: K, value: AgentSettings[K]) => {
      setSettings(prev => {
        const next = { ...prev, agent: { ...prev.agent, [key]: value } }
        persistToBackend(next)
        return next
      })
    },
    [persistToBackend],
  )

  const updateKeybindings = useCallback(
    (bindings: Record<string, ShortcutBinding>) => {
      setSettings(prev => {
        const next = { ...prev, keybindings: bindings }
        persistToBackend(next)
        return next
      })
    },
    [persistToBackend],
  )

  const resetEditor = useCallback(() => {
    setSettings(prev => {
      const next = { ...prev, editor: DEFAULT_EDITOR }
      persistToBackend(next)
      return next
    })
  }, [persistToBackend])

  const resetAgent = useCallback(() => {
    setSettings(prev => {
      const next = { ...prev, agent: DEFAULT_AGENT }
      persistToBackend(next)
      return next
    })
  }, [persistToBackend])

  const resetKeybindings = useCallback(() => {
    shortcutRegistry.resetAll()
    setSettings(prev => {
      const next = { ...prev, keybindings: {} }
      persistToBackend(next)
      return next
    })
  }, [persistToBackend])

  const value = useMemo(() => ({
    settings,
    loaded,
    updateEditor,
    updateAgent,
    updateKeybindings,
    resetEditor,
    resetAgent,
    resetKeybindings,
  }), [settings, loaded, updateEditor, updateAgent, updateKeybindings, resetEditor, resetAgent, resetKeybindings])

  return (
    <SettingsContext.Provider value={value}>
      {children}
    </SettingsContext.Provider>
  )
}

export function useSettings(): SettingsContextValue {
  const ctx = useContext(SettingsContext)
  if (!ctx) throw new Error('useSettings must be used within SettingsProvider')
  return ctx
}
