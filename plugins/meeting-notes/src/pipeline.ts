/**
 * pipeline — 会议管线：录音、转写、agent 整理
 *
 * 录音（MediaRecorder）→ 音频落插件数据目录（ctx.fs）→
 * 转写（OpenAI 兼容 audio/transcriptions）→ agent 整理（临时会话，
 * 流式 text_delta，turn_end 收尾后销毁会话）。
 */
import type { PluginContext } from './context'

// ─── 会议模型 ──────────────────────────────────────────────────

export type MeetingStatus = 'recording' | 'transcribing' | 'sorting' | 'done' | 'error'

export interface Meeting {
  id: string
  title: string
  createdAt: number
  durationSec: number
  status: MeetingStatus
  audioPath: string | null
  transcript: string | null
  summary: string | null
  error: string | null
}

export const uid = (): string =>
  Date.now().toString(36) + Math.random().toString(36).slice(2, 8)

export function fmtDuration(sec: number): string {
  const m = Math.floor(sec / 60)
  const s = Math.floor(sec % 60)
  return `${m}:${String(s).padStart(2, '0')}`
}

export function fmtDate(ts: number): string {
  const d = new Date(ts)
  const p = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`
}

// ─── 录音 ──────────────────────────────────────────────────────

export class Recorder {
  private recorder: MediaRecorder | null = null
  private chunks: Blob[] = []
  startedAt = 0

  async start(): Promise<void> {
    const stream = await navigator.mediaDevices.getUserMedia({ audio: true })
    const mime = MediaRecorder.isTypeSupported('audio/webm;codecs=opus')
      ? 'audio/webm;codecs=opus'
      : 'audio/webm'
    this.chunks = []
    this.recorder = new MediaRecorder(stream, { mimeType: mime })
    this.recorder.ondataavailable = (e) => {
      if (e.data.size > 0) this.chunks.push(e.data)
    }
    this.recorder.start(1000)
    this.startedAt = Date.now()
  }

  stop(): Promise<Blob | null> {
    return new Promise((resolve) => {
      const rec = this.recorder
      if (!rec || rec.state === 'inactive') return resolve(null)
      rec.onstop = () => {
        rec.stream.getTracks().forEach((t) => t.stop())
        this.recorder = null
        resolve(new Blob(this.chunks, { type: rec.mimeType || 'audio/webm' }))
      }
      rec.stop()
    })
  }

  get recording(): boolean {
    return this.recorder !== null && this.recorder.state === 'recording'
  }
}

// ─── agent 整理（临时会话）─────────────────────────────────────

const SUMMARIZE_PROMPT = [
  '你是会议纪要助手。把下面的会议录音转写整理成结构化中文纪要，用 markdown 输出，包含以下小节（没有内容的小节省略）：',
  '## 概要（一两句话）',
  '## 讨论要点（按话题分组）',
  '## 结论与决定',
  '## 待办（有负责人就标注）',
  '要求：保留关键事实和数字，纠正明显的转写错别字，不编造内容。直接输出纪要正文。',
].join('\n')

/**
 * 开临时会话让 agent 整理转写文本。onDelta 流式回调部分结果；
 * turn_end / run_settled 收尾，结束后销毁会话。
 */
export function summarize(
  ctx: PluginContext,
  transcript: string,
  onDelta?: (partial: string) => void,
): Promise<string> {
  return new Promise((resolve, reject) => {
    let sessionId: string | null = null
    let text = ''
    let settled = false

    const finish = async (err?: Error) => {
      if (settled) return
      settled = true
      sub?.dispose()
      if (sessionId) {
        await ctx.rpc
          .call('sessions.destroy', { session_id: sessionId })
          .catch(() => undefined)
      }
      if (err) reject(err)
      else resolve(text.trim())
    }

    // 订阅本会话的流式事件，拼 assistant 文本
    const sub = ctx.on('agent:event', (raw) => {
      const n = raw as { session_id?: string; event?: { type: string; text?: string; message?: string } }
      if (n.session_id !== sessionId) return
      const ev = n.event
      if (!ev) return
      if (ev.type === 'text_delta') {
        text += ev.text ?? ''
        onDelta?.(text)
      } else if (ev.type === 'turn_end' || ev.type === 'run_settled') {
        void finish()
      } else if (ev.type === 'error') {
        void finish(new Error(ev.message || 'agent 出错'))
      }
    })

    void (async () => {
      try {
        const r = await ctx.rpc.call<{ session_id: string }>('sessions.create', {})
        sessionId = r.session_id
        await ctx.rpc.call('session.send', {
          session_id: sessionId,
          message: SUMMARIZE_PROMPT + '\n\n会议转写：\n' + transcript,
        })
      } catch (e) {
        void finish(e instanceof Error ? e : new Error(String(e)))
      }
    })()
  })
}
