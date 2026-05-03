/**
 * settingsStore — 统一设置管理
 *
 * 所有前端设置集中管理，localStorage 持久化。
 * 主题设置仍由 ThemeProvider 管理（职责独立），设置面板通过 useTheme 联动。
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

// ─── Settings 类型 ───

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
}

const DEFAULT_SETTINGS: WemSettings = {
  editor: {
    headingNumbering: false,
    codeBlockWrap: false,
    fontSize: 16,
    lineHeight: 1.6,
  },
  agent: {
    model: '',
    temperature: 0.3,
    maxSteps: 50,
    maxContextTokens: 200_000,
    systemPrompt: '',
  },
}

// ─── 持久化 ───

const STORAGE_KEY = 'wem-settings'
const CURRENT_VERSION = 2

interface PersistedSettings {
  version: number
  data: WemSettings
}

function migrate(data: Record<string, unknown>, version: number): WemSettings {
  let settings = { ...DEFAULT_SETTINGS }
  if (version >= 1) {
    settings.editor = { ...DEFAULT_SETTINGS.editor, ...(data.editor as Partial<EditorSettings>) }
  }
  // version 1 → 2: add agent settings
  if (version >= 2) {
    settings.agent = { ...DEFAULT_SETTINGS.agent, ...(data.agent as Partial<AgentSettings>) }
  }
  return settings
}

function loadSettings(): WemSettings {
  try {
    const raw = localStorage.getItem(STORAGE_KEY)
    if (!raw) return DEFAULT_SETTINGS
    const parsed = JSON.parse(raw) as PersistedSettings
    return migrate(parsed.data as Record<string, unknown>, parsed.version)
  } catch {
    return DEFAULT_SETTINGS
  }
}

function saveSettings(settings: WemSettings) {
  try {
    const persisted: PersistedSettings = { version: CURRENT_VERSION, data: settings }
    localStorage.setItem(STORAGE_KEY, JSON.stringify(persisted))
  } catch { /* ignore */ }
}

// ─── Context ───

interface SettingsContextValue {
  settings: WemSettings
  updateEditor: <K extends keyof EditorSettings>(key: K, value: EditorSettings[K]) => void
  updateAgent: <K extends keyof AgentSettings>(key: K, value: AgentSettings[K]) => void
  resetEditor: () => void
  resetAgent: () => void
}

const SettingsContext = createContext<SettingsContextValue | null>(null)

// ─── Provider ───

export function SettingsProvider({ children }: { children: ReactNode }) {
  const [settings, setSettings] = useState<WemSettings>(loadSettings)

  useEffect(() => { saveSettings(settings) }, [settings])

  const updateEditor = useCallback(
    <K extends keyof EditorSettings>(key: K, value: EditorSettings[K]) => {
      setSettings(prev => ({
        ...prev,
        editor: { ...prev.editor, [key]: value },
      }))
    },
    [],
  )

  const updateAgent = useCallback(
    <K extends keyof AgentSettings>(key: K, value: AgentSettings[K]) => {
      setSettings(prev => ({
        ...prev,
        agent: { ...prev.agent, [key]: value },
      }))
    },
    [],
  )

  const resetEditor = useCallback(() => {
    setSettings(prev => ({
      ...prev,
      editor: DEFAULT_SETTINGS.editor,
    }))
  }, [])

  const resetAgent = useCallback(() => {
    setSettings(prev => ({
      ...prev,
      agent: DEFAULT_SETTINGS.agent,
    }))
  }, [])

  const value = useMemo(() => ({
    settings,
    updateEditor,
    updateAgent,
    resetEditor,
    resetAgent,
  }), [settings, updateEditor, updateAgent, resetEditor, resetAgent])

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
