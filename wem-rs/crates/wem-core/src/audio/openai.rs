//! OpenAI 兼容 wire — /audio/transcriptions 调用
//!
//! Groq、SiliconFlow（SenseVoice 托管）等厂商都兼容此形态，
//! 以 OpenAI transcriptions 为校准基准（与 LLM 以 deepseek 为基准同理）。

use serde::Deserialize;
use wem_protocol::audio::AudioProvider;

#[derive(Deserialize)]
struct TranscriptionsResponse {
    text: String,
}

/// 调 OpenAI 兼容的 transcriptions 接口，返回转写文本。
/// 错误带状态码和响应体片段（客户端提示用）
pub async fn transcribe(
    provider: &AudioProvider,
    key: &str,
    audio: &[u8],
    mime: &str,
    language: Option<&str>,
) -> Result<String, String> {
    let file_part = reqwest::multipart::Part::bytes(audio.to_vec())
        .file_name("audio.wav")
        .mime_str(mime)
        .map_err(|e| format!("MIME 类型非法: {e}"))?;

    let mut form = reqwest::multipart::Form::new()
        .part("file", file_part)
        .text("model", provider.model.clone());
    if let Some(lang) = language {
        form = form.text("language", lang.to_string());
    }

    let base = provider.base_url.trim_end_matches('/');
    let url = format!("{base}/audio/transcriptions");
    let res = reqwest::Client::new()
        .post(&url)
        .bearer_auth(key)
        .timeout(std::time::Duration::from_secs(300))
        .multipart(form)
        .send()
        .await
        .map_err(|e| format!("ASR 请求失败: {e}"))?;

    let status = res.status();
    if !status.is_success() {
        let body = res.text().await.unwrap_or_default();
        let snippet: String = body.chars().take(300).collect();
        return Err(format!("ASR 服务返回 {status}: {snippet}"));
    }

    let parsed: TranscriptionsResponse = res
        .json()
        .await
        .map_err(|e| format!("ASR 响应解析失败: {e}"))?;
    Ok(parsed.text)
}

// ─── 测试 ──────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_拼接去掉尾部斜杠() {
        let p = AudioProvider {
            id: "t".into(),
            name: None,
            wire: wem_protocol::audio::AudioWire::Openai,
            base_url: "https://api.example.com/v1/".into(),
            api_key: None,
            env_key: None,
            model: "whisper-1".into(),
        };
        let base = p.base_url.trim_end_matches('/');
        assert_eq!(format!("{base}/audio/transcriptions"), "https://api.example.com/v1/audio/transcriptions");
    }
}
