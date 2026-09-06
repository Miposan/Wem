/**
 * audio API — 语音识别（ASR）封装
 *
 * 读 audio.config.* RPC（与 agent.config.* 同一表单语义：api_key 打码
 * 外泄、写回打码值由 daemon 还原）。transcribe 收 16k mono WAV
 * （客户端 WebAudio 解码后的形态，daemon 零解码器依赖）。
 */
import { wsClient } from './ws'

// ─── 配置（wem.json 的 audio 段）───────────────────────────────

export interface AudioProviderConfig {
  id: string
  name?: string
  wire: 'openai' | 'local'
  base_url: string
  api_key?: string | null
  env_key?: string | null
  model: string
}

export interface AudioSettingsForm {
  default?: string | null
  providers: AudioProviderConfig[]
}

export async function readAudioSettings(): Promise<AudioSettingsForm> {
  const r = await wsClient.rpc<{ audio: Partial<AudioSettingsForm> | null }>('audio.config.read', {})
  // 归一化：wem.json 不存在或缺 audio 段时服务端返回 {}，直接用会拿到
  // undefined 的 providers（渲染 map 崩）
  const audio = r.audio ?? {}
  return {
    default: audio.default ?? null,
    providers: (Array.isArray(audio.providers) ? audio.providers : []).map((p) => ({
      ...p,
      wire: p.wire ?? 'openai',
      base_url: p.base_url ?? '',
      model: p.model ?? '',
    })),
  }
}

export async function writeAudioSettings(form: AudioSettingsForm): Promise<void> {
  await wsClient.rpc('audio.config.write', { audio: form })
}

// ─── 状态 ─────────────────────────────────────────────────────

export interface AudioStatus {
  /** 当前生效后端（null = 未配置任何 provider） */
  active: { id: string; wire: 'openai' | 'local' } | null
  /** 本地模型文件是否就绪（只查文件不加载） */
  local_ready: boolean
  /** 本地模型目录名 */
  local_model: string
}

export async function getAudioStatus(): Promise<AudioStatus> {
  return wsClient.rpc<AudioStatus>('audio.status', {})
}

// ─── 转写 ─────────────────────────────────────────────────────

/** transcribe 响应的分段（speaker 为说话人分离接口位，启用前恒 0） */
export interface TranscribeSegment {
  speaker: number
  text: string
}

/** 转写：返回分段（调用方按需拼接；会议等场景可按说话人渲染） */
export async function transcribeAudio(wav: Uint8Array): Promise<TranscribeSegment[]> {
  const r = await wsClient.rpc<{ segments: TranscribeSegment[] }>('audio.transcribe', {
    audio_b64: bytesToBase64(wav),
  })
  return r.segments ?? []
}

/** Uint8Array → base64（分块编码，避免大数组展开爆栈） */
export function bytesToBase64(bytes: Uint8Array): string {
  let binary = ''
  const CHUNK = 0x8000
  for (let i = 0; i < bytes.length; i += CHUNK) {
    binary += String.fromCharCode(...bytes.subarray(i, i + CHUNK))
  }
  return btoa(binary)
}
