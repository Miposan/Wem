//! 语音识别的 provider 配置（内核要用的那一份）：后端形态、单个 provider、audio 段。
//!
//! 配置文件里写下的那一份在 wem-protocol 的 settings/audio（前端照它渲染
//! 表单），daemon 读文件后转成这里的一份。本地小模型为出厂默认兜底（离线免费，
//! wire: local），云端 API 为可选增强（wire: openai，OpenAI 兼容 transcriptions）。

/// ASR 运行方式。local（本地推理）是专项工程，当前只实现 openai
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioBackend {
    /// OpenAI 兼容 /audio/transcriptions（Groq、SiliconFlow 等）
    Openai,
    /// 本地推理（sherpa-onnx / 语音大模型运行时，ASR 本地专项实施）
    Local,
}

/// 单个 ASR provider 配置。与 LLM 的 ProviderInfo 平级但字段独立
/// （ASR 没有模型列表/思考参数，多了 wire 的 local 形态）
#[derive(Debug, Clone)]
pub struct AudioProvider {
    /// provider id（切换与 audio.default 引用）
    pub id: String,
    pub wire: AudioBackend,
    /// API base URL（wire: openai 用；local 忽略）
    pub base_url: String,
    /// 明文 API key（优先级高于 env_key，个人本地用方便）
    pub api_key: Option<String>,
    /// API key 的环境变量名（敏感信息不进配置）
    pub env_key: Option<String>,
    /// 模型名（如 whisper-1；SenseVoice 等，也是本地模型目录名）
    pub model: String,
}

/// audio 段：当前默认 provider 与全部候选
#[derive(Debug, Clone, Default)]
pub struct AudioConfig {
    /// 当前默认 provider id（缺省取第一个）
    pub default: Option<String>,
    pub providers: Vec<AudioProvider>,
}

impl AudioConfig {
    /// 当前生效的 provider：default 指定的 id 优先；未指定（或失效）时
    /// 本地 provider 兜底——本地小模型是出厂默认，API 是可选增强
    pub fn active(&self) -> Option<&AudioProvider> {
        if let Some(id) = &self.default
            && let Some(p) = self.providers.iter().find(|p| &p.id == id)
        {
            return Some(p);
        }
        self.providers
            .iter()
            .find(|p| p.wire == AudioBackend::Local)
            .or_else(|| self.providers.first())
    }

    /// 本地模型目录名：配置里 local provider 的 model，缺省约定 sense-voice
    pub fn local_model_name(&self) -> &str {
        self.providers
            .iter()
            .find(|p| p.wire == AudioBackend::Local)
            .map(|p| p.model.as_str())
            .filter(|m| !m.is_empty())
            .unwrap_or("sense-voice")
    }
}
