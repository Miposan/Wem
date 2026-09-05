/**
 * useVoiceInput — 短语音转文字（语音输入）
 *
 * 点击开始/再点结束（非按住式，容错好）+ 转写文本由调用方决定去向
 * （Agent 面板进输入框可编辑，不自动发送）。
 *
 * 音频通路：MediaRecorder 出 webm/opus → WebAudio decodeAudioData 解码 →
 * OfflineAudioContext 重采样 16k mono → PCM16 WAV 编码 → base64 调
 * audio.transcribe（25MB 内直传；短语音输入远小于此）。
 * 解码在客户端做，daemon 零解码器依赖。
 */

import { useCallback, useRef, useState } from 'react'
import { transcribeAudio } from '@/api/audio'

// ─── WAV 编码（16k mono PCM16）─────────────────────────────────

/** AudioBuffer → 16k mono WAV 字节（重采样 + 单声道混合 + PCM16） */
export async function audioBufferToWav16k(buffer: AudioBuffer): Promise<Uint8Array> {
  // 重采样 + 降混到 16k mono：OfflineAudioContext 一次搞定
  const targetRate = 16000
  const length = Math.max(1, Math.ceil(buffer.duration * targetRate))
  const offline = new OfflineAudioContext(1, length, targetRate)
  const src = offline.createBufferSource()
  src.buffer = buffer
  src.connect(offline.destination)
  src.start()
  const rendered = await offline.startRendering()
  const samples = rendered.getChannelData(0)

  // PCM16 量化 + WAV 头
  const bytes = new Uint8Array(44 + samples.length * 2)
  const view = new DataView(bytes.buffer)
  writeAscii(view, 0, 'RIFF')
  view.setUint32(4, 36 + samples.length * 2, true)
  writeAscii(view, 8, 'WAVE')
  writeAscii(view, 12, 'fmt ')
  view.setUint32(16, 16, true) // fmt chunk 大小
  view.setUint16(20, 1, true) // PCM
  view.setUint16(22, 1, true) // mono
  view.setUint32(24, targetRate, true)
  view.setUint32(28, targetRate * 2, true) // byte rate
  view.setUint16(32, 2, true) // block align
  view.setUint16(34, 16, true) // bits per sample
  writeAscii(view, 36, 'data')
  view.setUint32(40, samples.length * 2, true)
  for (let i = 0; i < samples.length; i++) {
    const s = Math.max(-1, Math.min(1, samples[i]))
    view.setInt16(44 + i * 2, s < 0 ? s * 0x8000 : s * 0x7fff, true)
  }
  return bytes
}

function writeAscii(view: DataView, offset: number, s: string): void {
  for (let i = 0; i < s.length; i++) view.setUint8(offset + i, s.charCodeAt(i))
}

/** Blob（webm 等任意浏览器可解码格式）→ 16k mono WAV */
export async function blobToWav16k(blob: Blob): Promise<Uint8Array> {
  const arrayBuffer = await blob.arrayBuffer()
  const ctx = new AudioContext()
  try {
    const decoded = await ctx.decodeAudioData(arrayBuffer)
    return await audioBufferToWav16k(decoded)
  } finally {
    void ctx.close()
  }
}

// ─── Hook ──────────────────────────────────────────────────────

export function useVoiceInput() {
  const [recording, setRecording] = useState(false)
  const [transcribing, setTranscribing] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const recorderRef = useRef<MediaRecorder | null>(null)
  const chunksRef = useRef<Blob[]>([])

  const start = useCallback(async (): Promise<void> => {
    setError(null)
    try {
      const stream = await navigator.mediaDevices.getUserMedia({ audio: true })
      const mime = MediaRecorder.isTypeSupported('audio/webm;codecs=opus')
        ? 'audio/webm;codecs=opus'
        : 'audio/webm'
      const recorder = new MediaRecorder(stream, { mimeType: mime })
      chunksRef.current = []
      recorder.ondataavailable = (e) => {
        if (e.data.size > 0) chunksRef.current.push(e.data)
      }
      recorder.start(500)
      recorderRef.current = recorder
      setRecording(true)
    } catch (e) {
      setError('无法访问麦克风：' + (e instanceof Error ? e.message : String(e)))
    }
  }, [])

  /** 结束录音并转写。返回文本（失败返回 null，错误在 error 状态） */
  const stop = useCallback(async (): Promise<string | null> => {
    const recorder = recorderRef.current
    if (!recorder || recorder.state === 'inactive') {
      setRecording(false)
      return null
    }
    const blob = await new Promise<Blob>((resolve) => {
      recorder.onstop = () => {
        recorder.stream.getTracks().forEach((t) => t.stop())
        resolve(new Blob(chunksRef.current, { type: recorder.mimeType || 'audio/webm' }))
      }
      recorder.stop()
    })
    recorderRef.current = null
    setRecording(false)

    if (blob.size === 0) {
      setError('没有录到音频')
      return null
    }

    setTranscribing(true)
    try {
      const wav = await blobToWav16k(blob)
      // 不指定 language：两端 auto 检测（中英混合无惩罚；强制 zh 会让
      // 云端把英文术语音译成汉字）
      const text = await transcribeAudio(wav)
      if (!text) {
        setError('转写结果为空')
        return null
      }
      return text
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
      return null
    } finally {
      setTranscribing(false)
    }
  }, [])

  return { recording, transcribing, error, start, stop }
}
