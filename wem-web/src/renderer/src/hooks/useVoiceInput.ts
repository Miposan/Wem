/**
 * useVoiceInput — 实时语音输入（按句转写）
 *
 * 点击开始 → AudioWorklet 直采 16k mono PCM（不经 webm 编解码）→
 * 能量检测切句（说话停顿即一句）→ 每句调 audio.transcribe →
 * onSentence 回调逐句追加（Agent 面板接进输入框，边说边见字）。
 * 点击结束 → flush 未完的最后一段 → 等转写队列排空。
 *
 * 切句参数的语义：停顿 0.6s 判定一句结束（说话人换气不触发）；
 * 句子硬上限 15s（daemon 侧 VAD 还有 20s 上限，双保险）；短于 0.3s
 * 的语音（咳嗽/咔哒）不送转写。句子转写走串行队列保证顺序。
 */

import { useCallback, useRef, useState } from 'react'
import { transcribeAudio } from '@/api/audio'

// ─── WAV 编码（16k mono PCM16，输入已是 16k 采样）──────────────

function pcmToWav(samples: Float32Array): Uint8Array {
  const bytes = new Uint8Array(44 + samples.length * 2)
  const view = new DataView(bytes.buffer)
  const ascii = (off: number, s: string) => {
    for (let i = 0; i < s.length; i++) view.setUint8(off + i, s.charCodeAt(i))
  }
  ascii(0, 'RIFF')
  view.setUint32(4, 36 + samples.length * 2, true)
  ascii(8, 'WAVE')
  ascii(12, 'fmt ')
  view.setUint32(16, 16, true)
  view.setUint16(20, 1, true) // PCM
  view.setUint16(22, 1, true) // mono
  view.setUint32(24, 16000, true)
  view.setUint32(28, 32000, true)
  view.setUint16(32, 2, true)
  view.setUint16(34, 16, true)
  ascii(36, 'data')
  view.setUint32(40, samples.length * 2, true)
  for (let i = 0; i < samples.length; i++) {
    const s = Math.max(-1, Math.min(1, samples[i]))
    view.setInt16(44 + i * 2, s < 0 ? s * 0x8000 : s * 0x7fff, true)
  }
  return bytes
}

// ─── AudioWorklet（内联 blob——构建管线不处理 worklet 文件）────

const WORKLET_SRC = `
class CaptureProcessor extends AudioWorkletProcessor {
  process(inputs) {
    const ch = inputs[0] && inputs[0][0]
    if (ch) this.port.postMessage(ch.slice(0))
    return true
  }
}
registerProcessor('wem-capture', CaptureProcessor)
`

// ─── 能量切句参数 ──────────────────────────────────────────────

const SILENCE_MS = 600   // 停顿超过此值切句（换气不触发）
const ENTER_MS = 80      // 能量超阈值持续此值判定开始说话
const MIN_SEG_MS = 300   // 更短的语音段（噪声）不送转写
const MAX_SEG_MS = 15000 // 句子硬上限，超长强制切

// ─── Hook ──────────────────────────────────────────────────────

export function useVoiceInput(onSentence: (text: string) => void) {
  const [recording, setRecording] = useState(false)
  const [busy, setBusy] = useState(false) // 转写队列还有句子在途
  const [error, setError] = useState<string | null>(null)

  const ctxRef = useRef<AudioContext | null>(null)
  const streamRef = useRef<MediaStream | null>(null)
  const nodeRef = useRef<AudioWorkletNode | null>(null)

  // 切句状态（onmessage 里跑，用 ref 不触发渲染）
  const segRef = useRef<Float32Array[]>([])   // 当前句的 PCM 分片
  const segMsRef = useRef(0)                  // 当前句时长
  const speakingRef = useRef(false)
  const aboveMsRef = useRef(0)                // 连续超阈值时长（进入判定）
  const lastVoiceMsRef = useRef(0)            // 最后一次有声时刻
  const thresholdRef = useRef(0.006)          // 能量阈值（开头自适应）
  const calibratedRef = useRef(false)
  const noiseBufRef = useRef<number[]>([])    // 开头噪声基线采样

  // 串行转写队列（保证句序）
  const queueRef = useRef<Promise<void>>(Promise.resolve())
  const pendingRef = useRef(0) // 在途句数（busy 状态）

  const flushSegment = useCallback(
    () => {
      const seg = segRef.current
      segRef.current = []
      segMsRef.current = 0
      speakingRef.current = false
      aboveMsRef.current = 0
      lastVoiceMsRef.current = 0
      if (seg.length === 0) return
      // 句尾的停顿静音包含在内（~0.6s）——daemon 侧 VAD 会剥，本地不裁
      const wav = pcmToWav(mergeFloat32(seg))
      pendingRef.current += 1
      setBusy(true)
      queueRef.current = queueRef.current
        .then(async () => {
          // 语音输入单人说话：分段直接拼接（speaker 场景留给会议等消费方）
          const text = (await transcribeAudio(wav)).map((s) => s.text).join('')
          if (text.trim()) {
            onSentence(text.trim())
          }
        })
        .catch((e) => {
          setError(`转写失败: ${e instanceof Error ? e.message : String(e)}`)
        })
        .finally(() => {
          pendingRef.current -= 1
          if (pendingRef.current === 0) setBusy(false)
        })
    },
    [onSentence],
  )

  const onPcm = useCallback(
    (chunk: Float32Array) => {
      const blockMs = (chunk.length / 16000) * 1000
      // RMS 能量
      let sum = 0
      for (let i = 0; i < chunk.length; i++) sum += chunk[i] * chunk[i]
      const rms = Math.sqrt(sum / chunk.length)

      // 前 300ms 校准背景噪声基线（阈值 = max(基线×3, 下限)）
      if (!calibratedRef.current) {
        noiseBufRef.current.push(rms)
        if (noiseBufRef.current.length >= 38) { // ~300ms（块 8ms）
          const sorted = [...noiseBufRef.current].sort((a, b) => a - b)
          const median = sorted[Math.floor(sorted.length / 2)]
          thresholdRef.current = Math.max(median * 3, 0.005)
          calibratedRef.current = true
        }
        return
      }

      const now = segMsRef.current + blockMs

      if (rms > thresholdRef.current) {
        aboveMsRef.current += blockMs
        lastVoiceMsRef.current = now
        if (!speakingRef.current && aboveMsRef.current >= ENTER_MS) {
          speakingRef.current = true
        }
      } else {
        aboveMsRef.current = 0
      }

      if (speakingRef.current) {
        segRef.current.push(chunk)
        segMsRef.current = now
        // 停顿切句 / 硬上限切句
        if (now - lastVoiceMsRef.current >= SILENCE_MS || segMsRef.current >= MAX_SEG_MS) {
          flushSegment()
          segMsRef.current = 0
        }
      } else {
        // 不在说话：块时长不计入句子，仅推进静音时钟（lastVoice 语义同步归零）
        segMsRef.current = 0
        lastVoiceMsRef.current = 0
      }
    },
    [flushSegment],
  )

  const start = useCallback(async (): Promise<void> => {
    setError(null)
    try {
      const ctx = new AudioContext({ sampleRate: 16000 })
      const stream = await navigator.mediaDevices.getUserMedia({ audio: true })
      const url = URL.createObjectURL(new Blob([WORKLET_SRC], { type: 'application/javascript' }))
      await ctx.audioWorklet.addModule(url)
      URL.revokeObjectURL(url)
      const src = ctx.createMediaStreamSource(stream)
      const node = new AudioWorkletNode(ctx, 'wem-capture')
      node.port.onmessage = (e) => onPcm(e.data as Float32Array)
      src.connect(node) // 不连 destination（无回放）
      ctxRef.current = ctx
      streamRef.current = stream
      nodeRef.current = node
      // 切句状态复位（复用 hook 时校准重新来）
      calibratedRef.current = false
      noiseBufRef.current = []
      setRecording(true)
    } catch (e) {
      setError('无法开始录音：' + (e instanceof Error ? e.message : String(e)))
    }
  }, [onPcm])

  /** 结束：flush 剩余语音段 → 关采集 → 等队列转写完 */
  const stop = useCallback(async (): Promise<void> => {
    const ctx = ctxRef.current
    const stream = streamRef.current
    const node = nodeRef.current
    ctxRef.current = null
    streamRef.current = null
    nodeRef.current = null
    setRecording(false)

    // 正在说的最后半句（没等到停顿）也转写
    if (segRef.current.length > 0 && segMsRef.current >= MIN_SEG_MS) {
      flushSegment()
    } else {
      segRef.current = []
    }

    node?.port.close()
    node?.disconnect()
    stream?.getTracks().forEach((t) => t.stop())
    await ctx?.close().catch(() => undefined)

    await queueRef.current
  }, [flushSegment])

  return { recording, busy, error, start, stop }
}

// ─── 辅助 ──────────────────────────────────────────────────────

function mergeFloat32(chunks: Float32Array[]): Float32Array {
  let len = 0
  for (const c of chunks) len += c.length
  const out = new Float32Array(len)
  let off = 0
  for (const c of chunks) {
    out.set(c, off)
    off += c.length
  }
  return out
}
