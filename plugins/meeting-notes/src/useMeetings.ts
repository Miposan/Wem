/**
 * useMeetings — 会议状态与管线动作
 *
 * 会议列表持久化在插件 KV（storage key: meetings）。管线动作
 * （开始/结束录音、转写、整理、删除）驱动单条会议的状态机：
 * recording → transcribing → sorting → done（任何一步失败 → error）。
 * 流式整理时经 patchSummary 局部刷新，避免整页重渲染打断阅读。
 */
import { useCallback, useEffect, useRef, useState } from 'react'
import type { PluginContext } from './context'
import {
  Recorder, summarize, uid,
  type Meeting,
} from './pipeline'
import { transcribeMeeting } from './audio'

const STORAGE_KEY = 'meetings'

async function loadMeetings(ctx: PluginContext): Promise<Meeting[]> {
  const raw = await ctx.storage.get(STORAGE_KEY)
  try {
    return raw ? (JSON.parse(raw) as Meeting[]) : []
  } catch {
    return []
  }
}

export function useMeetings(ctx: PluginContext) {
  const [meetings, setMeetings] = useState<Meeting[]>([])
  const [activeId, setActiveId] = useState<string | null>(null)
  const recorderRef = useRef(new Recorder())

  // 初始加载
  useEffect(() => {
    void loadMeetings(ctx).then(setMeetings)
  }, [ctx])

  const persist = useCallback(
    (next: Meeting[]) => {
      void ctx.storage.set(STORAGE_KEY, JSON.stringify(next))
    },
    [ctx],
  )

  /** 更新一条会议（局部替换 + 持久化） */
  const patch = useCallback(
    (m: Meeting) => {
      setMeetings((prev) => {
        const next = prev.some((x) => x.id === m.id)
          ? prev.map((x) => (x.id === m.id ? m : x))
          : [m, ...prev]
        persist(next)
        return next
      })
    },
    [persist],
  )

  const patchSummary = useCallback(
    (id: string, summary: string) => {
      // 只改内存态（流式高频），落盘交给收尾时的 patch
      setMeetings((prev) => prev.map((x) => (x.id === id ? { ...x, summary } : x)))
    },
    [],
  )

  const get = useCallback(
    (id: string) => meetings.find((x) => x.id === id),
    [meetings],
  )

  // ─── 管线动作 ────────────────────────────────────────────────

  const startMeeting = useCallback(async (): Promise<void> => {
    try {
      await recorderRef.current.start()
    } catch (e) {
      throw new Error('无法开始录音：' + (e instanceof Error ? e.message : String(e)))
    }
    const m: Meeting = {
      id: uid(),
      title: '会议 ' + new Date().toLocaleString('zh-CN', { hour12: false }),
      createdAt: Date.now(),
      durationSec: 0,
      status: 'recording',
      audioPath: null,
      transcript: null,
      summary: null,
      error: null,
    }
    m.audioPath = 'audio/' + m.id + '.webm'
    patch(m)
    setActiveId(m.id)
  }, [patch])

  const finishMeeting = useCallback(async (m: Meeting): Promise<void> => {
    const rec = recorderRef.current
    const blob = await rec.stop()
    const durationSec = Math.round((Date.now() - rec.startedAt) / 1000)
    const started: Meeting = { ...m, durationSec, status: 'transcribing' }
    patch(started)
    if (!blob || blob.size === 0) {
      patch({ ...started, status: 'error', error: '没有录到音频' })
      return
    }
    try {
      // 存原始 webm（体积小）；转写走 audio.transcribe（客户端解码切段）
      await ctx.fs.writeFile(started.audioPath!, new Uint8Array(await blob.arrayBuffer()))
      const transcript = await transcribeMeeting(ctx, blob)
      patch({ ...started, transcript })
      await runSort({ ...started, transcript })
    } catch (e) {
      patch({ ...started, status: 'error', error: e instanceof Error ? e.message : String(e) })
    }
  }, [ctx, patch])

  /** 转写失败后重试（音频已在数据目录） */
  const retryTranscribe = useCallback(async (m: Meeting): Promise<void> => {
    const started: Meeting = { ...m, status: 'transcribing', error: null }
    patch(started)
    try {
      const buf = await ctx.fs.readFile(m.audioPath!)
      // slice() 复制成精确的 Uint8Array<ArrayBuffer>，满足 BlobPart 类型
      const blob = new Blob([buf.slice().buffer], { type: 'audio/webm' })
      const transcript = await transcribeMeeting(ctx, blob)
      patch({ ...started, transcript })
      await runSort({ ...started, transcript })
    } catch (e) {
      patch({ ...started, status: 'error', error: e instanceof Error ? e.message : String(e) })
    }
  }, [ctx, patch])

  const runSort = useCallback(async (m: Meeting): Promise<void> => {
    const started: Meeting = { ...m, status: 'sorting', error: null }
    patch(started)
    try {
      const summary = await summarize(ctx, m.transcript!, (partial) => {
        patchSummary(m.id, partial)
      })
      patch({ ...started, summary, status: 'done' })
    } catch (e) {
      patch({ ...started, status: 'error', error: '整理失败：' + (e instanceof Error ? e.message : String(e)) })
    }
  }, [ctx, patch, patchSummary])

  const removeMeeting = useCallback(async (id: string): Promise<void> => {
    const m = meetings.find((x) => x.id === id)
    if (m?.audioPath) {
      await ctx.fs.remove(m.audioPath).catch(() => undefined)
    }
    const next = meetings.filter((x) => x.id !== id)
    setMeetings(next)
    persist(next)
    if (activeId === id) setActiveId(null)
  }, [meetings, ctx, persist, activeId])

  return {
    meetings, activeId, setActiveId, get,
    recording: recorderRef.current.recording,
    recorder: recorderRef.current,
    startMeeting, finishMeeting, retryTranscribe, runSort, removeMeeting,
  }
}
