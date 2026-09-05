/**
 * MeetingNotes — 会议纪要主页面
 *
 * 布局：左列会议列表（新会议 + 历史，状态徽标）；右列详情
 * （录音卡 / 空态 / 会议详情）。录音进行中时列表只读。
 */
import { useEffect, useState } from 'react'
import { useMeetings } from './useMeetings'
import { fmtDate, fmtDuration, type Meeting } from './pipeline'
import { Markdown } from './markdown'
import type { PluginContext } from './context'

const STATUS_LABEL: Record<Meeting['status'], string> = {
  recording: '录音中',
  transcribing: '转写中',
  sorting: '整理中',
  done: '完成',
  error: '出错',
}

function badgeClass(status: Meeting['status']): string {
  if (status === 'recording' || status === 'error') return 'mn-badge err'
  if (status === 'transcribing' || status === 'sorting') return 'mn-badge busy'
  return 'mn-badge'
}

// ─── 左列：会议列表 ────────────────────────────────────────────

function MeetingList({ meetings, activeId, recording, onSelect, onNew }: {
  meetings: Meeting[]
  activeId: string | null
  recording: boolean
  onSelect: (id: string) => void
  onNew: () => void
}) {
  return (
    <div className="mn-list">
      <div className="mn-list-head">
        <span className="mn-list-title">会议</span>
        <button className="mn-btn primary" disabled={recording} onClick={onNew}>
          ＋ 新会议
        </button>
      </div>
      <div className="mn-list-body">
        {meetings.map((m) => (
          <div
            key={m.id}
            className={'mn-item' + (m.id === activeId ? ' active' : '')}
            onClick={() => onSelect(m.id)}
          >
            <div className="mn-item-title">{m.title}</div>
            <div className="mn-item-meta">
              <span>{fmtDate(m.createdAt)} · {fmtDuration(m.durationSec)}</span>
              {m.status !== 'done' && <span className={badgeClass(m.status)}>{STATUS_LABEL[m.status]}</span>}
            </div>
          </div>
        ))}
        {meetings.length === 0 && (
          <div className="mn-list-empty">还没有会议</div>
        )}
      </div>
    </div>
  )
}

// ─── 录音卡（草稿 / 录音中）────────────────────────────────────

function DraftCard({ onStart, error }: { onStart: () => void; error: string | null }) {
  return (
    <div className="mn-rec-card">
      <p className="mn-hint">准备好后开始录音，结束后自动转写并整理。</p>
      {error && <p className="mn-error">{error}</p>}
      <button className="mn-btn primary mn-rec-start" onClick={onStart}>● 开始录音</button>
    </div>
  )
}

function RecordingCard({ recorder, onStop }: {
  recorder: { startedAt: number; recording: boolean }
  onStop: () => void
}) {
  const [elapsed, setElapsed] = useState(0)
  useEffect(() => {
    const t = setInterval(() => setElapsed((Date.now() - recorder.startedAt) / 1000), 500)
    return () => clearInterval(t)
  }, [recorder.startedAt])

  return (
    <div className="mn-rec-card">
      <div className="mn-rec-status"><span className="mn-rec-dot" />录音中</div>
      <div className="mn-timer">{fmtDuration(elapsed)}</div>
      <button className="mn-btn" onClick={onStop}>■ 结束并处理</button>
    </div>
  )
}

// ─── 会议详情 ──────────────────────────────────────────────────

function MeetingDetail({ m, onRetrySort, onRetryTranscribe, onDelete }: {
  m: Meeting
  onRetrySort: () => void
  onRetryTranscribe: () => void
  onDelete: () => void
}) {
  return (
    <div className="mn-detail">
      <h2 className="mn-detail-title">{m.title}</h2>
      <p className="mn-status">
        {fmtDate(m.createdAt)} · 时长 {fmtDuration(m.durationSec)}
        {m.status !== 'done' && <> · {STATUS_LABEL[m.status]}</>}
      </p>
      {m.error && <p className="mn-error">{m.error}</p>}

      <div className="mn-actions">
        {m.transcript && (
          <button className="mn-btn" disabled={m.status === 'sorting'} onClick={onRetrySort}>
            重新整理
          </button>
        )}
        {m.status === 'error' && !m.transcript && (
          <button className="mn-btn" onClick={onRetryTranscribe}>重试转写</button>
        )}
        <button className="mn-btn danger" onClick={onDelete}>删除</button>
      </div>

      {m.transcript && (
        <section className="mn-sec">
          <h3>转写原文</h3>
          <div className="mn-transcript">{m.transcript}</div>
        </section>
      )}

      {(m.summary || m.status === 'sorting') && (
        <section className="mn-sec">
          <h3>纪要</h3>
          {m.summary ? <Markdown src={m.summary} /> : <p className="mn-hint">整理中…</p>}
        </section>
      )}
    </div>
  )
}

// ─── 主页面 ────────────────────────────────────────────────────

export function MeetingNotes({ ctx }: { ctx: PluginContext }) {
  const s = useMeetings(ctx)
  const [drafting, setDrafting] = useState(false)
  const [startError, setStartError] = useState<string | null>(null)
  const active = s.activeId ? s.get(s.activeId) : null
  const recordingMeeting = s.meetings.find((m) => m.status === 'recording')

  const handleNew = () => {
    setDrafting(true)
    setStartError(null)
    s.setActiveId(null)
  }

  const handleStart = () => {
    void s.startMeeting().then(() => setDrafting(false)).catch((e: Error) => setStartError(e.message))
  }

  return (
    <div className="mn-root">
      <MeetingList
        meetings={s.meetings}
        activeId={s.activeId}
        recording={s.recording}
        onSelect={s.setActiveId}
        onNew={handleNew}
      />
      <div className="mn-main">
        {recordingMeeting ? (
          <RecordingCard
            recorder={s.recorder}
            onStop={() => void s.finishMeeting(recordingMeeting)}
          />
        ) : drafting ? (
          <DraftCard onStart={handleStart} error={startError} />
        ) : active ? (
          <MeetingDetail
            m={active}
            onRetrySort={() => void s.runSort(active)}
            onRetryTranscribe={() => void s.retryTranscribe(active)}
            onDelete={() => void s.removeMeeting(active.id)}
          />
        ) : (
          <div className="mn-empty">
            {s.meetings.length ? '选择一场会议' : '还没有会议，点「新会议」开始录音'}
          </div>
        )}
      </div>
    </div>
  )
}
