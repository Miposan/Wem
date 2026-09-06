/**
 * AudioSettings — 语音识别（ASR）配置表单
 *
 * provider 列表（增删改 + 默认切换）+ 保存。保存是合并语义：只写
 * audio.providers / audio.default，wem.json 其余内容原样保留，
 * 保存即生效（daemon 同步刷新内存快照）。
 *
 * API key 显示打码值（***尾4）：不改原样传回由 daemon 还原；清空 =
 * 删除；输入新值 = 覆盖（与 ModelSettings 同一约定）。
 *
 * 本地模型（出厂默认兜底）是 ASR 本地专项，此处只留说明占位。
 */

import { useCallback, useEffect, useState } from 'react'
import { Plus, Trash2, Save, Loader2, Mic } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import {
  readAudioSettings, writeAudioSettings, getAudioStatus,
  type AudioSettingsForm, type AudioProviderConfig, type AudioStatus,
} from '@/api/audio'

export function AudioSettings() {
  const [form, setForm] = useState<AudioSettingsForm>({ providers: [] })
  const [status, setStatus] = useState<AudioStatus | null>(null)
  const [loading, setLoading] = useState(true)
  const [saving, setSaving] = useState(false)
  const [message, setMessage] = useState<{ ok: boolean; text: string } | null>(null)

  const load = useCallback(async () => {
    setLoading(true)
    try {
      const [form, status] = await Promise.all([readAudioSettings(), getAudioStatus()])
      setForm(form)
      setStatus(status)
    } catch (e) {
      setMessage({ ok: false, text: `读取失败: ${e}` })
    } finally {
      setLoading(false)
    }
  }, [])

  useEffect(() => { void load() }, [load])

  const patchProvider = (idx: number, patch: Partial<AudioProviderConfig>) => {
    setForm((f) => ({
      ...f,
      providers: f.providers.map((p, i) => (i === idx ? { ...p, ...patch } : p)),
    }))
  }

  const addProvider = () => {
    setForm((f) => ({
      ...f,
      providers: [
        ...f.providers,
        { id: '', wire: 'openai', base_url: '', model: 'whisper-1' },
      ],
    }))
  }

  const removeProvider = (idx: number) => {
    setForm((f) => {
      const providers = f.providers.filter((_, i) => i !== idx)
      const removed = f.providers[idx]
      const next: AudioSettingsForm = { ...f, providers }
      if (f.default === removed?.id) next.default = providers[0]?.id ?? null
      return next
    })
  }

  const setDefault = (id: string) => {
    setForm((f) => ({ ...f, default: id }))
  }

  const handleSave = async () => {
    if (form.providers.some((p) => !p.id.trim())) {
      setMessage({ ok: false, text: 'provider id 不能为空' })
      return
    }
    if (form.providers.some((p) => !p.base_url.trim() && p.wire === 'openai')) {
      setMessage({ ok: false, text: 'openai wire 的 provider 需要服务地址' })
      return
    }
    if (form.providers.some((p) => !p.model.trim() && p.wire === 'local')) {
      setMessage({ ok: false, text: 'local wire 的 provider 需要模型目录名（如 sense-voice）' })
      return
    }
    setSaving(true)
    setMessage(null)
    try {
      await writeAudioSettings(form)
      setMessage({ ok: true, text: '已保存并生效' })
      await load()
    } catch (e) {
      setMessage({ ok: false, text: `保存失败: ${e}` })
    } finally {
      setSaving(false)
    }
  }

  if (loading) {
    return (
      <div className="flex items-center justify-center h-full text-muted-foreground text-sm gap-2">
        <Loader2 className="h-4 w-4 animate-spin" /> 读取配置中…
      </div>
    )
  }

  return (
    <div className="h-full overflow-y-auto px-1 py-2 space-y-5">
      {/* 本地模型（出厂默认兜底；状态来自 audio.status，只查文件不加载） */}
      <div className="rounded-lg border border-border/60 p-4 flex gap-3">
        <Mic className={`h-5 w-5 shrink-0 mt-0.5 ${status?.local_ready ? 'text-foreground' : 'text-muted-foreground/50'}`} />
        <div className="text-sm space-y-1 min-w-0">
          <p className="font-medium flex items-center gap-2">
            本地语音识别
            <span className={`text-xs font-normal px-1.5 py-0.5 rounded ${status?.local_ready ? 'bg-primary/15 text-foreground' : 'bg-muted text-muted-foreground'}`}>
              {status?.local_ready ? '已就绪' : '未就绪'}
            </span>
          </p>
          {status === null ? (
            <p className="text-xs text-muted-foreground leading-relaxed">
              无法获取 daemon 状态（连接断开？）——刷新页面，或确认 daemon 在线。
            </p>
          ) : status.local_ready ? (
            <p className="text-xs text-muted-foreground leading-relaxed">
              模型 {status.local_model}（离线、免费）。未指定默认时本地兜底，当前生效后端：
              {status.active ? ` ${status.active.id}（${status.active.wire === 'local' ? '本地' : 'API'}）` : ' 未配置'}。
            </p>
          ) : (
            <p className="text-xs text-muted-foreground leading-relaxed">
              下载 sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17（ModelScope 可下，取
              model.int8.onnx 与 tokens.txt）放到 ~/.wem/models/asr/{status.local_model}/，
              并将 silero_vad.onnx 放到 ~/.wem/models/asr/vad/。就绪后未指定默认时本地兜底，离线可用。
            </p>
          )}
        </div>
      </div>

      {form.providers.map((p, idx) => (
        <div key={idx} className="rounded-lg border border-border/60 p-4 space-y-3">
          <div className="flex items-center justify-between gap-3">
            <label className="flex items-center gap-2 text-sm cursor-pointer">
              <input
                type="radio"
                name="audio-default"
                checked={(form.default ?? form.providers[0]?.id) === p.id}
                onChange={() => setDefault(p.id)}
                className="accent-foreground"
              />
              默认
            </label>
            <Button variant="ghost" size="icon" onClick={() => removeProvider(idx)} title="删除">
              <Trash2 className="h-4 w-4" />
            </Button>
          </div>

          <div className="grid grid-cols-2 gap-3">
            <div className="space-y-1.5">
              <Label className="text-xs">ID</Label>
              <Input
                value={p.id}
                onChange={(e) => patchProvider(idx, { id: e.target.value })}
                placeholder="如 siliconflow"
              />
            </div>
            <div className="space-y-1.5">
              <Label className="text-xs">协议</Label>
              <select
                value={p.wire}
                onChange={(e) => patchProvider(idx, { wire: e.target.value as AudioProviderConfig['wire'] })}
                className="h-9 w-full rounded-md border border-border bg-background px-3 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring"
              >
                <option value="openai">OpenAI 兼容（/audio/transcriptions）</option>
                <option value="local">本地推理（SenseVoice，离线免费）</option>
              </select>
            </div>
          </div>

          <div className="space-y-1.5">
            <Label className="text-xs">服务地址</Label>
            <Input
              value={p.base_url}
              onChange={(e) => patchProvider(idx, { base_url: e.target.value })}
              placeholder="https://api.siliconflow.cn/v1"
            />
          </div>

          <div className="grid grid-cols-2 gap-3">
            <div className="space-y-1.5">
              <Label className="text-xs">API Key</Label>
              <Input
                type="password"
                value={p.api_key ?? ''}
                onChange={(e) => patchProvider(idx, { api_key: e.target.value })}
                placeholder="留空改用环境变量"
              />
            </div>
            <div className="space-y-1.5">
              <Label className="text-xs">模型</Label>
              <Input
                value={p.model}
                onChange={(e) => patchProvider(idx, { model: e.target.value })}
                placeholder="FunAudioLLM/SenseVoiceSmall"
              />
            </div>
          </div>
        </div>
      ))}

      <div className="flex items-center gap-3">
        <Button variant="outline" onClick={addProvider}>
          <Plus className="h-4 w-4" /> 添加 API 服务
        </Button>
        <Button onClick={handleSave} disabled={saving}>
          {saving ? <Loader2 className="h-4 w-4 animate-spin" /> : <Save className="h-4 w-4" />}
          保存
        </Button>
        {message && (
          <span className={`text-xs ${message.ok ? 'text-muted-foreground' : 'text-destructive'}`}>
            {message.text}
          </span>
        )}
      </div>
    </div>
  )
}
