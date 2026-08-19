//! 模型发现 — 调 provider 的「模型列表」接口拉取可用模型（GET /models）
//!
//! 配置界面的「从服务商拉取」背后是一次这个调用；拉取成功同时说明地址和
//! key 都配对了（兼作连接测试），失败把人话错误带回表单。
//! 三种协议的模型列表端点形状一致：OpenAI 兼容与 Anthropic 都是
//! GET {base_url}/models 返回 {"data":[{"id":...}]}，认证头各自跟随消息端点
//! （Chat/Responses 用 Bearer，Anthropic 用 x-api-key + version）。

use std::time::Duration;

use wem_protocol::provider::{ProviderInfo, WireApi};

/// 模型列表端点：{base_url}/models（与各协议消息端点同一路径空间，
/// base_url 写到 /v1 就是 /v1/models）
fn models_url(base_url: &str) -> String {
    format!("{}/models", base_url.trim_end_matches('/'))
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
    let mut req = http.get(models_url(&info.base_url));
    // 自定义 header 先垫底（含 Authorization = 用户接管鉴权，不再自动加 Bearer）
    let headers = info.headers_hashmap();
    let has_custom_auth = headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("authorization"));
    for (k, v) in &headers {
        req = req.header(k, v);
    }
    let api_key = info.api_key().unwrap_or_default();
    match info.wire {
        WireApi::AnthropicMessages => {
            // Anthropic 消息端点的鉴权头组合，列表端点同款
            req = req
                .header("x-api-key", &api_key)
                .header("anthropic-version", "2023-06-01");
        }
        WireApi::Chat | WireApi::Responses => {
            if !api_key.is_empty() && !has_custom_auth {
                req = req.header("Authorization", format!("Bearer {api_key}"));
            }
        }
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("连接失败: {e}（检查接口地址和网络）"))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(status_error(status.as_u16(), &body));
    }
    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("响应不是合法 JSON: {e}"))?;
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
        assert_eq!(models_url("https://api.deepseek.com"), "https://api.deepseek.com/models");
        assert_eq!(models_url("https://api.openai.com/v1/"), "https://api.openai.com/v1/models");
    }

    #[test]
    fn status_error_adds_hint_on_auth_failure() {
        let plain = status_error(500, "oops");
        assert!(!plain.contains("认证失败"));
        let auth = status_error(401, "Authentication Fails");
        assert!(auth.contains("认证失败"));
    }
}
