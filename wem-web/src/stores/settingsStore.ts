/**
 * settingsStore — 统一设置管理
 *
 * 策略B：后端优先 + localStorage 缓存。
 *   - store 创建时由 persist 从 localStorage 恢复缓存（快速首屏）
 *   - App 挂载时调用 loadRemote() 从后端拉取并覆盖（后端为真相源）
 *   - 修改时先更新本地 state（persist 自动落盘 cache），再 fire-and-forget 写后端
 *
 * keybindings 作为 settings 的一部分存储在同一个 settings.json 中。
 */

import { create } from 'zustand'
import { persist } from 'zustand/middleware'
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

// ─── Store ───

interface SettingsStore {
  settings: WemSettings
  loaded: boolean
  loadRemote: () => Promise<void>
  updateEditor: <K extends keyof EditorSettings>(key: K, value: EditorSettings[K]) => void
  updateAgent: <K extends keyof AgentSettings>(key: K, value: AgentSettings[K]) => void
  updateKeybindings: (bindings: Record<string, ShortcutBinding>) => void
  resetEditor: () => void
  resetAgent: () => void
  resetKeybindings: () => void
}

export const useSettingsStore = create<SettingsStore>()(
  persist(
    (set, get) => ({
      settings: DEFAULT_SETTINGS,
      loaded: false,

      // 启动时从后端拉取并合并（后端为真相源）
      loadRemote: async () => {
        try {
          const remote = await settingsApi.getSettings()
          const merged: WemSettings = {
            editor: { ...DEFAULT_EDITOR, ...(remote.editor as Partial<EditorSettings>) },
            agent: { ...DEFAULT_AGENT, ...(remote.agent as Partial<AgentSettings>) },
            keybindings: remote.keybindings as Record<string, ShortcutBinding> | undefined,
          }
          set({ settings: merged, loaded: true })
          if (merged.keybindings) {
            shortcutRegistry.importCustomBindings(merged.keybindings)
          }
        } catch {
          set({ loaded: true })
        }
      },

      updateEditor: (key, value) => {
        const next = { ...get().settings, editor: { ...get().settings.editor, [key]: value } }
        set({ settings: next })
        settingsApi.saveSettings(next).catch(() => {})
      },

      updateAgent: (key, value) => {
        const next = { ...get().settings, agent: { ...get().settings.agent, [key]: value } }
        set({ settings: next })
        settingsApi.saveSettings(next).catch(() => {})
      },

      updateKeybindings: (bindings) => {
        const next = { ...get().settings, keybindings: bindings }
        set({ settings: next })
        settingsApi.saveSettings(next).catch(() => {})
      },

      resetEditor: () => {
        const next = { ...get().settings, editor: DEFAULT_EDITOR }
        set({ settings: next })
        settingsApi.saveSettings(next).catch(() => {})
      },

      resetAgent: () => {
        const next = { ...get().settings, agent: DEFAULT_AGENT }
        set({ settings: next })
        settingsApi.saveSettings(next).catch(() => {})
      },

      resetKeybindings: () => {
        shortcutRegistry.resetAll()
        const next = { ...get().settings, keybindings: {} }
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
