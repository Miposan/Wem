//! Local wire — 本地转写（SenseVoice + silero VAD，sherpa-onnx 运行时）
//!
//! 模型手动放置（第一版约定，自动下载等分发阶段）：
//!   ~/.wem/models/asr/<provider.model>/model.int8.onnx   （SenseVoice int8）
//!   ~/.wem/models/asr/<provider.model>/tokens.txt
//!   ~/.wem/models/asr/vad/silero_vad.onnx                 （VAD，固定路径）
//! 下载源：ModelScope/HuggingFace 的 sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17
//! 与 silero_vad 发布包。
//!
//! Recognizer 全局懒加载常驻（加载约秒级）；VAD 实例每次转写新建（模型
//! 小、有分段状态）。推理在 spawn_blocking 跑，绝不堵 async runtime。

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use sherpa_onnx::{
    OfflineRecognizer, OfflineRecognizerConfig, OfflineSenseVoiceModelConfig, SileroVadModelConfig,
    VadModelConfig, VoiceActivityDetector,
};

use wem_protocol::settings::AudioProvider;

/// silero VAD 滑窗采样数（sherpa 约定：16k 采样率下 512）
const VAD_WINDOW: usize = 512;

// ─── 模型路径 ──────────────────────────────────────────────────

fn models_root() -> PathBuf {
    wem_layout::data_root().join("models").join("asr")
}

/// 按约定解析模型文件三件套；任一缺失返回带放置说明的错误
fn resolve_model_files(provider: &AudioProvider) -> Result<(PathBuf, PathBuf, PathBuf), String> {
    let dir = models_root().join(&provider.model);
    let model = dir.join("model.int8.onnx");
    let tokens = dir.join("tokens.txt");
    let vad = models_root().join("vad").join("silero_vad.onnx");
    let missing: Vec<String> = [(&model, "模型"), (&tokens, "词表"), (&vad, "VAD 模型")]
        .iter()
        .filter(|(p, _)| !p.exists())
        .map(|(p, what)| format!("{what}: {}", p.display()))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "本地语音模型未就绪（{}）。放置约定：~/.wem/models/asr/{}/model.int8.onnx 与 tokens.txt，\
             以及 ~/.wem/models/asr/vad/silero_vad.onnx。\
             模型包：sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17（ModelScope 可下）",
            missing.join("、"),
            provider.model,
        ));
    }
    Ok((model, tokens, vad))
}

// ─── Recognizer 单例（按模型路径缓存，路径变了重建）────────────

struct RecognizerCache {
    key: (PathBuf, PathBuf),
    recognizer: Arc<Mutex<OfflineRecognizer>>,
}

static RECOGNIZER: OnceLock<Mutex<Option<RecognizerCache>>> = OnceLock::new();

fn get_recognizer(
    model: PathBuf,
    tokens: PathBuf,
) -> Result<Arc<Mutex<OfflineRecognizer>>, String> {
    let cache = RECOGNIZER.get_or_init(|| Mutex::new(None));
    let mut slot = cache.lock().expect("recognizer 缓存锁中毒");
    if let Some(c) = slot.as_ref()
        && c.key == (model.clone(), tokens.clone())
    {
        return Ok(c.recognizer.clone());
    }
    let mut config = OfflineRecognizerConfig::default();
    config.model_config.sense_voice = OfflineSenseVoiceModelConfig {
        model: Some(model.display().to_string()),
        // 语种钉死 zh：auto 对语气词/短音节（喂、嗯呢）的判别特征弱，
        // 会漂到日语（まして/うね）；中文用户场景固定 zh，中英混合词仍可出
        language: Some("zh".to_string()),
        use_itn: true,
    };
    config.model_config.tokens = Some(tokens.display().to_string());
    config.model_config.num_threads = 2;
    let recognizer = OfflineRecognizer::create(&config)
        .ok_or_else(|| "本地模型加载失败（模型文件损坏或路径错误）".to_string())?;
    let arc = Arc::new(Mutex::new(recognizer));
    *slot = Some(RecognizerCache {
        key: (model, tokens),
        recognizer: arc.clone(),
    });
    Ok(arc)
}

// ─── WAV 解析（PCM16 → f32 采样）───────────────────────────────

/// 解析 RIFF/WAVE（PCM16）。本通路音频由客户端 WebAudio 自产（标准 44
/// 字节头），按 RIFF chunk 规范遍历以兼容偶发的扩展头。
fn parse_wav_pcm16(bytes: &[u8]) -> Result<Vec<f32>, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("音频不是 WAV 格式".to_string());
    }
    let mut pos = 12;
    let mut channels = 0u16;
    let mut bits = 0u16;
    let mut data: Option<&[u8]> = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let body = pos + 8;
        if body + size > bytes.len() {
            break;
        }
        match id {
            b"fmt " => {
                channels = u16::from_le_bytes([bytes[body + 2], bytes[body + 3]]);
                bits = u16::from_le_bytes([bytes[body + 14], bytes[body + 15]]);
            }
            b"data" => data = Some(&bytes[body..body + size]),
            _ => {}
        }
        pos = body + size + (size & 1); // chunk 按 2 字节对齐
    }
    let data = data.ok_or("WAV 缺 data 块")?;
    if bits != 16 {
        return Err(format!("仅支持 16bit PCM WAV（收到 {bits}bit）"));
    }
    let ch = channels.max(1) as usize;
    // PCM16 帧读取；多声道取平均（本通路是 mono，此分支仅防御）
    let mut out = Vec::with_capacity(data.len() / 2 / ch);
    let mut i = 0;
    while i + ch * 2 <= data.len() {
        let mut sum = 0f32;
        for c in 0..ch {
            let s = i16::from_le_bytes([data[i + c * 2], data[i + c * 2 + 1]]);
            sum += s as f32 / 32768.0;
        }
        out.push(sum / ch as f32);
        i += ch * 2;
    }
    Ok(out)
}

// ─── 转写管线 ──────────────────────────────────────────────────

/// 本地转写：WAV 字节 → VAD 分段 → 逐段 SenseVoice → 分段结果。
/// 段粒度即 VAD 语音段——说话人分离（每段声纹聚类）的天然挂点。
/// 语言钉死 zh（见 recognizer 配置），中英混合词可出
pub(crate) async fn transcribe(
    provider: &AudioProvider,
    wav: &[u8],
) -> Result<Vec<wem_protocol::wire::agent::audio::TranscribeSegment>, String> {
    let (model, tokens, vad_path) = resolve_model_files(provider)?;
    let wav_owned = wav.to_vec();

    // 模型加载（首次秒级）、WAV 解析（长音频几百毫秒）、VAD 切段、解码
    // 全部在阻塞线程——async 部分只剩文件存在性检查
    tokio::task::spawn_blocking(
        move || -> Result<Vec<wem_protocol::wire::agent::audio::TranscribeSegment>, String> {
            let recognizer = get_recognizer(model, tokens)?;
            let samples = parse_wav_pcm16(&wav_owned)?;
            if samples.is_empty() {
                return Err("音频内容为空".to_string());
            }

            // VAD 实例每次新建（模型小、带分段状态）。
            // max_speech 20s：SenseVoice 30s 能力内，长句不拦腰切断；
            // min_silence 0.5s：换气不切段，静音才切（0.25 过敏）
            let silero = SileroVadModelConfig {
                model: Some(vad_path.display().to_string()),
                min_silence_duration: 0.5,
                max_speech_duration: 20.0,
                ..Default::default()
            };
            let vad_config = VadModelConfig {
                silero_vad: silero,
                ten_vad: Default::default(),
                sample_rate: 16000,
                num_threads: 1,
                provider: Some("cpu".to_string()),
                debug: false,
            };
            let vad = VoiceActivityDetector::create(&vad_config, 30.0)
                .ok_or_else(|| "VAD 模型加载失败".to_string())?;

            // 切段：滑窗喂入，语音段随出随收
            let mut segments: Vec<Vec<f32>> = Vec::new();
            for chunk in samples.chunks(VAD_WINDOW) {
                vad.accept_waveform(chunk);
                while let Some(seg) = vad.front() {
                    segments.push(seg.samples().to_vec());
                    vad.pop();
                }
            }
            vad.flush();
            while let Some(seg) = vad.front() {
                segments.push(seg.samples().to_vec());
                vad.pop();
            }

            // 解码：recognizer 串行（C API 线程安全未知，单用户转写不并发）
            let recognizer = recognizer.lock().expect("recognizer 锁中毒");
            let mut out = Vec::with_capacity(segments.len());
            for seg in &segments {
                let stream = recognizer.create_stream();
                stream.accept_waveform(16000, seg);
                recognizer.decode(&stream);
                if let Some(result) = stream.get_result() {
                    let t = result.text.trim();
                    if !t.is_empty() {
                        out.push(wem_protocol::wire::agent::audio::TranscribeSegment {
                            speaker: 0,
                            text: t.to_string(),
                        });
                    }
                }
            }
            Ok(out)
        },
    )
    .await
    .map_err(|e| format!("本地转写任务失败: {e}"))?
}

// ─── 状态查询 ──────────────────────────────────────────────────

fn local_provider(model_name: &str) -> AudioProvider {
    AudioProvider {
        id: String::new(),
        name: None,
        wire: wem_protocol::settings::AudioBackend::Local,
        base_url: String::new(),
        api_key: None,
        env_key: None,
        model: model_name.to_string(),
    }
}

/// 本地模型是否就绪（不加载，只查文件）
pub(super) fn is_model_ready(model_name: &str) -> bool {
    resolve_model_files(&local_provider(model_name)).is_ok()
}

// ─── 测试 ──────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 解析标准_44_头_pcm16_wav() {
        // 44 头 + 4 采样（0, 最大正, 最小负, 0）
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + 8u32).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
        bytes.extend_from_slice(&16000u32.to_le_bytes());
        bytes.extend_from_slice(&32000u32.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&8u32.to_le_bytes());
        for s in [0i16, i16::MAX, i16::MIN, 0] {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        let samples = parse_wav_pcm16(&bytes).unwrap();
        assert_eq!(samples.len(), 4);
        assert!((samples[1] - 1.0).abs() < 1e-3);
        assert!((samples[2] + 1.0).abs() < 1e-3);
    }

    #[test]
    fn 非_wav_输入报错() {
        assert!(parse_wav_pcm16(b"not a wav").is_err());
    }

    /// 端到端：真实中文语音（Windows TTS 生成 16k mono wav）→ VAD → SenseVoice。
    /// 需要本地模型就位，默认忽略：cargo test -p wem-agent --lib -- --ignored audio
    #[tokio::test]
    #[ignore = "需要本地模型（~/.wem/models/asr/sense-voice + vad）"]
    async fn 本地转写_真实语音端到端() {
        let wav = std::fs::read("../../target/test-zh.wav")
            .expect("先跑 PowerShell TTS 生成 target/test-zh.wav");
        let provider = AudioProvider {
            id: "local".into(),
            name: None,
            wire: wem_protocol::settings::AudioBackend::Local,
            base_url: String::new(),
            api_key: None,
            env_key: None,
            model: "sense-voice".into(),
        };
        let segments = transcribe(&provider, &wav).await.expect("本地转写失败");
        let text = segments
            .iter()
            .map(|s| s.text.as_str())
            .collect::<Vec<_>>()
            .join("");
        println!("转写结果: {text}");
        assert!(!text.trim().is_empty(), "转写出了空文本");
        assert!(
            text.contains("会议") || text.contains("语音") || text.contains("讨论"),
            "内容不对: {text}"
        );
        assert!(
            segments.iter().all(|s| s.speaker == 0),
            "未启用分离时 speaker 恒 0"
        );
    }
}
