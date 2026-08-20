/**
 * ModelSettings — 模型配置表单（providers 增删改 + 默认模型 + 保存）
 *
 * 保存是合并语义：只写 providers / default_model / max_tokens 三个字段，
 * wem.json 里手写的其他内容（hooks、mcp_servers 等）不会被碰。
 * 保存即热重载：正在进行的回复不中断，下一轮对话用新配置。
 *
 * API key 显示打码值（***尾4）：不改就原样传回，daemon 端还原成旧值；
 * 清空输入框 = 删除 key（改用 env_key 环境变量）；输入新值 = 覆盖。
 */

import { useCallback, useEffect, useState } from 'react'
import { Plus, Trash2, Save, Loader2, CloudDownload } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import {
  readAgentSettings, writeAgentSettings, listProviderModels,
  type AgentSettingsForm, type ProviderConfig,
} from '@/api/agent'

/** wire 协议选项（与后端 WireApi 枚举一一对应，snake_case 序列化） */
const WIRE_OPTIONS: Array<{ value: NonNullable<ProviderConfig['wire']>; label: string }> = [
  { value: 'chat', label: 'Chat（OpenAI 兼容：glm / kimi / qwen / ollama…）' },
  { value: 'responses', label: 'Responses（OpenAI 新协议：deepseek…）' },
  { value: 'anthropic_messages', label: 'Messages（Anthropic：Claude）' },
]

/** 表单内的模型行（把后端双形态统一成结构化） */
interface ModelRow { id: string; vision: boolean; ctx?: number }

export function ModelSettings() {
  const [form, setForm] = useState<AgentSettingsForm>({ providers: [] })
  const [loading, setLoading] = useState(true)
  const [saving, setSaving] = useState(false)
  const [message, setMessage] = useState<{ ok: boolean; text: string } | null>(null)
  const [savedIds, setSavedIds] = useState<Set<string>>(new Set())

  const load = useCallback(async () => {
    setLoading(true)
    try {
      const agent = await readAgentSettings()
      setForm(agent)
      setSavedIds(new Set(agent.providers.map((p) => p.id)))
    } catch (e) {
      setMessage({ ok: false, text: `读取失败: ${e}` })
    } finally {
      setLoading(false)
    }
  }, [])

  useEffect(() => { void load() }, [load])

  const patchProvider = (idx: number, patch: Partial<ProviderConfig>) => {
    setForm((f) => ({
      ...f,
      providers: f.providers.map((p, i) => (i === idx ? { ...p, ...patch } : p)),
    }))
  }

  const addProvider = () => {
    setForm((f) => ({
      ...f,
      providers: [...f.providers, { id: '', wire: 'chat', base_url: '', models: [] }],
    }))
  }

  const removeProvider = (idx: number) => {
    setForm((f) => ({ ...f, providers: f.providers.filter((_, i) => i !== idx) }))
  }

  /** 模型行编辑（在某个 provider 下增删改） */
  const setModels = (idx: number, rows: ModelRow[]) => {
    patchProvider(idx, { models: rows })
  }

  const handleSave = async () => {
    setSaving(true)
    setMessage(null)
    try {
      await writeAgentSettings(form)
      setMessage({ ok: true, text: '已保存并生效——进行中的回复不中断，下一轮对话用新配置' })
      await load()
    } catch (e) {
      setMessage({ ok: false, text: `保存失败: ${e}` })
    } finally {
      setSaving(false)
    }
  }

  /** 默认模型候选：所有 provider 的模型展平（带 provider 前缀区分） */
  const modelCandidates = form.providers.flatMap((p) =>
    (p.models ?? []).map((m) => (typeof m === 'string' ? m : m.id)),
  )

  if (loading) {
    return (
      <div className="flex items-center justify-center h-full text-muted-foreground text-sm gap-2">
        <Loader2 className="h-4 w-4 animate-spin" /> 读取配置中…
      </div>
    )
  }

  return (
    <div className="h-full overflow-y-auto px-4 py-3 space-y-4">
      {/* provider 列表 */}
      {form.providers.map((p, idx) => (
        <ProviderCard
          key={idx}
          provider={p}
          idLocked={savedIds.has(p.id)}
          onChange={(patch) => patchProvider(idx, patch)}
          onModels={(rows) => setModels(idx, rows)}
          onRemove={() => removeProvider(idx)}
        />
      ))}

      <button
        onClick={addProvider}
        className="w-full flex items-center justify-center gap-1.5 rounded-md border border-dashed border-border py-2 text-xs text-muted-foreground hover:border-primary/40 hover:text-foreground transition-colors cursor-pointer"
      >
        <Plus className="h-3.5 w-3.5" /> 添加 provider
      </button>

      {/* 全局：默认模型 + max_tokens */}
      <div className="rounded-md border border-border p-3 space-y-3">
        <div className="space-y-1.5">
          <Label className="text-xs">默认模型</Label>
          <select
            value={form.default_model ?? ''}
            onChange={(e) => setForm((f) => ({ ...f, default_model: e.target.value }))}
            className="h-8 w-full rounded-md border border-input bg-transparent px-2 text-sm outline-none focus-visible:border-ring"
          >
            <option value="">（选择模型）</option>
            {modelCandidates.map((m) => (
              <option key={m} value={m}>{m}</option>
            ))}
          </select>
          <p className="text-[11px] text-muted-foreground">
            新会话用它；已有会话的模型在各会话里单独切换
          </p>
        </div>
        <div className="space-y-1.5">
          <Label className="text-xs">单次回复最大 token</Label>
          <Input
            type="number"
            value={form.max_tokens ?? ''}
            placeholder="（留空用默认值）"
            onChange={(e) =>
              setForm((f) => ({
                ...f,
                max_tokens: e.target.value === '' ? undefined : Number(e.target.value),
              }))
            }
          />
        </div>
      </div>

      {/* 保存 + 反馈 */}
      <div className="flex items-center gap-3 pb-1">
        <Button onClick={() => void handleSave()} disabled={saving} className="h-8 text-xs gap-1.5">
          {saving ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <Save className="h-3.5 w-3.5" />}
          保存
        </Button>
        {message && (
          <p className={`text-xs ${message.ok ? 'text-green-600' : 'text-destructive'}`}>
            {message.text}
          </p>
        )}
      </div>
    </div>
  )
}

// ─── provider 卡片 ─────────────────────────────────────────────

function ProviderCard({
  provider, idLocked, onChange, onModels, onRemove,
}: {
  provider: ProviderConfig
  /** 已保存过的 id 锁定（id 是旧 key 的匹配依据，改了会导致 key 还原失败） */
  idLocked: boolean
  onChange: (patch: Partial<ProviderConfig>) => void
  onModels: (rows: ModelRow[]) => void
  onRemove: () => void
}) {
  const rows: ModelRow[] = (provider.models ?? []).map((m) =>
    typeof m === 'string'
      ? { id: m, vision: false }
      : { id: m.id, vision: m.vision === true, ctx: m.ctx },
  )
  const [fetching, setFetching] = useState(false)
  const [fetchMsg, setFetchMsg] = useState<{ ok: boolean; text: string } | null>(null)

  /** 从服务商拉取模型列表（用表单当前的地址和 key 探测；成功兼作连接测试） */
  const handleFetch = async () => {
    setFetching(true)
    setFetchMsg(null)
    try {
      const models = await listProviderModels({
        id: provider.id,
        wire: provider.wire,
        base_url: provider.base_url,
        api_key: provider.api_key,
      })
      const known = new Set(rows.map((r) => r.id))
      const fresh = models.filter((m) => !known.has(m)).map((id) => ({ id, vision: false }))
      onModels([...rows, ...fresh])
      setFetchMsg({
        ok: true,
        text: fresh.length < models.length
          ? `拉取到 ${models.length} 个模型（新增 ${fresh.length}）`
          : `已添加 ${models.length} 个模型`,
      })
    } catch (e) {
      setFetchMsg({ ok: false, text: `拉取失败: ${e}` })
    } finally {
      setFetching(false)
    }
  }

  return (
    <div className="rounded-md border border-border p-3 space-y-3 group">
      <div className="grid grid-cols-2 gap-2.5">
        <div className="space-y-1">
          <Label className="text-xs">标识（id）</Label>
          <Input
            value={provider.id}
            readOnly={idLocked}
            placeholder="deepseek"
            onChange={(e) => onChange({ id: e.target.value })}
            className={idLocked ? 'text-muted-foreground' : ''}
          />
        </div>
        <div className="space-y-1">
          <Label className="text-xs">显示名（可选）</Label>
          <Input
            value={provider.name ?? ''}
            placeholder="DeepSeek"
            onChange={(e) => onChange({ name: e.target.value })}
          />
        </div>
      </div>

      <div className="space-y-1">
        <Label className="text-xs">协议</Label>
        <select
          value={provider.wire ?? 'chat'}
          onChange={(e) => onChange({ wire: e.target.value as ProviderConfig['wire'] })}
          className="h-8 w-full rounded-md border border-input bg-transparent px-2 text-sm outline-none focus-visible:border-ring"
        >
          {WIRE_OPTIONS.map((w) => (
            <option key={w.value} value={w.value}>{w.label}</option>
          ))}
        </select>
      </div>

      <div className="space-y-1">
        <Label className="text-xs">接口地址（base_url）</Label>
        <Input
          value={provider.base_url ?? ''}
          placeholder="https://api.deepseek.com"
          onChange={(e) => onChange({ base_url: e.target.value })}
        />
      </div>

      <div className="grid grid-cols-2 gap-2.5">
        <div className="space-y-1">
          <Label className="text-xs">API key</Label>
          <Input
            value={provider.api_key ?? ''}
            placeholder="未设置"
            onChange={(e) => onChange({ api_key: e.target.value })}
            className="font-mono text-xs"
          />
          <p className="text-[11px] text-muted-foreground">
            *** 开头 = 已保存（未修改）；清空 = 改用环境变量
          </p>
        </div>
        <div className="space-y-1">
          <Label className="text-xs">环境变量名（可选）</Label>
          <Input
            value={provider.env_key ?? ''}
            placeholder="DEEPSEEK_API_KEY"
            onChange={(e) => onChange({ env_key: e.target.value })}
            className="font-mono text-xs"
          />
        </div>
      </div>

      {/* 模型列表 */}
      <div className="space-y-1.5">
        <div className="flex items-center justify-between">
          <Label className="text-xs">模型列表</Label>
          <button
            onClick={() => void handleFetch()}
            disabled={fetching || !provider.id || !provider.base_url}
            title="调服务商的模型列表接口自动填充（同时验证地址和 key）"
            className="flex items-center gap-1 text-xs text-muted-foreground hover:text-foreground disabled:opacity-40 transition-colors cursor-pointer"
          >
            {fetching
              ? <Loader2 className="h-3.5 w-3.5 animate-spin" />
              : <CloudDownload className="h-3.5 w-3.5" />}
            从服务商拉取
          </button>
        </div>
        {fetchMsg && (
          <p className={`text-[11px] ${fetchMsg.ok ? 'text-green-600' : 'text-destructive'}`}>
            {fetchMsg.text}
          </p>
        )}
        {rows.map((row, i) => (
          <div key={i} className="flex items-center gap-2">
            <Input
              value={row.id}
              placeholder="模型名，如 deepseek-v4-flash"
              onChange={(e) =>
                onModels(rows.map((r, j) => (j === i ? { ...r, id: e.target.value } : r)))
              }
              className="font-mono text-xs"
            />
            <label className="flex items-center gap-1.5 text-xs text-muted-foreground shrink-0">
              <Switch
                checked={row.vision}
                onCheckedChange={(v) =>
                  onModels(rows.map((r, j) => (j === i ? { ...r, vision: v } : r)))
                }
              />
              视觉
            </label>
            <Input
              value={row.ctx ?? ''}
              type="number"
              placeholder="上下文窗口"
              title="上下文窗口 token 数；留空用默认"
              onChange={(e) => {
                const v = e.target.value
                onModels(rows.map((r, j) =>
                  j === i ? { ...r, ctx: v === '' ? undefined : Number(v) } : r,
                ))
              }}
              className="w-24 font-mono text-xs"
            />
            <button
              onClick={() => onModels(rows.filter((_, j) => j !== i))}
              title="删除模型"
              className="shrink-0 w-6 h-6 flex items-center justify-center rounded text-muted-foreground hover:text-destructive transition-colors cursor-pointer"
            >
              <Trash2 className="h-3.5 w-3.5" />
            </button>
          </div>
        ))}
        <button
          onClick={() => onModels([...rows, { id: '', vision: false }])}
          className="text-xs text-muted-foreground hover:text-foreground transition-colors cursor-pointer"
        >
          + 添加模型
        </button>
      </div>

      <div className="flex justify-end opacity-0 group-hover:opacity-100 transition-opacity">
        <button
          onClick={onRemove}
          className="flex items-center gap-1 text-xs text-muted-foreground hover:text-destructive transition-colors cursor-pointer"
        >
          <Trash2 className="h-3.5 w-3.5" /> 删除此 provider
        </button>
      </div>
    </div>
  )
}
