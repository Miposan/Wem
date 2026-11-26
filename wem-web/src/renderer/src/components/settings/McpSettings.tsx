/**
 * McpSettings — MCP server 配置（增删改 + 保存）
 *
 * 保存是合并语义：只写 agent.mcp_servers 这一节，wem.json 其余内容
 * （providers、hooks、手写注释）不动。保存即热重载——daemon 按新配置对齐
 * 连接（新加的连上、删掉的断开、配置变了的重连），用户不用重启。
 *
 * 表单按形态切换字段：stdio 是 command / args / env，HTTP 是 url / headers。
 * env 与 headers 的值可以写 ${VAR} 取环境变量：只在建连接时展开，配置里保持
 * 占位符原文，明文 token 不必落盘。读回来的值是打码值（*** 尾四位）：
 * 原样存回去 = 没改动，daemon 按 server 名 + 键名还原旧真值。
 *
 * 「最近失败」来自 agent.mcp.status：daemon 每次对齐后留下每个 server 最近
 * 一次没连上的原因，这里按名字对上号显示。
 */

import { useCallback, useEffect, useState } from 'react'
import { Plus, Trash2, Save, Loader2 } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import type { McpServerConfig } from '@/api/generated/McpServerConfig'
import { readMcpServers, readMcpStatus, writeMcpServers } from '@/api/agent'

/** 一种形态的字段：url 有值走 HTTP，否则 stdio（与后端配置语义一致） */
type ServerKind = 'stdio' | 'http'

/** 表单里的一行。键值对留成有序行，不在编辑途中压成对象——两个空键会互相覆盖 */
interface ServerRow {
  name: string
  kind: ServerKind
  command: string
  args: string[]
  env: Array<[string, string]>
  url: string
  headers: Array<[string, string]>
}

const EMPTY_ROW: ServerRow = {
  name: '',
  kind: 'stdio',
  command: '',
  args: [],
  env: [],
  url: '',
  headers: [],
}

function recordOf(rows: Array<[string, string]>): Record<string, string> {
  return Object.fromEntries(
    rows.filter(([key]) => key.trim() !== '').map(([key, value]) => [key.trim(), value]),
  )
}

/** 配置里的键值对象 → 有序编辑行 */
function pairs(record: Record<string, string | undefined> | null | undefined): Array<[string, string]> {
  return Object.entries(record ?? {}).map(([key, value]): [string, string] => [key, value ?? ''])
}

function toRow(config: McpServerConfig): ServerRow {
  return {
    name: config.name,
    kind: config.url ? 'http' : 'stdio',
    command: config.command,
    args: config.args,
    env: pairs(config.env),
    url: config.url ?? '',
    headers: pairs(config.headers),
  }
}

/** 只留这一种形态的字段：另一种形态的残留内容不写进文件，免得读者猜哪份生效 */
function toConfig(row: ServerRow): McpServerConfig {
  const name = row.name.trim()
  if (row.kind === 'http') {
    return { name, command: '', args: [], env: {}, url: row.url.trim(), headers: recordOf(row.headers) }
  }
  return {
    name,
    command: row.command.trim(),
    args: row.args.map((arg) => arg.trim()).filter((arg) => arg !== ''),
    env: recordOf(row.env),
    url: null,
    headers: {},
  }
}

export function McpSettings() {
  const [rows, setRows] = useState<ServerRow[]>([])
  const [failures, setFailures] = useState<Record<string, string>>({})
  const [loading, setLoading] = useState(true)
  const [saving, setSaving] = useState(false)
  const [message, setMessage] = useState<{ ok: boolean; text: string } | null>(null)

  const load = useCallback(async () => {
    setLoading(true)
    try {
      const [servers, status] = await Promise.all([readMcpServers(), readMcpStatus()])
      setRows(servers.map(toRow))
      setFailures(status)
    } catch (e) {
      setMessage({ ok: false, text: `读取失败: ${e}` })
    } finally {
      setLoading(false)
    }
  }, [])

  useEffect(() => { void load() }, [load])

  const patchRow = (idx: number, patch: Partial<ServerRow>) => {
    setRows((all) => all.map((row, i) => (i === idx ? { ...row, ...patch } : row)))
  }

  const addRow = () => setRows((all) => [...all, EMPTY_ROW])

  const removeRow = (idx: number) => setRows((all) => all.filter((_, i) => i !== idx))

  const handleSave = async () => {
    setSaving(true)
    setMessage(null)
    try {
      await writeMcpServers(rows.map(toConfig))
      setMessage({
        ok: true,
        text: '已生效——热重载按新配置对齐了连接，不用重启（连不上的原因见各条下方）',
      })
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
    <div className="h-full overflow-y-auto px-4 py-3 space-y-4">
      {rows.map((row, idx) => (
        <ServerCard
          key={idx}
          row={row}
          failure={failures[row.name.trim()]}
          onChange={(patch) => patchRow(idx, patch)}
          onRemove={() => removeRow(idx)}
        />
      ))}

      <button
        onClick={addRow}
        className="w-full flex items-center justify-center gap-1.5 rounded-md border border-dashed border-border py-2 text-xs text-muted-foreground hover:border-primary/40 hover:text-foreground transition-colors cursor-pointer"
      >
        <Plus className="h-3.5 w-3.5" /> 添加 MCP server
      </button>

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

// ─── server 卡片 ───────────────────────────────────────────────

function ServerCard({
  row, failure, onChange, onRemove,
}: {
  row: ServerRow
  /** 最近一次连不上的原因（daemon 对齐后留下）；None = 没失败过 */
  failure?: string
  onChange: (patch: Partial<ServerRow>) => void
  onRemove: () => void
}) {
  const shape = row.kind === 'http'
    ? row.url || 'HTTP 地址未填'
    : row.command || 'stdio 命令未填'

  return (
    <div className="rounded-md border border-border p-3 space-y-3 group">
      {/* 一眼看清这是哪个 server、什么形态、上次为什么没连上 */}
      <div className="flex items-baseline justify-between gap-2">
        <p className="min-w-0 text-xs truncate">
          <span className="font-medium">{row.name.trim() || '（未命名）'}</span>
          <span className="text-muted-foreground"> · {row.kind === 'http' ? 'HTTP' : 'stdio'} · {shape}</span>
        </p>
        <button
          onClick={onRemove}
          title="删除此 server"
          className="shrink-0 flex items-center gap-1 text-xs text-muted-foreground hover:text-destructive transition-colors cursor-pointer"
        >
          <Trash2 className="h-3.5 w-3.5" /> 删除
        </button>
      </div>
      {failure && (
        <p className="text-[11px] text-destructive">最近失败: {failure}</p>
      )}

      <div className="grid grid-cols-2 gap-2.5">
        <div className="space-y-1">
          <Label className="text-xs">名字</Label>
          <Input
            value={row.name}
            placeholder="github"
            onChange={(e) => onChange({ name: e.target.value })}
            className="font-mono text-xs"
          />
          <p className="text-[11px] text-muted-foreground">
            工具名按 mcp__{'<名字>'}__{'<工具>'} 拼，不能为空、不能重名、不能含 __ 或 :
          </p>
        </div>
        <div className="space-y-1">
          <Label className="text-xs">形态</Label>
          <select
            value={row.kind}
            onChange={(e) => onChange({ kind: e.target.value as ServerKind })}
            className="h-8 w-full rounded-md border border-input bg-transparent px-2 text-sm outline-none focus-visible:border-ring"
          >
            <option value="stdio">stdio（本地命令）</option>
            <option value="http">HTTP（远程端点，可带鉴权头）</option>
          </select>
        </div>
      </div>

      {row.kind === 'stdio' ? (
        <>
          <div className="space-y-1">
            <Label className="text-xs">命令</Label>
            <Input
              value={row.command}
              placeholder="npx"
              onChange={(e) => onChange({ command: e.target.value })}
              className="font-mono text-xs"
            />
          </div>

          <div className="space-y-1.5">
            <Label className="text-xs">参数</Label>
            {row.args.map((arg, i) => (
              <div key={i} className="flex items-center gap-2">
                <Input
                  value={arg}
                  placeholder="-y @modelcontextprotocol/server-github"
                  onChange={(e) =>
                    onChange({ args: row.args.map((a, j) => (j === i ? e.target.value : a)) })
                  }
                  className="font-mono text-xs"
                />
                <button
                  onClick={() => onChange({ args: row.args.filter((_, j) => j !== i) })}
                  title="删除参数"
                  className="shrink-0 w-6 h-6 flex items-center justify-center rounded text-muted-foreground hover:text-destructive transition-colors cursor-pointer"
                >
                  <Trash2 className="h-3.5 w-3.5" />
                </button>
              </div>
            ))}
            <button
              onClick={() => onChange({ args: [...row.args, ''] })}
              className="text-xs text-muted-foreground hover:text-foreground transition-colors cursor-pointer"
            >
              + 添加参数
            </button>
          </div>

          <div className="space-y-1.5">
            <Label className="text-xs">环境变量</Label>
            <KeyValueRows
              rows={row.env}
              onChange={(env) => onChange({ env })}
              keyPlaceholder="GITHUB_TOKEN"
              valuePlaceholder="${GITHUB_TOKEN}"
              addLabel="添加环境变量"
            />
            <p className="text-[11px] text-muted-foreground">
              值可写 ${'{VAR}'} 取环境变量，建连接时才展开；*** 开头 = 已保存（未修改）
            </p>
          </div>
        </>
      ) : (
        <>
          <div className="space-y-1">
            <Label className="text-xs">地址（url）</Label>
            <Input
              value={row.url}
              placeholder="https://mcp.example.com/mcp"
              onChange={(e) => onChange({ url: e.target.value })}
              className="font-mono text-xs"
            />
            <p className="text-[11px] text-muted-foreground">只支持 http:// 与 https://</p>
          </div>

          <div className="space-y-1.5">
            <Label className="text-xs">请求头</Label>
            <KeyValueRows
              rows={row.headers}
              onChange={(headers) => onChange({ headers })}
              keyPlaceholder="Authorization"
              valuePlaceholder="Bearer ${MCP_TOKEN}"
              addLabel="添加请求头"
            />
            <p className="text-[11px] text-muted-foreground">
              鉴权头写在这里；值可写 ${'{VAR}'} 取环境变量，明文 token 不必落盘；*** 开头 = 已保存（未修改）
            </p>
          </div>
        </>
      )}
    </div>
  )
}

// ─── 键值行（环境变量 / 请求头共用）────────────────────────────

function KeyValueRows({
  rows, onChange, keyPlaceholder, valuePlaceholder, addLabel,
}: {
  rows: Array<[string, string]>
  onChange: (rows: Array<[string, string]>) => void
  keyPlaceholder: string
  valuePlaceholder: string
  addLabel: string
}) {
  return (
    <div className="space-y-1.5">
      {rows.map(([key, value], i) => (
        <div key={i} className="flex items-center gap-2">
          <Input
            value={key}
            placeholder={keyPlaceholder}
            onChange={(e) =>
              onChange(rows.map((row, j) => (j === i ? [e.target.value, row[1]] : row)))
            }
            className="w-2/5 font-mono text-xs"
          />
          <Input
            value={value}
            placeholder={valuePlaceholder}
            onChange={(e) =>
              onChange(rows.map((row, j) => (j === i ? [row[0], e.target.value] : row)))
            }
            className="flex-1 font-mono text-xs"
          />
          <button
            onClick={() => onChange(rows.filter((_, j) => j !== i))}
            title="删除这一行"
            className="shrink-0 w-6 h-6 flex items-center justify-center rounded text-muted-foreground hover:text-destructive transition-colors cursor-pointer"
          >
            <Trash2 className="h-3.5 w-3.5" />
          </button>
        </div>
      ))}
      <button
        onClick={() => onChange([...rows, ['', '']])}
        className="text-xs text-muted-foreground hover:text-foreground transition-colors cursor-pointer"
      >
        + {addLabel}
      </button>
    </div>
  )
}
