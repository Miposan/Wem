/**
 * settingsStore — 统一设置管理（后端优先 + localStorage 缓存）。
 * keybindings/shortcuts 随老 editor 移除（待编辑器重写时重新设计）。
 */
import { create } from 'zustand'
import { persist } from 'zustand/middleware'
import * as settingsApi from '@/api/settings'

export interface EditorSettings {
  headingNumbering: boolean
  codeBlockWrap: boolean
  fontSize: number
  lineHeight: number
}

export interface WemSettings {
  editor: EditorSettings
}

const DEFAULT_EDITOR: EditorSettings = {
  headingNumbering: false,
  codeBlockWrap: false,
  fontSize: 16,
  lineHeight: 1.6,
}

const DEFAULT_SETTINGS: WemSettings = {
  editor: DEFAULT_EDITOR,
}

interface SettingsStore {
  settings: WemSettings
  loaded: boolean
  loadRemote: () => Promise<void>
  updateEditor: <K extends keyof EditorSettings>(key: K, value: EditorSettings[K]) => void
  resetEditor: () => void
}

export const useSettingsStore = create<SettingsStore>()(
  persist(
    (set, get) => ({
      settings: DEFAULT_SETTINGS,
      loaded: false,

      loadRemote: async () => {
        try {
          const remote = await settingsApi.getSettings()
          set({
            settings: {
              editor: { ...DEFAULT_EDITOR, ...(remote.editor as Partial<EditorSettings>) },
            },
            loaded: true,
          })
        } catch {
          set({ loaded: true })
        }
      },

      updateEditor: (key, value) => {
        const next = { ...get().settings, editor: { ...get().settings.editor, [key]: value } }
        set({ settings: next })
        settingsApi.saveSettings(next).catch(() => {})
      },

      resetEditor: () => {
        const next = { ...get().settings, editor: DEFAULT_EDITOR }
        set({ settings: next })
        settingsApi.saveSettings(next).catch(() => {})
      },

    }),
    {
      name: 'wem-settings-cache',
      partialize: (s) => ({ settings: s.settings }),
    },
  ),
)
