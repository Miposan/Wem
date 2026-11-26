import { useState } from 'react'
import {
  Dialog,
  DialogContent,
  DialogTitle,
} from '@/components/ui/dialog'
import { Settings, Paintbrush, Bot, Puzzle, Mic, Info, Server } from 'lucide-react'
import { useSettingsStore } from '@/stores/settingsStore'
import { useTheme, type ThemeMode } from '@/theme'
import { Switch } from '@/components/ui/switch'
import { Label } from '@/components/ui/label'
import { Slider } from '@/components/ui/slider'
import { ModelSettings } from './ModelSettings'
import { McpSettings } from './McpSettings'
import { PluginSettings } from './PluginSettings'
import { AudioSettings } from './AudioSettings'

// ─── 分类定义 ───

type Category = 'editor' | 'agent' | 'mcp' | 'audio' | 'appearance' | 'plugins' | 'about'

interface CategoryDef {
  id: Category
  label: string
  icon: typeof Settings
}

const CATEGORIES: CategoryDef[] = [
  { id: 'editor', label: '编辑器', icon: Settings },
  { id: 'agent', label: 'Agent', icon: Bot },
  { id: 'mcp', label: 'MCP', icon: Server },
  { id: 'audio', label: '语音', icon: Mic },
  { id: 'appearance', label: '外观', icon: Paintbrush },
  { id: 'plugins', label: '插件', icon: Puzzle },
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

/** Agent 分类 = 模型管理（读写 wem.json 的 providers，保存即热重载）。
 *  旧的温度/步数/系统提示表单没有消费方（存了没人读），已撤。 */
function AgentPanel() {
  return <ModelSettings />
}

/** MCP 分类 = MCP server 列表（读写 wem.json 的 agent.mcp_servers）。 */
function McpPanel() {
  return <McpSettings />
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
    agent: <AgentPanel />,
    mcp: <McpPanel />,
    audio: <AudioSettings />,
    appearance: <AppearancePanel />,
    plugins: <PluginSettings />,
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
