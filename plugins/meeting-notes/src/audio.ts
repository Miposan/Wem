/**
 * audio — 插件侧音频工具（解码、切段、转写）
 *
 * 转写走 daemon 的 audio.transcribe（provider 体系：云端 API / 本地模型
 * 由全局配置决定，插件零感知）。音频通路：存储是 webm（体积小），
 * 转写前在客户端解码成 16k mono PCM，按 RPC 大小上限切段、逐段包
 * WAV 头转写后拼接——长会议不因单帧限制失败。
 *
 * 独立实现，不 import 宿主的 useVoiceInput：那边依赖宿主 wsClient
 * 单例，打进插件会多开一条 WS 连接；插件通信必须走 ctx.rpc。
 */
import type { PluginContext } from './context'

/** 单段 PCM 采样数上限：约 12 分钟（16k mono PCM16 ≈ 23MB < daemon 25MB 限制） */
const SEGMENT_SAMPLES = 16000 * 60 * 12

// ─── WAV 编码（16k mono PCM16）─────────────────────────────────

/** PCM Float32 → 完整 WAV 字节 */
function pcmToWav(samples: Float32Array): Uint8Array {
  const bytes = new Uint8Array(44 + samples.length * 2)
  const view = new DataView(bytes.buffer)
  writeAscii(view, 0, 'RIFF')
  view.setUint32(4, 36 + samples.length * 2, true)
  writeAscii(view, 8, 'WAVE')
  writeAscii(view, 12, 'fmt ')
  view.setUint32(16, 16, true)
  view.setUint16(20, 1, true) // PCM
  view.setUint16(22, 1, true) // mono
  view.setUint32(24, 16000, true)
  view.setUint32(28, 32000, true)
  view.setUint16(32, 2, true)
  view.setUint16(34, 16, true)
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

/** Blob → 16k mono PCM（解码 + OfflineAudioContext 重采样降混） */
async function blobToPcm16k(blob: Blob): Promise<Float32Array> {
  const arrayBuffer = await blob.arrayBuffer()
  const ctx = new AudioContext()
  try {
    const decoded = await ctx.decodeAudioData(arrayBuffer)
    const length = Math.max(1, Math.ceil(decoded.duration * 16000))
    const offline = new OfflineAudioContext(1, length, 16000)
    const src = offline.createBufferSource()
    src.buffer = decoded
    src.connect(offline.destination)
    src.start()
    const rendered = await offline.startRendering()
    return rendered.getChannelData(0).slice()
  } finally {
    void ctx.close()
  }
}

// ─── 转写（分段 + 逐段 RPC + 拼接）─────────────────────────────

function bytesToBase64(bytes: Uint8Array): string {
  let binary = ''
  const CHUNK = 0x8000
  for (let i = 0; i < bytes.length; i += CHUNK) {
    binary += String.fromCharCode(...bytes.subarray(i, i + CHUNK))
  }
  return btoa(binary)
}

async function transcribeSegment(ctx: PluginContext, wav: Uint8Array): Promise<string> {
  // speaker 分段（说话人分离接口位，恒 0）暂拼平为整段文本
  const r = await ctx.rpc.call<{ segments: Array<{ speaker: number; text: string }> }>(
    'audio.transcribe',
    { audio_b64: bytesToBase64(wav) },
  )
  return (r.segments ?? []).map((s) => s.text).join('')
}

/** 整段音频转写：解码 → 分段 → 逐段转写 → 拼接（段落间补换行）。 */
export async function transcribeMeeting(ctx: PluginContext, blob: Blob): Promise<string> {
  const pcm = await blobToPcm16k(blob)
  if (pcm.length === 0) throw new Error('音频内容为空')

  const texts: string[] = []
  for (let off = 0; off < pcm.length; off += SEGMENT_SAMPLES) {
    const seg = pcm.subarray(off, Math.min(off + SEGMENT_SAMPLES, pcm.length))
    texts.push(await transcribeSegment(ctx, pcmToWav(seg)))
  }
  return texts.filter(Boolean).join('\n')
}
