import { useState, useEffect } from 'react'
import {
  Dialog,
  DialogContent,
  DialogTitle,
} from '@/components/ui/dialog'
import { Settings, Paintbrush, Bot, Info, Keyboard } from 'lucide-react'
import { useSettingsStore } from '@/stores/settingsStore'
import { useTheme, type ThemeMode } from '@/theme'
import { Switch } from '@/components/ui/switch'
import { Label } from '@/components/ui/label'
import { Slider } from '@/components/ui/slider'
import { getAgentConfig, type AgentConfigInfo } from '@/api/agent'
import { ShortcutPanel } from './ShortcutPanel'

// ─── 分类定义 ───

type Category = 'editor' | 'shortcuts' | 'agent' | 'appearance' | 'about'

interface CategoryDef {
  id: Category
  label: string
  icon: typeof Settings
}

const CATEGORIES: CategoryDef[] = [
  { id: 'editor', label: '编辑器', icon: Settings },
  { id: 'shortcuts', label: '快捷键', icon: Keyboard },
  { id: 'agent', label: 'Agent', icon: Bot },
  { id: 'appearance', label: '外观', icon: Paintbrush },
  { id: 'about', label: '关于', icon: Info },
]

// ─── 分类面板 ───

function EditorPanel() {
  const settings = useSettingsStore(s => s.settings)
  const updateEditor = useSettingsStore(s => s.updateEditor)
  const resetEditor = useSettingsStore(s => s.resetEditor)
  const { editor } = settings

  return (
    <div className="space-y-6">
      <SettingSection title="编辑行为">
        <SettingRow label="标题自动编号" description="为文档中的标题添加层级编号（1.1, 1.1.1…）">
          <Switch
            checked={editor.headingNumbering}
            onCheckedChange={(v) => updateEditor('headingNumbering', v)}
          />
        </SettingRow>
        <SettingRow label="代码块自动换行" description="当代码行过长时自动折行显示">
          <Switch
            checked={editor.codeBlockWrap}
            onCheckedChange={(v) => updateEditor('codeBlockWrap', v)}
          />
        </SettingRow>
      </SettingSection>

      <SettingSection title="排版">
        <SettingRow label={`字体大小：${editor.fontSize}px`}>
          <Slider
            value={[editor.fontSize]}
            onValueChange={(v) => updateEditor('fontSize', (v as number[])[0])}
            min={12}
            max={24}
            step={1}
            className="w-40"
          />
        </SettingRow>
        <SettingRow label={`行高：${editor.lineHeight.toFixed(1)}`}>
          <Slider
            value={[editor.lineHeight]}
            onValueChange={(v) => updateEditor('lineHeight', Math.round((v as number[])[0] * 10) / 10)}
            min={1.2}
            max={2.4}
            step={0.1}
            className="w-40"
          />
        </SettingRow>
      </SettingSection>

      <div className="pt-2">
        <button
          type="button"
          onClick={resetEditor}
          className="text-xs text-muted-foreground hover:text-foreground transition-colors cursor-pointer"
        >
          恢复默认设置
        </button>
      </div>
    </div>
  )
}

function AgentPanel() {
  const settings = useSettingsStore(s => s.settings)
  const updateAgent = useSettingsStore(s => s.updateAgent)
  const resetAgent = useSettingsStore(s => s.resetAgent)
  const agent = settings.agent
  const [serverConfig, setServerConfig] = useState<AgentConfigInfo | null>(null)

  useEffect(() => {
    getAgentConfig().then(setServerConfig).catch(() => {})
  }, [])

  return (
    <div className="space-y-6">
      <SettingSection title="模型">
        <SettingRow label="模型名称" description="留空则使用服务端默认模型">
          <input
            type="text"
            value={agent.model}
            onChange={(e) => updateAgent('model', e.target.value)}
            placeholder={serverConfig?.model || '自动'}
            className="w-48 px-2 py-1 text-sm rounded border border-border bg-background focus:outline-none focus:ring-1 focus:ring-ring"
          />
        </SettingRow>
      </SettingSection>

      <SettingSection title="生成参数">
        <SettingRow label={`温度：${agent.temperature.toFixed(1)}`} description="越低越确定，越高越随机">
          <Slider
            value={[agent.temperature]}
            onValueChange={(v) => updateAgent('temperature', Math.round((v as number[])[0] * 10) / 10)}
            min={0}
            max={1}
            step={0.1}
            className="w-40"
          />
        </SettingRow>
        <SettingRow label={`最大步数：${agent.maxSteps}`} description="Agent 单次对话的最大工具调用轮数">
          <Slider
            value={[agent.maxSteps]}
            onValueChange={(v) => updateAgent('maxSteps', (v as number[])[0])}
            min={5}
            max={200}
            step={5}
            className="w-40"
          />
        </SettingRow>
        <SettingRow label={`上下文长度：${(agent.maxContextTokens / 1000).toFixed(0)}K`} description="发送给 LLM 的最大 token 数">
          <Slider
            value={[agent.maxContextTokens]}
            onValueChange={(v) => updateAgent('maxContextTokens', (v as number[])[0])}
            min={4000}
            max={1000000}
            step={4000}
            className="w-40"
          />
        </SettingRow>
      </SettingSection>

      <SettingSection title="系统提示">
        <textarea
          value={agent.systemPrompt}
          onChange={(e) => updateAgent('systemPrompt', e.target.value)}
          placeholder="自定义系统提示（留空使用默认）"
          rows={4}
          className="w-full px-3 py-2 text-sm rounded-md border border-border bg-background resize-none focus:outline-none focus:ring-1 focus:ring-ring"
        />
      </SettingSection>

      {serverConfig && (
        <SettingSection title="服务端信息">
          <div className="space-y-1 text-xs text-muted-foreground">
            <p>Provider: <span className="text-foreground">{serverConfig.provider}</span></p>
            <p>默认模型: <span className="text-foreground">{serverConfig.model}</span></p>
            <p>最大输出: <span className="text-foreground">{serverConfig.max_tokens} tokens</span></p>
            <p>上下文上限: <span className="text-foreground">{(serverConfig.max_context_tokens / 1000).toFixed(0)}K tokens</span></p>
          </div>
        </SettingSection>
      )}

      <div className="pt-2">
        <button
          type="button"
          onClick={resetAgent}
          className="text-xs text-muted-foreground hover:text-foreground transition-colors cursor-pointer"
        >
          恢复默认设置
        </button>
      </div>
    </div>
  )
}

function AppearancePanel() {
  const { mode, setMode } = useTheme()

  const themes: { value: ThemeMode; label: string }[] = [
    { value: 'system', label: '跟随系统' },
    { value: 'light', label: '浅色' },
    { value: 'dark', label: '深色' },
  ]

  return (
    <div className="space-y-6">
      <SettingSection title="主题">
        <div className="flex gap-2">
          {themes.map((t) => (
            <button
              key={t.value}
              type="button"
              onClick={() => setMode(t.value)}
              className={`
                flex-1 py-2 rounded-md text-sm transition-colors border cursor-pointer
                ${mode === t.value
                  ? 'border-primary bg-accent text-foreground'
                  : 'border-border text-muted-foreground hover:bg-accent/30 hover:text-foreground'
                }
              `}
            >
              {t.label}
            </button>
          ))}
        </div>
      </SettingSection>
    </div>
  )
}

function AboutPanel() {
  return (
    <div className="space-y-4">
      <div className="flex items-center gap-3">
        <div className="w-12 h-12 rounded-lg bg-primary/10 flex items-center justify-center text-2xl">
          📝
        </div>
        <div>
          <p className="font-semibold text-foreground">Wem</p>
          <p className="text-xs text-muted-foreground">v0.1.0</p>
        </div>
      </div>
      <p className="text-sm text-muted-foreground leading-relaxed">
        Wem 是一个基于块编辑器的知识管理工具，采用 Rust 后端 + React 前端架构，
        内置 AI Copilot 能力，支持块级编辑、文档树管理、标签分类和全文搜索。
      </p>
    </div>
  )
}

// ─── 通用布局组件 ───

function SettingSection({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <div>
      <h3 className="text-sm font-medium text-foreground/80 mb-3">{title}</h3>
      <div className="space-y-3">{children}</div>
    </div>
  )
}

function SettingRow({
  label,
  description,
  children,
}: {
  label: string
  description?: string
  children: React.ReactNode
}) {
  return (
    <div className="flex items-center justify-between gap-4 py-1">
      <div className="min-w-0">
        <Label className="text-sm font-normal">{label}</Label>
        {description && (
          <p className="text-xs text-muted-foreground mt-0.5">{description}</p>
        )}
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  )
}

// ─── 主对话框 ───

interface SettingsDialogProps {
  open: boolean
  onOpenChange: (open: boolean) => void
}

export function SettingsDialog({ open, onOpenChange }: SettingsDialogProps) {
  const [active, setActive] = useState<Category>('editor')

  const panel = {
    editor: <EditorPanel />,
    shortcuts: <ShortcutPanel />,
    agent: <AgentPanel />,
    appearance: <AppearancePanel />,
    about: <AboutPanel />,
  }[active]

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        className="sm:max-w-2xl h-[520px] p-0 gap-0 overflow-hidden"
      >
        <DialogTitle className="sr-only">设置</DialogTitle>
        <div className="flex h-full">
          {/* 左侧分类导航 */}
          <nav className="w-44 shrink-0 border-r border-border/50 bg-muted/20 py-4 px-2">
            {CATEGORIES.map((cat) => {
              const Icon = cat.icon
              const isActive = active === cat.id
              return (
                <button
                  key={cat.id}
                  type="button"
                  onClick={() => setActive(cat.id)}
                  className={`
                    w-full flex items-center gap-2 px-3 py-2 rounded-md text-sm transition-colors cursor-pointer
                    ${isActive
                      ? 'bg-accent text-foreground'
                      : 'text-muted-foreground hover:text-foreground hover:bg-accent/30'
                    }
                  `}
                >
                  <Icon className="h-4 w-4" />
                  {cat.label}
                </button>
              )
            })}
          </nav>

          {/* 右侧设置内容 */}
          <div className="flex-1 overflow-y-auto p-6">
            <h2 className="text-lg font-semibold mb-4">
              {CATEGORIES.find((c) => c.id === active)?.label}
            </h2>
            {panel}
          </div>
        </div>
      </DialogContent>
    </Dialog>
  )
}
