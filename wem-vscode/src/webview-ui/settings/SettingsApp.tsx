/**
 * SettingsApp — 供应商设置与配置面板
 *
 * 三区：左栏供应商列表（+添加）、右区选中供应商表单（连接信息 + 模型列表）、
 * 底栏默认模型 / max_tokens / 保存。表单状态全在这里，与 daemon 的读写接口
 * 在 settingsApi.ts；dirty 靠「当前表单 vs 上次读/存后的快照」比对。
 */
import { useEffect, useState, type ReactNode } from 'react'
import {
  WIRE_OPTIONS,
  allModelIds,
  blankProvider,
  mergeFetchedModels,
  probeModels,
  readSettings,
  saveSettings,
  validateSettings,
  wireLabel,
  type ModelForm,
  type ProviderForm,
  type SettingsForm,
} from './settingsApi'
import { requestPanelClose, whenDaemonConnected } from './settingsBridge'
import './settings.css'

type Tone = 'info' | 'warn' | 'error'
type Busy = 'load' | 'save' | 'probe' | null

interface Status {
  tone: Tone
  text: string
}

function reason(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

function Field(props: { label: string; hint?: string; children: ReactNode }): ReactNode {
  return (
    <label className="field">
      <span className="field-label">{props.label}</span>
      {props.children}
      {props.hint ? <span className="field-hint">{props.hint}</span> : null}
    </label>
  )
}

/** key 输入框的提示语：已存（打码）/ 用环境变量 / 已清除 / 未设置 */
function keyPlaceholder(provider: ProviderForm): string {
  if (provider.clearKey) return '已清除（保存后生效）'
  if (provider.savedMask) return `已保存（${provider.savedMask}）`
  if (provider.envKey.trim()) return `使用环境变量 ${provider.envKey.trim()}`
  return '未设置'
}

export function SettingsApp(): ReactNode {
  const [form, setForm] = useState<SettingsForm | null>(null)
  /** 上次读/存后的表单快照：与当前表单不等 = 有未保存改动 */
  const [baseline, setBaseline] = useState('')
  const [selected, setSelected] = useState(0)
  const [status, setStatus] = useState<Status | null>(null)
  const [busy, setBusy] = useState<Busy>(null)
  /** Esc 第一次只警告，第二次才真放弃改动 */
  const [escapeArmed, setEscapeArmed] = useState(false)

  const dirty = form !== null && JSON.stringify(form) !== baseline

  const apply = (next: SettingsForm): void => {
    setForm(next)
    setBaseline(JSON.stringify(next))
    setSelected((index) => Math.min(index, Math.max(0, next.providers.length - 1)))
  }

  const load = async (): Promise<void> => {
    setBusy('load')
    setStatus(null)
    await whenDaemonConnected()
    try {
      apply(await readSettings())
    } catch (error) {
      setStatus({ tone: 'error', text: `读取配置失败：${reason(error)}` })
    } finally {
      setBusy(null)
    }
  }

  // 打开时读一次（挂载即读；重读走顶部刷新按钮）
  useEffect(() => {
    void load()
  }, [])

  const mutate = (change: (current: SettingsForm) => SettingsForm): void => {
    setForm((current) => (current ? change(current) : current))
    setEscapeArmed(false)
  }

  const patchProvider = (index: number, patch: Partial<ProviderForm>): void => {
    mutate((current) => ({
      ...current,
      providers: current.providers.map((provider, i) =>
        i === index ? { ...provider, ...patch } : provider,
      ),
    }))
  }

  const patchModel = (providerIndex: number, modelIndex: number, patch: Partial<ModelForm>): void => {
    mutate((current) => ({
      ...current,
      providers: current.providers.map((provider, i) =>
        i === providerIndex
          ? {
              ...provider,
              models: provider.models.map((model, j) =>
                j === modelIndex ? { ...model, ...patch } : model,
              ),
            }
          : provider,
      ),
    }))
  }

  const addProvider = (): void => {
    if (!form) return
    mutate((current) => ({ ...current, providers: [...current.providers, blankProvider()] }))
    setSelected(form.providers.length)
  }

  const removeProvider = (index: number): void => {
    if (!form) return
    if (form.providers.length <= 1) {
      setStatus({ tone: 'warn', text: '至少保留一个供应商' })
      return
    }
    mutate((current) => ({
      ...current,
      providers: current.providers.filter((_, i) => i !== index),
    }))
    setSelected((current) => Math.max(0, current > index ? current - 1 : current))
  }

  const addModel = (providerIndex: number): void => {
    mutate((current) => ({
      ...current,
      providers: current.providers.map((provider, i) =>
        i === providerIndex
          ? { ...provider, models: [...provider.models, { id: '', ctx: '', vision: false }] }
          : provider,
      ),
    }))
  }

  const removeModel = (providerIndex: number, modelIndex: number): void => {
    mutate((current) => ({
      ...current,
      providers: current.providers.map((provider, i) =>
        i === providerIndex
          ? { ...provider, models: provider.models.filter((_, j) => j !== modelIndex) }
          : provider,
      ),
    }))
  }

  const save = async (): Promise<void> => {
    if (!form) return
    const invalid = validateSettings(form)
    if (invalid) {
      setStatus({ tone: 'error', text: invalid })
      return
    }
    setBusy('save')
    try {
      apply(await saveSettings(form))
      setStatus({ tone: 'info', text: '已保存：写盘完成，daemon 已热重载新配置' })
    } catch (error) {
      setStatus({ tone: 'error', text: `保存失败：${reason(error)}` })
    } finally {
      setBusy(null)
    }
  }

  const probe = async (): Promise<void> => {
    const provider = form?.providers[selected]
    if (!provider) return
    setBusy('probe')
    setStatus(null)
    try {
      const fetched = await probeModels(provider)
      const merged = mergeFetchedModels(provider.models, fetched)
      patchProvider(selected, { models: merged.models })
      setStatus({
        tone: 'info',
        text:
          fetched.length === 0
            ? '拉取成功，但服务商没返回模型（地址和 key 已连通）'
            : `拉取成功：返回 ${fetched.length} 个模型，新增 ${merged.added} 个（别忘了保存）`,
      })
    } catch (error) {
      setStatus({ tone: 'error', text: `拉取失败：${reason(error)}` })
    } finally {
      setBusy(null)
    }
  }

  // Esc：dirty 时先警告一次，再按才关面板；干净时直接关。Ctrl/Cmd+S 保存
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent): void => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's') {
        event.preventDefault()
        void save()
        return
      }
      if (event.key !== 'Escape') return
      if (!dirty || escapeArmed) {
        requestPanelClose()
        return
      }
      setEscapeArmed(true)
      setStatus({ tone: 'warn', text: '有未保存的改动：再按 Esc 放弃并关闭，或点「保存」' })
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [dirty, escapeArmed, form, busy])

  const provider = form?.providers[selected]
  const models = form ? allModelIds(form) : []
  const defaultOptions =
    form && form.defaultModel && !models.includes(form.defaultModel)
      ? [form.defaultModel, ...models]
      : models

  return (
    <div className="settings">
      <header className="settings-head">
        <span className="codicon codicon-settings-gear settings-icon" />
        <div className="settings-copy">
          <div className="settings-title">供应商与模型</div>
          <div className="settings-sub">写入 wem.json 的 [agent] 段，保存后 daemon 热重载</div>
        </div>
        {dirty ? (
          <span className="settings-dirty" title="表单与已保存的配置不一致">
            ● 未保存
          </span>
        ) : null}
        <button
          className="icon-button"
          title="重新读取配置（放弃未保存改动）"
          disabled={busy !== null}
          onClick={() => void load()}
        >
          <span className="codicon codicon-refresh" />
        </button>
      </header>

      <div className="settings-body">
        <aside className="provider-list">
          {form?.providers.map((item, index) => (
            <button
              key={index}
              className={`provider-item${index === selected ? ' active' : ''}`}
              onClick={() => {
                setSelected(index)
                setEscapeArmed(false)
              }}
            >
              <span className="provider-name">
                {item.name.trim() || item.id.trim() || '（未命名）'}
              </span>
              <span className="provider-meta">
                {wireLabel(item.wire)} · {item.models.length} 个模型
              </span>
            </button>
          ))}
          <button className="provider-add" disabled={!form} onClick={addProvider}>
            <span className="codicon codicon-add" />
            添加供应商
          </button>
        </aside>

        <section className="settings-form">
          {!form ? (
            <div className="form-empty">
              {busy === 'load' ? (
                <>
                  <span className="codicon codicon-loading codicon-modifier-spin" />
                  正在读取配置…
                </>
              ) : (
                <>
                  <span>{status?.text ?? '还没有读到配置'}</span>
                  <button className="text-button" onClick={() => void load()}>
                    重试
                  </button>
                </>
              )}
            </div>
          ) : !provider ? (
            <div className="form-empty">左侧选一个供应商</div>
          ) : (
            <>
              <div className="provider-head">
                <div className="provider-title">
                  {provider.name.trim() || provider.id.trim() || '新供应商'}
                </div>
                <button
                  className="icon-button danger"
                  title="删除该供应商"
                  onClick={() => removeProvider(selected)}
                >
                  <span className="codicon codicon-trash" />
                </button>
              </div>

              <div className="form-grid">
                <Field label="名称">
                  <input
                    value={provider.name}
                    placeholder="DeepSeek"
                    onChange={(e) => patchProvider(selected, { name: e.target.value })}
                  />
                </Field>
                <Field
                  label="id"
                  hint={
                    provider.idLocked
                      ? '路由键，创建后不可改（改 id 会匹配不到已存的 key）'
                      : '路由键：小写短名，如 deepseek'
                  }
                >
                  <input
                    value={provider.id}
                    disabled={provider.idLocked}
                    placeholder="deepseek"
                    onChange={(e) => patchProvider(selected, { id: e.target.value })}
                  />
                </Field>
                <Field label="接口地址 base_url">
                  <input
                    value={provider.baseUrl}
                    placeholder="https://api.deepseek.com/v1"
                    onChange={(e) => patchProvider(selected, { baseUrl: e.target.value })}
                  />
                </Field>
                <Field label="协议 wire">
                  <select
                    value={provider.wire}
                    onChange={(e) =>
                      patchProvider(selected, { wire: e.target.value as ProviderForm['wire'] })
                    }
                  >
                    {WIRE_OPTIONS.map((option) => (
                      <option key={option.value} value={option.value}>
                        {option.label}
                      </option>
                    ))}
                  </select>
                </Field>
                <Field
                  label="API Key"
                  hint={
                    provider.savedMask
                      ? '已保存的 key 不显示原文：填空 = 保持不变'
                      : '直接写进 wem.json；也可改用环境变量'
                  }
                >
                  <div className="key-row">
                    <input
                      type="password"
                      value={provider.apiKey}
                      placeholder={keyPlaceholder(provider)}
                      onChange={(e) =>
                        patchProvider(selected, { apiKey: e.target.value, clearKey: false })
                      }
                    />
                    <button
                      className="icon-button"
                      title="清除已保存的 key（保存后生效）"
                      onClick={() => patchProvider(selected, { apiKey: '', clearKey: true })}
                    >
                      <span className="codicon codicon-clear-all" />
                    </button>
                  </div>
                </Field>
                <Field label="环境变量 env_key" hint="key 不落配置：填环境变量名，如 DEEPSEEK_API_KEY">
                  <input
                    value={provider.envKey}
                    placeholder="DEEPSEEK_API_KEY"
                    onChange={(e) => patchProvider(selected, { envKey: e.target.value })}
                  />
                </Field>
              </div>

              <div className="models">
                <div className="models-head">
                  <span className="models-title">模型</span>
                  <span className="models-count">{provider.models.length}</span>
                  <div className="models-actions">
                    <button className="text-button" onClick={() => addModel(selected)}>
                      <span className="codicon codicon-add" />
                      添加
                    </button>
                    <button
                      className="text-button"
                      disabled={busy !== null}
                      onClick={() => void probe()}
                    >
                      <span
                        className={`codicon ${
                          busy === 'probe'
                            ? 'codicon-loading codicon-modifier-spin'
                            : 'codicon-cloud-download'
                        }`}
                      />
                      {busy === 'probe' ? '拉取中…' : '从服务商拉取'}
                    </button>
                  </div>
                </div>
                {provider.models.length ? (
                  <div className="model-rows">
                    <div className="model-row model-row-head">
                      <span>模型 id</span>
                      <span>上下文窗口 ctx</span>
                      <span>视觉</span>
                      <span />
                    </div>
                    {provider.models.map((model, index) => (
                      <div className="model-row" key={index}>
                        <input
                          value={model.id}
                          placeholder="deepseek-chat"
                          onChange={(e) => patchModel(selected, index, { id: e.target.value })}
                        />
                        <input
                          value={model.ctx}
                          inputMode="numeric"
                          placeholder="默认"
                          title="上下文窗口 token 数；空 = 用全局默认"
                          onChange={(e) => patchModel(selected, index, { ctx: e.target.value })}
                        />
                        <input
                          type="checkbox"
                          checked={model.vision}
                          title="支持图片输入（多模态）"
                          onChange={(e) => patchModel(selected, index, { vision: e.target.checked })}
                        />
                        <button
                          className="icon-button danger"
                          title="删除该模型"
                          onClick={() => removeModel(selected, index)}
                        >
                          <span className="codicon codicon-trash" />
                        </button>
                      </div>
                    ))}
                  </div>
                ) : (
                  <p className="models-empty">
                    还没有模型：点「添加」手填，或「从服务商拉取」自动发现（顺带测连通）
                  </p>
                )}
              </div>
            </>
          )}
        </section>
      </div>

      {status ? <div className={`status-line ${status.tone}`}>{status.text}</div> : null}

      <footer className="settings-foot">
        <label className="foot-field">
          <span>默认模型</span>
          <select
            value={form?.defaultModel ?? ''}
            disabled={!form}
            onChange={(e) => mutate((current) => ({ ...current, defaultModel: e.target.value }))}
          >
            {form && (!form.defaultModel || !models.includes(form.defaultModel)) ? (
              <option value={form.defaultModel}>{form.defaultModel || '（未选择）'}</option>
            ) : null}
            {defaultOptions
              .filter((id) => id !== form?.defaultModel)
              .map((id) => (
                <option key={id} value={id}>
                  {id}
                </option>
              ))}
          </select>
        </label>
        <label className="foot-field">
          <span>max_tokens</span>
          <input
            type="number"
            min={1}
            value={form?.maxTokens ?? ''}
            disabled={!form}
            title="单次回复最大输出 token（provider 可用自己的 max_tokens 覆盖）"
            onChange={(e) => mutate((current) => ({ ...current, maxTokens: e.target.value }))}
          />
        </label>
        <button className="primary-button" disabled={!dirty || busy !== null} onClick={() => void save()}>
          {busy === 'save' ? '保存中…' : '保存'}
        </button>
      </footer>
    </div>
  )
}