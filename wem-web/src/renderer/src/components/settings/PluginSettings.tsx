/**
 * PluginSettings — 插件设置面板
 *
 * 读各插件 manifest.settings 声明渲染统一表单（string/password/number/
 * boolean/select），值经 pluginStorage 读写。存储 key 约定 settings:<key>，
 * 插件侧用 ctx.storage.get('settings:<key>') 读同一份数据。
 *
 * 声明式的好处：插件零 UI 成本拿到配置界面，密钥类配置有统一入口。
 */

import { useEffect, useState } from 'react'
import { usePluginStore } from '@/stores/pluginStore'
import type { ManifestSetting } from '@/plugins/types'
import { Switch } from '@/components/ui/switch'
import { Label } from '@/components/ui/label'

/** 单个插件的设置组：标题 + 表单项 */
function PluginSettingGroup({ pluginName, title, settings }: {
  pluginName: string
  title: string
  settings: ManifestSetting[]
}) {
  return (
    <div>
      <h3 className="text-sm font-medium text-foreground/80 mb-3">{title}</h3>
      <div className="space-y-3">
        {settings.map((s) => (
          <SettingField key={s.key} pluginName={pluginName} setting={s} />
        ))}
      </div>
    </div>
  )
}

/** 单个设置项：按 type 渲染控件，值读写 pluginStorage */
function SettingField({ pluginName, setting }: {
  pluginName: string
  setting: ManifestSetting
}) {
  const storageKey = `plugin:${pluginName}:settings:${setting.key}`
  const [value, setValue] = useState<string>(String(setting.default ?? ''))
  const [loaded, setLoaded] = useState(false)

  // 初始值异步加载（storage 里没有时用 manifest default）
  useEffect(() => {
    let cancelled = false
    window.electronFS?.pluginStorageGet(storageKey).then((v) => {
      if (cancelled) return
      setValue(v ?? String(setting.default ?? ''))
      setLoaded(true)
    })
    return () => { cancelled = true }
  }, [storageKey, setting.default])

  const save = (v: string) => {
    setValue(v)
    void window.electronFS?.pluginStorageSet(storageKey, v)
  }

  return (
    <div className="flex items-center justify-between gap-4 py-1">
      <div className="min-w-0">
        <Label className="text-sm font-normal">{setting.label}</Label>
      </div>
      <div className="shrink-0 w-56">
        {setting.type === 'boolean' ? (
          <Switch
            checked={loaded && value === 'true'}
            onCheckedChange={(v) => save(String(v))}
          />
        ) : setting.type === 'select' ? (
          <select
            value={value}
            onChange={(e) => save(e.target.value)}
            className="w-full h-8 rounded-md border border-border bg-background px-2 text-sm text-foreground outline-none"
          >
            {(setting.options ?? []).map((o) => (
              <option key={o.value} value={o.value}>{o.label}</option>
            ))}
          </select>
        ) : (
          <input
            type={setting.type === 'password' ? 'password' : setting.type === 'number' ? 'number' : 'text'}
            value={value}
            placeholder={setting.placeholder}
            onChange={(e) => save(e.target.value)}
            className="w-full h-8 rounded-md border border-border bg-background px-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring"
          />
        )}
      </div>
    </div>
  )
}

export function PluginSettings() {
  const manifests = usePluginStore((s) => s.manifests)
  const withSettings = manifests.filter((m) => (m.settings?.length ?? 0) > 0)

  if (withSettings.length === 0) {
    return (
      <p className="text-sm text-muted-foreground">
        没有声明设置项的插件。安装插件后，其配置会出现在这里。
      </p>
    )
  }

  return (
    <div className="space-y-6">
      {withSettings.map((m) => (
        <PluginSettingGroup
          key={m.name}
          pluginName={m.name}
          title={m.title}
          settings={m.settings!}
        />
      ))}
    </div>
  )
}
