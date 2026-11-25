//! web_http — 网络工具共用的 HTTP 客户端与 URL 安全校验。
//!
//! 只放行 http/https，且目标不能是私网/环回/链路本地地址：模型可能被页面内容
//! 诱导抓取内网端点（云元数据、本机服务）。域名解析到私网不在本层防护范围。

pub(crate) const REQUEST_TIMEOUT_SECS: u64 = 30;

pub(crate) fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(REQUEST_TIMEOUT_SECS))
        // 重定向目标同样过私网检查——公网 URL 302 到内网是绕过首查的常规路径
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if is_blocked_host(attempt.url().host_str().unwrap_or("")) {
                return attempt.error("redirect to private/loopback address blocked");
            }
            attempt.follow()
        }))
        .build()
        .map_err(|e| format!("HTTP client build failed: {e}"))
}

/// URL 安全校验：仅放行 http/https，且目标不能是私网/环回/链路本地地址。
/// web_fetch 按只读工具放行（无逐次审批），而模型可能被页面内容诱导抓取
/// 内网端点（云元数据、本机服务）——这是字面地址层面的 SSRF 硬拦截；
/// 域名解析到私网（DNS rebinding）不在本层防护范围。
pub(crate) fn validate_url(raw: &str) -> Result<url::Url, String> {
    let url = url::Url::parse(raw.trim()).map_err(|e| format!("Invalid URL ({e}): {raw}"))?;
    match url.scheme() {
        "http" | "https" => {}
        other => return Err(format!("URL scheme must be http/https, got: {other}")),
    }
    if is_blocked_host(url.host_str().unwrap_or("")) {
        return Err(format!(
            "Blocked: {raw} targets a private/loopback/link-local address"
        ));
    }
    Ok(url)
}

/// 目标主机是否被拦截（localhost 或字面私网 IP；普通域名放行）
pub(crate) fn is_blocked_host(host: &str) -> bool {
    // host_str 对 IPv6 字面量带方括号（[::1]），parse 前剥掉
    let h = host.trim_matches(['.', '[', ']']).to_ascii_lowercase();
    if h.is_empty() || h == "localhost" {
        return true;
    }
    h.parse::<std::net::IpAddr>()
        .map(is_private_ip)
        .unwrap_or(false)
}

/// 私网/环回/链路本地/未指定地址（云元数据 169.254.169.254 在链路本地段内）
pub(crate) fn is_private_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified()
        }
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
        }
    }
}

/// 字符级截断（UTF-8 边界安全；截断时追加标记）
pub(crate) fn clip_with_marker(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push_str("\n[truncated]");
    out
}
