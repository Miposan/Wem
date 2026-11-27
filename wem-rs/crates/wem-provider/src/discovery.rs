//! 模型发现 — 调 provider 的「模型列表」接口拉取可用模型（GET /models）
//!
//! 配置界面的「从服务商拉取」背后是一次这个调用；拉取成功同时说明地址和
//! key 都配对了（兼作连接测试），失败把人话错误带回表单。
//! 三种协议的模型列表端点形状一致：OpenAI 兼容与 Anthropic 都是
//! GET {base_url}/models 返回 {"data":[{"id":...}]}，认证头各自跟随消息端点
//! （Chat/Responses 用 Bearer，Anthropic 用 x-api-key + version）。

use std::time::Duration;

use wem_protocol::agent::provider::{ProviderInfo, WireApi};

/// 模型列表端点：{base_url}/models（与各协议消息端点同一路径工作空间，
/// base_url 写到 /v1 就是 /v1/models）
fn models_url(base_url: &str) -> String {
    format!("{}/models", base_url.trim_end_matches('/'))
}

/// Anthropic 协议的模型列表候选端点（依次尝试，取第一个 2xx）。
/// Anthropic 兼容端点的 base_url 有两种写法：
/// - 带 /v1（官方形态 https://api.anthropic.com/v1）→ {base}/models
/// - 不带 /v1（deepseek/智谱兼容形态 https://.../anthropic）→ {base}/v1/models
///   （消息端点 {base}/v1/messages 两种写法都通，但智谱的模型列表端点
///   只认带 v1 的——不带 v1 返回 {"code":500,"msg":"404"} 空壳）
fn anthropic_models_candidates(base_url: &str) -> Vec<String> {
    let base = base_url.trim_end_matches('/');
    if base.ends_with("/v1") {
        vec![format!("{base}/models")]
    } else {
        vec![format!("{base}/models"), format!("{base}/v1/models")]
    }
}

/// 非 2xx 响应的人话错误。401/403 说明 key 配错了（不会自己好），补一句
/// 怎么修（与 types.rs 的 api_error 同一口径）
fn status_error(status: u16, body: &str) -> String {
    let detail: String = body.chars().take(300).collect();
    let msg = format!("API error (status {status}): {detail}");
    if status == 401 || status == 403 {
        format!("{msg}（认证失败：检查 API key 是否设置且有效）")
    } else {
        msg
    }
}

/// 拉取 provider 的可用模型列表，返回排序去重后的模型 id。
pub async fn fetch_model_list(info: &ProviderInfo) -> Result<Vec<String>, String> {
    if info.base_url.trim().is_empty() {
        return Err("接口地址（base_url）为空，先在表单里填好".into());
    }
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("HTTP 客户端构造失败: {e}"))?;
    // 自定义 header 先垫底（含 Authorization = 用户接管鉴权，不再自动加 Bearer）
    let headers = info.headers_hashmap();
    let has_authorization_header = headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("authorization"));
    let api_key = info.api_key().unwrap_or_default();

    // Anthropic 协议可能有两个候选端点（带/不带 /v1），逐个尝试；
    // Chat/Responses 单端点
    let candidates: Vec<String> = match info.wire {
        WireApi::AnthropicMessages => anthropic_models_candidates(&info.base_url),
        _ => vec![models_url(&info.base_url)],
    };
    let mut last_err: Option<String> = None;
    let mut body: Option<serde_json::Value> = None;
    for url in &candidates {
        let mut req = http.get(url);
        for (k, v) in &headers {
            req = req.header(k, v);
        }
        match info.wire {
            WireApi::AnthropicMessages => {
                // Anthropic 消息端点的鉴权头组合，列表端点同款
                req = req
                    .header("x-api-key", &api_key)
                    .header("anthropic-version", "2023-06-01");
            }
            WireApi::Chat | WireApi::Responses => {
                if !api_key.is_empty() && !has_authorization_header {
                    req = req.header("Authorization", format!("Bearer {api_key}"));
                }
            }
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("连接失败: {e}（请求 {url}；检查接口地址和网络）"))?;
        let status = resp.status();
        if !status.is_success() {
            let body_text = resp.text().await.unwrap_or_default();
            last_err = Some(format!(
                "{}（请求 {url} 返回 {status}）",
                status_error(status.as_u16(), &body_text)
            ));
            continue;
        }
        let parsed: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("响应不是合法 JSON: {e}"))?;
        // 部分平台把 404 包在 200 响应体里（智谱 anthropic 端点返回
        // {"code":500,"msg":"404"}，HTTP 层是 200）——data 为空说明端点
        // 不对，继续试下一个候选；全部候选都空才报错
        let has_data = parsed
            .get("data")
            .and_then(|d| d.as_array())
            .map(|arr| !arr.is_empty())
            .unwrap_or(false);
        if has_data {
            body = Some(parsed);
            break;
        }
        last_err = Some(format!(
            "接口通了但没返回任何模型（data 数组为空，请求 {url}）"
        ));
    }
    let body = body.ok_or_else(|| last_err.unwrap_or_else(|| "所有候选端点均失败".into()))?;

    let mut ids: Vec<String> = body
        .get("data")
        .and_then(|d| d.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m.get("id").and_then(|i| i.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        return Err("接口通了但没返回任何模型（data 数组为空）".into());
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_url_trims_trailing_slash() {
        assert_eq!(
            models_url("https://api.deepseek.com"),
            "https://api.deepseek.com/models"
        );
        assert_eq!(
            models_url("https://api.openai.com/v1/"),
            "https://api.openai.com/v1/models"
        );
    }

    #[test]
    fn status_error_adds_hint_on_auth_failure() {
        let plain = status_error(500, "oops");
        assert!(!plain.contains("认证失败"));
        let auth = status_error(401, "Authentication Fails");
        assert!(auth.contains("认证失败"));
    }

    #[test]
    fn anthropic_candidates_cover_v1_and_plain() {
        // base_url 带 /v1（官方形态）→ 单候选 {base}/models
        assert_eq!(
            anthropic_models_candidates("https://api.anthropic.com/v1"),
            vec!["https://api.anthropic.com/v1/models"]
        );
        // base_url 不带 /v1（deepseek/智谱兼容形态）→ 两个候选，v1 版本兜底
        assert_eq!(
            anthropic_models_candidates("https://open.bigmodel.cn/api/anthropic"),
            vec![
                "https://open.bigmodel.cn/api/anthropic/models",
                "https://open.bigmodel.cn/api/anthropic/v1/models"
            ]
        );
        // 尾斜杠不影响
        assert_eq!(
            anthropic_models_candidates("https://api.deepseek.com/anthropic/"),
            vec![
                "https://api.deepseek.com/anthropic/models",
                "https://api.deepseek.com/anthropic/v1/models"
            ]
        );
    }

    /// 模拟智谱行为：不带 /v1 的端点返回「200 壳 404」（data 空），
    /// 带 /v1 的端点返回真实模型。验证 fetch 能兜底到 /v1。
    #[tokio::test]
    async fn fetch_falls_back_to_v1_when_plain_returns_empty_shell() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}/api/anthropic");

        // mock 服务器：/api/anthropic/models → 200 壳（data 空）；
        // /api/anthropic/v1/models → 真实列表
        let server = tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 1024];
                let _ = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf);
                let path = req.split_whitespace().nth(1).unwrap_or("");
                let body = if path.ends_with("/v1/models") {
                    r#"{"data":[{"id":"glm-4.6"},{"id":"glm-5.2"}]}"#
                } else {
                    r#"{"code":500,"msg":"404 NOT_FOUND","success":false}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let mut info = wem_protocol::agent::provider::ProviderInfo::blank("glm");
        info.base_url = base;
        info.wire = WireApi::AnthropicMessages;
        info.api_key = Some("test-key".into());
        let models = fetch_model_list(&info).await.unwrap();
        assert_eq!(models, vec!["glm-4.6", "glm-5.2"]);

        server.abort();
    }
}
