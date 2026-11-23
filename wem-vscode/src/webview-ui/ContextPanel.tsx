import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { compactSession, fetchContext } from './api'
import type { CompactStatus } from './generated/CompactStatus'
import type { ContextEntry } from './generated/ContextEntry'
import type { ContextSnapshot } from './generated/ContextSnapshot'
import type { ContextTokenUsage } from './generated/ContextTokenUsage'
import type { Message as ProtocolMessage } from './generated/Message'
import type { MessageKind } from './generated/MessageKind'

// ─── 常量与标签 ────────────────────────────────

type TokenKey = 'system' | 'tools' | 'runtime' | 'hooks' | 'messages'

/** 上下文 token 的六路构成（五路分项 + 总计对预算），顺序即堆叠顺序。 */
const TOKEN_SEGMENTS: ReadonlyArray<{ key: TokenKey; label: string }> = [
  { key: 'system', label: 'System 提示' },
  { key: 'tools', label: '工具声明' },
  { key: 'runtime', label: '运行时注入' },
  { key: 'hooks', label: 'Hook' },
  { key: 'messages', label: '消息' },
]

const MESSAGE_KIND_LABELS: Record<MessageKind, string> = {
  user: '用户',
  assistant: '助手',
  tool_result: '工具结果',
  environment: '环境',
  hook: 'Hook',
  compact: '压缩摘要',
  sub_agent: '子 Agent',
  notice: '提示',
}

const COMPACT_LABELS: Record<CompactStatus, string> = {
  idle: '未压缩',
  running: '压缩中',
  pending: '待应用',
}

const RECENT_USAGE_LIMIT = 8
/** 每条目的摘要宽松截断；超出部分点开看全文。 */
const PREVIEW_LIMIT = 220

// ─── 纯函数 ────────────────────────────────────

function formatTokens(value: number): string {
  if (value < 1000) return String(value)
  if (value < 100_000) return `${(value / 1000).toFixed(1)}k`
  return `${Math.round(value / 1000)}k`
}

function percentOf(value: number, budget: number): number {
  if (budget <= 0) return 0
  return (value / budget) * 100
}

function messageText(message: ProtocolMessage): string {
  return message.content
    .map((block) => {
      if (block.type === 'text') return block.text
      if (block.type === 'thinking') return ''
      if (block.type === 'tool_use') return `[${block.name}]`
      if (block.type === 'tool_result') {
        const inner = block.content
          .map((item) => {
            if (item.type === 'text') return item.text
            if (item.type === 'image') return `[image] ${item.path}`
            return ''
          })
          .filter(Boolean)
          .join(' ')
        return `[工具结果${block.is_error ? '·失败' : ''}] ${inner}`
      }
      return `[image] ${block.path}`
    })
    .filter(Boolean)
    .join(' ')
    .replace(/\s+/g, ' ')
    .trim()
}

interface ContextRow {
  id: string
  /** 条目类别，决定行首标签 */
  kind: string
  /** 全文；展示层负责截断 */
  text: string
}

function environmentRow(
  entry: Exclude<ContextEntry, { type: 'message' }>,
  index: number,
): ContextRow {
  if (entry.type === 'system') {
    return { id: `system-${index}`, kind: '系统提示', text: entry.payload }
  }
  if (entry.type === 'tool_set') {
    const { tools, generation, deferred_sources: deferred } = entry.payload
    const names = tools.map((tool) => tool.name).join('、')
    const deferredLine = deferred.length
      ? `\n延迟暴露的来源：${deferred.join('、')}`
      : ''
    return {
      id: `tool-set-${index}`,
      kind: `工具集 · 第 ${generation} 代`,
      text: `${tools.length} 个工具：${names}${deferredLine}`,
    }
  }
  if (entry.type === 'runtime') {
    return {
      id: `runtime-${index}`,
      kind: entry.payload.initial ? '运行时基线' : '运行时更新',
      text: entry.payload.content,
    }
  }
  return {
    id: `hook-${index}`,
    kind: `Hook · ${MESSAGE_KIND_LABELS[entry.payload.kind]}`,
    text: messageText(entry.payload),
  }
}

function buildRows(entries: ContextEntry[]): {
  messages: ContextRow[]
  environment: ContextRow[]
} {
  const messages: ContextRow[] = []
  const environment: ContextRow[] = []
  entries.forEach((entry, index) => {
    if (entry.type === 'message') {
      messages.push({
        id: `message-${index}`,
        kind: MESSAGE_KIND_LABELS[entry.payload.kind],
        text: messageText(entry.payload) || '（空内容）',
      })
    } else {
      environment.push(environmentRow(entry, index))
    }
  })
  return { messages, environment }
}

// ─── 面板 ──────────────────────────────────────

type ContextSection = 'messages' | 'environment'

/**
 * 上下文抽屉：展示「下一次 Step 将使用的上下文」——token 构成、条目清单、
 * 最近用量与压缩状态，并提供压缩动作。打开时取一次快照，之后手动刷新。
 */
export function ContextPanel({
  sessionId,
  agentId,
  streaming,
  onClose,
}: {
  sessionId: string
  agentId: string
  /** 本轮运行中不触发压缩：与头部按钮的可用条件保持一致 */
  streaming: boolean
  onClose(): void
}): React.ReactElement {
  const [snapshot, setSnapshot] = useState<ContextSnapshot | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [loading, setLoading] = useState(false)
  const [section, setSection] = useState<ContextSection>('messages')
  const [compacting, setCompacting] = useState(false)
  const drawerRef = useRef<HTMLDivElement>(null)

  const load = useCallback(async () => {
    setLoading(true)
    try {
      setSnapshot(await fetchContext(sessionId, agentId))
      setError(null)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setLoading(false)
    }
  }, [sessionId, agentId])

  useEffect(() => {
    void load()
  }, [load])

  // 面板接管焦点，Esc 只关抽屉（不误触发输入框的「停止运行」）
  useEffect(() => {
    drawerRef.current?.focus()
    const onKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') onClose()
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [onClose])

  const rows = useMemo(
    () => (snapshot ? buildRows(snapshot.entries) : { messages: [], environment: [] }),
    [snapshot],
  )

  async function compact(): Promise<void> {
    setCompacting(true)
    try {
      await compactSession(sessionId)
      await load()
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setCompacting(false)
    }
  }

  return (
    <div className="ctx-overlay" onClick={onClose}>
      <div
        className="ctx-drawer"
        ref={drawerRef}
        tabIndex={-1}
        onClick={(event) => event.stopPropagation()}
      >
        <header className="ctx-head">
          <span className="codicon codicon-pie-chart ctx-head-icon" />
          <div className="ctx-head-title">
            <strong>上下文</strong>
            <span>{snapshot ? `${snapshot.model} · ${snapshot.agent_id}` : agentId}</span>
          </div>
          {snapshot && (
            <span className={`ctx-compact ${snapshot.compact}`}>
              {COMPACT_LABELS[snapshot.compact]}
            </span>
          )}
          <button
            className="icon-button"
            onClick={() => void load()}
            disabled={loading}
            title="刷新快照"
          >
            <span className={`codicon codicon-refresh${loading ? ' spin' : ''}`} />
          </button>
          <button className="icon-button" onClick={onClose} title="关闭（Esc）">
            <span className="codicon codicon-close" />
          </button>
        </header>

        <div className="ctx-body">
          {error && <div className="error">{error}</div>}
          {!snapshot && loading && <div className="ctx-empty">正在读取上下文…</div>}
          {snapshot && (
            <>
              <TokenComposition tokens={snapshot.tokens} />
              <section className="ctx-section">
                <header className="ctx-section-head">
                  <span>条目</span>
                  <span className="ctx-section-meta">
                    {snapshot.stats.environment_count} 环境 · {snapshot.stats.message_count} 消息
                  </span>
                </header>
                <div className="ctx-tabs">
                  <button
                    className={section === 'messages' ? 'active' : ''}
                    onClick={() => setSection('messages')}
                  >
                    消息 {snapshot.stats.message_count}
                  </button>
                  <button
                    className={section === 'environment' ? 'active' : ''}
                    onClick={() => setSection('environment')}
                  >
                    环境 {snapshot.stats.environment_count}
                  </button>
                </div>
                {section === 'messages' && snapshot.stats.message_by_kind.length > 0 && (
                  <div className="ctx-kinds">
                    {snapshot.stats.message_by_kind.map(([kind, count]) => (
                      <span key={kind}>
                        {MESSAGE_KIND_LABELS[kind]} {count}
                      </span>
                    ))}
                  </div>
                )}
                <ContextRowList rows={rows[section]} />
              </section>
              <RecentUsage samples={snapshot.recent_usage.slice(-RECENT_USAGE_LIMIT)} />
            </>
          )}
        </div>

        <footer className="ctx-foot">
          <button
            className="primary"
            disabled={compacting || streaming}
            onClick={() => void compact()}
            title={
              streaming
                ? '本轮运行结束后可压缩'
                : '后台摘要压缩，下一个 step 边界生效'
            }
          >
            <span className={`codicon codicon-collapse-all${compacting ? ' spin' : ''}`} />
            {compacting ? '压缩中…' : '压缩上下文'}
          </button>
        </footer>
      </div>
    </div>
  )
}

// ─── 区块 ──────────────────────────────────────

function TokenComposition({ tokens }: { tokens: ContextTokenUsage }): React.ReactElement {
  // 堆叠宽度以「总量与预算中的较大者」为标尺：条尾的空隙就是剩余预算
  const scale = Math.max(tokens.total, tokens.budget, 1)
  const ratio = percentOf(tokens.total, tokens.budget)
  return (
    <section className="ctx-section">
      <header className="ctx-section-head">
        <span>Token 构成</span>
        <span className="ctx-section-meta">
          {formatTokens(tokens.total)} / {formatTokens(tokens.budget)} · {ratio.toFixed(0)}%
        </span>
      </header>
      <div
        className="ctx-bar"
        title={`总量 ${tokens.total} · 预算 ${tokens.budget}`}
      >
        {TOKEN_SEGMENTS.map(({ key }) => {
          const value = tokens[key]
          if (value <= 0) return null
          return (
            <span
              key={key}
              className={`ctx-bar-seg ${key}`}
              style={{ width: `${(value / scale) * 100}%` }}
              title={`${formatTokens(value)} tokens`}
            />
          )
        })}
      </div>
      <ul className="ctx-legend">
        {TOKEN_SEGMENTS.map(({ key, label }) => (
          <li key={key}>
            <span className={`ctx-dot ${key}`} />
            <span className="ctx-legend-label">{label}</span>
            <span className="ctx-legend-value">
              {formatTokens(tokens[key])} · {percentOf(tokens[key], tokens.budget).toFixed(0)}%
            </span>
          </li>
        ))}
      </ul>
      {tokens.tools_over_budget && (
        <p className="ctx-warn">
          工具声明超出软预算：可选项后已延迟暴露，核心工具不受影响。
        </p>
      )}
    </section>
  )
}

function ContextRowList({ rows }: { rows: ContextRow[] }): React.ReactElement {
  if (rows.length === 0) {
    return <div className="ctx-empty">这一类目前没有条目。</div>
  }
  return (
    <div className="ctx-list">
      {rows.map((row) => (
        <ContextRowView key={row.id} row={row} />
      ))}
    </div>
  )
}

function ContextRowView({ row }: { row: ContextRow }): React.ReactElement {
  const [open, setOpen] = useState(false)
  const truncated = row.text.length > PREVIEW_LIMIT
  const text =
    truncated && !open ? `${row.text.slice(0, PREVIEW_LIMIT)}…` : row.text
  return (
    <button
      className={`ctx-row${open ? ' open' : ''}`}
      onClick={() => truncated && setOpen(!open)}
      title={truncated ? (open ? '点此收起' : '点此展开全文') : undefined}
    >
      <span className="ctx-kind">{row.kind}</span>
      <span className="ctx-text">{text}</span>
    </button>
  )
}

function RecentUsage({
  samples,
}: {
  samples: ContextSnapshot['recent_usage']
}): React.ReactElement {
  // 每轮的「实际处理量」= 缓存命中 + 新建缓存 + 新输入；同一标尺便于横向比较
  const totals = samples.map(
    (sample) =>
      sample.cached_input_tokens +
      sample.cache_creation_input_tokens +
      sample.input_tokens,
  )
  const scale = Math.max(1, ...totals)
  return (
    <section className="ctx-section">
      <header className="ctx-section-head">
        <span>最近用量</span>
        <span className="ctx-section-meta">{samples.length} 次采样</span>
      </header>
      {samples.length === 0 ? (
        <div className="ctx-empty">还没有 provider 用量样本。</div>
      ) : (
        <>
          <div className="ctx-usage">
            {samples.map((sample, index) => (
              <div
                key={index}
                className="ctx-usage-row"
                title={[
                  `缓存命中 ${sample.cached_input_tokens}`,
                  `新建缓存 ${sample.cache_creation_input_tokens}`,
                  `新输入 ${sample.input_tokens}`,
                  `输出 ${sample.output_tokens}`,
                  `上下文 ${sample.context_used} / ${sample.context_budget}`,
                ].join(' · ')}
              >
                <span className="ctx-usage-bar">
                  {(
                    [
                      ['cached', sample.cached_input_tokens],
                      ['created', sample.cache_creation_input_tokens],
                      ['fresh', sample.input_tokens],
                    ] as const
                  ).map(([key, value]) =>
                    value > 0 ? (
                      <span
                        key={key}
                        className={`ctx-bar-seg ${key}`}
                        style={{ width: `${(value / scale) * 100}%` }}
                      />
                    ) : null,
                  )}
                </span>
                <span className="ctx-usage-value">
                  {formatTokens(totals[index])}
                  <span className="ctx-usage-ctx">
                    ctx {formatTokens(sample.context_used)}
                  </span>
                </span>
              </div>
            ))}
          </div>
          <div className="ctx-usage-legend">
            <span>
              <span className="ctx-dot cached" />
              缓存命中
            </span>
            <span>
              <span className="ctx-dot created" />
              新建缓存
            </span>
            <span>
              <span className="ctx-dot fresh" />
              新输入
            </span>
          </div>
        </>
      )}
    </section>
  )
}
