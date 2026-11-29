//! wem.json 里取值的合法性，与「这个值是不是打码值」——都在落盘之前判定
//!
//! 为什么在这里而不在接口层：规则属于写文件的那一端。非法输入必须在这个进程里
//! 被拦下（写进文件后连接时才炸，用户只看得到「连不上」），而形状本身（哪些字段
//! 可以写）才是两端共享的，在 wem_protocol::settings。

use wem_protocol::settings::{MASKED_KEY_PREFIX, McpServerConfig};

/// 每条规则挡什么写在它的报错文案里，用户看得见的那一份才是唯一的一份。
pub(crate) fn validate_mcp_servers(servers: &[McpServerConfig]) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for server in servers {
        let name = server.name.trim();
        if name.is_empty() {
            return Err("MCP server 的名字不能为空".to_string());
        }
        if server.name.contains("__") {
            return Err(format!(
                "MCP server 名字不能含 __（工具名按 mcp__{{server}}__{{tool}} 拼）: {}",
                server.name
            ));
        }
        if server.name.contains(':') {
            return Err(format!(
                "MCP server 名字不能含 :（来源标识按 mcp:{{server}} 拼，冒号会让失败原因挂到别人的键上）: {}",
                server.name
            ));
        }
        if !seen.insert(name) {
            return Err(format!("MCP server 重名: {name}"));
        }
        match &server.url {
            Some(url) if !is_http_url(url) => {
                return Err(format!(
                    "MCP server '{name}' 的 url 必须是 http:// 或 https:// 地址: {url}"
                ));
            }
            None if server.command.trim().is_empty() => {
                return Err(format!(
                    "MCP server '{name}' 既没有 url（HTTP 形态）也没有 command（stdio 形态）"
                ));
            }
            _ => {}
        }
        for key in server.headers.keys() {
            if !is_token_name(key) {
                return Err(format!(
                    "MCP server '{name}' 的 headers 键不是合法头名: {key}"
                ));
            }
        }
        for key in server.env.keys() {
            if !is_token_name(key) {
                return Err(format!(
                    "MCP server '{name}' 的 env 键名不合法（不能为空、不能含空格或 =）: {key}"
                ));
            }
        }
    }
    Ok(())
}

/// http(s) 且带主机名——只认 scheme 不够，"https://" 后面空着照样连不上
fn is_http_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !matches!(scheme, "http" | "https") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !authority.is_empty()
}

/// 合法名字 = RFC 9110 的 token（字母数字与 !#$%&'*+-.^_`|~）。header 名与
/// env 名共用这一条：两者都是 KEY=VALUE 里的键，空格与 = 在表单里切不开；
/// 名字与取值分开管，值在连接时按展开后的结果校验
fn is_token_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

// ─── 打码值 ─────────────────────────────────────────────────────

/// 是否为打码值（未修改的回传形态）。前缀是两端约定——前端把 *** 开头的值原样
/// 传回表示没改动，常量住在 wem_protocol::settings::secrets；判定只有 daemon
/// 用得上，跟打码与还原（api/methods/secrets）一起留在写文件的这一端
pub(crate) fn is_masked_key(key: &str) -> bool {
    key.starts_with(MASKED_KEY_PREFIX)
}

#[cfg(test)]
mod tests {
    use super::{McpServerConfig, validate_mcp_servers};

    fn server(json: serde_json::Value) -> McpServerConfig {
        serde_json::from_value(json).expect("parse one mcp server")
    }

    #[test]
    fn validate_accepts_both_forms() {
        let servers = vec![
            server(serde_json::json!({
                "name": "local",
                "command": "npx",
                "args": ["-y", "x"],
                "env": { "GITHUB_TOKEN": "${T}", "LOG_LEVEL": "debug" }
            })),
            server(serde_json::json!({
                "name": "hosted",
                "url": "https://mcp.example.com/mcp",
                "headers": { "Authorization": "Bearer t", "X-Api-Key": "k" }
            })),
        ];
        assert_eq!(validate_mcp_servers(&servers), Ok(()));
    }

    /// 每条规则都要能单独报错：错误文案指名是哪个 server、哪一条不成立
    #[test]
    fn validate_rejects_illegal_servers() {
        let cases = [
            (
                serde_json::json!({ "name": "  ", "command": "npx" }),
                "名字不能为空",
            ),
            (
                serde_json::json!({ "name": "my__server", "command": "npx" }),
                "不能含 __",
            ),
            // 带冒号的名字会让 mcp:{server} 反推不出 server，失败原因挂到别人的键上
            (
                serde_json::json!({ "name": "my:server", "command": "npx" }),
                "不能含 :",
            ),
            (serde_json::json!({ "name": "empty" }), "既没有 url"),
            (
                serde_json::json!({ "name": "ftp", "url": "ftp://example.com/mcp" }),
                "必须是 http:// 或 https://",
            ),
            (
                serde_json::json!({ "name": "nohost", "url": "https://" }),
                "必须是 http:// 或 https://",
            ),
            (
                serde_json::json!({
                    "name": "bad-header",
                    "url": "https://example.com/mcp",
                    "headers": { "Bad Header": "v" }
                }),
                "不是合法头名: Bad Header",
            ),
            (
                serde_json::json!({
                    "name": "bad-env",
                    "command": "npx",
                    "env": { "TO KEN": "v" }
                }),
                "env 键名不合法（不能为空、不能含空格或 =）: TO KEN",
            ),
            (
                serde_json::json!({
                    "name": "bad-env",
                    "command": "npx",
                    "env": { "TOKEN=": "v" }
                }),
                "env 键名不合法",
            ),
            (
                serde_json::json!({
                    "name": "bad-env",
                    "command": "npx",
                    "env": { "": "v" }
                }),
                "env 键名不合法",
            ),
        ];
        for (json, expected) in cases {
            let error =
                validate_mcp_servers(&[server(json.clone())]).expect_err("非法 server 必须被拒");
            assert!(error.contains(expected), "{json} → {error}");
        }
    }

    #[test]
    fn validate_rejects_duplicated_names() {
        let duplicated = vec![
            server(serde_json::json!({ "name": "dup", "command": "npx" })),
            server(serde_json::json!({ "name": "dup", "url": "https://example.com/mcp" })),
        ];
        let error = validate_mcp_servers(&duplicated).expect_err("同名必须被拒");
        assert!(error.contains("重名: dup"), "{error}");
    }
}
