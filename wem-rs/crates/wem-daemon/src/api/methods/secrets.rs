//! 配置表单里的密钥：读时打码、写时还原（agent.config / audio.config 共用）。
//!
//! 配置里的密钥有两处：provider 的 api_key，与 MCP server 的 env / headers 值。
//! 表单语义只此一份：读的时候原文不发给任何客户端，写的时候「没改动」和
//! 「清掉」靠打码前缀与空串区分。

use serde_json::Value;

/// MCP server 上装密钥的两处字段名：键名留着（用户要知道配了哪些），值一律不外发
const MCP_SECRET_FIELDS: [&str; 2] = ["env", "headers"];

/// 一份密钥值打码：非空则换成 *** + 尾 4 位（原文不发给任何客户端）
fn mask_secret(v: &mut Value) {
    if let Some(k) = v.as_str()
        && !k.is_empty()
    {
        let tail: String = k
            .chars()
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        *v = Value::String(format!(
            "{}{tail}",
            wem_protocol::settings::MASKED_KEY_PREFIX
        ));
    }
}

/// 配置段（agent 或 audio）里的密钥全部打码：providers[].api_key，与
/// mcp_servers[].env / headers 的值。audio 段没有 mcp_servers，那一半扫不到东西
pub(crate) fn mask_secrets(section: &mut Value) {
    if let Some(providers) = section.get_mut("providers").and_then(Value::as_array_mut) {
        for provider in providers {
            if let Some(key) = provider.get_mut("api_key") {
                mask_secret(key);
            }
        }
    }
    if let Some(servers) = section.get_mut("mcp_servers").and_then(Value::as_array_mut) {
        for server in servers {
            for field in MCP_SECRET_FIELDS {
                let Some(map) = server.get_mut(field).and_then(Value::as_object_mut) else {
                    continue;
                };
                for value in map.values_mut() {
                    mask_secret(value);
                }
            }
        }
    }
}

/// 写回时还原：打码值（*** 开头）换回旧值，空串清掉（表单清空语义）。
/// old_section 是保存前的配置段（agent 或 audio），内部取其 providers
pub(crate) fn restore_api_keys(new_providers: &mut [Value], old_section: &Value) {
    let old_list = old_section.get("providers").and_then(|p| p.as_array());
    for p in new_providers.iter_mut() {
        let Some(id) = p.get("id").and_then(|i| i.as_str()).map(str::to_string) else {
            continue;
        };
        match p.get("api_key").and_then(|k| k.as_str()) {
            Some(k) if crate::config::validate::is_masked_key(k) => {
                let old_key = old_list
                    .and_then(|arr| {
                        arr.iter()
                            .find(|op| op.get("id").and_then(|i| i.as_str()) == Some(id.as_str()))
                    })
                    .and_then(|op| op.get("api_key").cloned())
                    .unwrap_or(Value::Null);
                p["api_key"] = old_key;
            }
            Some("") => {
                p["api_key"] = Value::Null;
            }
            _ => {}
        }
    }
}

/// 写回时还原 MCP 的 env / headers：打码值按 server 名 + 键名换回旧真值。
///
/// 找不到旧值就报错，不当空串丢掉：新 server 或新键带着打码值写进来，说明表单
/// 里那格显示的是「已设置」的假值——落盘只会让这个 server 拿 *** 去连，回来
/// 一个 401，看不出是配置问题
pub(crate) fn restore_mcp_secrets(servers: &mut Value, old_section: &Value) -> Result<(), String> {
    let Some(list) = servers.as_array_mut() else {
        // 形状不对由 set_mcp_servers 报（它负责格式错误的人话）
        return Ok(());
    };
    let old = old_section.get("mcp_servers").and_then(Value::as_array);
    let names: Vec<String> = list.iter().map(server_name).collect();
    for (index, server) in list.iter_mut().enumerate() {
        let name = names[index].clone();
        let base = old.and_then(|old| old_server(&name, index, &names, old));
        for field in MCP_SECRET_FIELDS {
            let Some(map) = server.get_mut(field).and_then(Value::as_object_mut) else {
                continue;
            };
            for (key, value) in map.iter_mut() {
                if !value
                    .as_str()
                    .is_some_and(crate::config::validate::is_masked_key)
                {
                    continue;
                }
                match base.and_then(|b| b.get(field)).and_then(|m| m.get(key)) {
                    Some(old_value) => *value = old_value.clone(),
                    None => {
                        return Err(format!(
                            "MCP server '{name}' 的 {field} 键 {key} 是打码值但没有旧值可还原\
                             （打码值只表示「没改动」；新 server 与新键请直接写明文或 ${{VAR}}）"
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

/// 新名单里第 index 个 server 在旧名单里的对应项：先按名字找；名字对不上的按
/// 位置算（改个名字不算换一个 server，密钥跟着走）。旧位置上那个 server 还留
/// 在新名单里时不能按位置认——中间插进来的新 server 会拿到别人的密钥
fn old_server<'a>(
    name: &str,
    index: usize,
    names: &[String],
    old: &'a [Value],
) -> Option<&'a Value> {
    if let Some(found) = old.iter().find(|o| server_name(o) == name) {
        return Some(found);
    }
    let at_index = old.get(index)?;
    if names.contains(&server_name(at_index)) {
        return None;
    }
    Some(at_index)
}

fn server_name(server: &Value) -> String {
    server
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::{mask_secrets, restore_api_keys, restore_mcp_secrets};
    use serde_json::json;

    #[test]
    fn provider_keys_mask_and_restore() {
        let mut section = json!({ "providers": [{ "id": "p1", "api_key": "sk-abcdef123456" }] });
        mask_secrets(&mut section);
        assert_eq!(
            section,
            json!({ "providers": [{ "id": "p1", "api_key": "***3456" }] })
        );

        let old = json!({ "providers": [ { "id": "p1", "api_key": "sk-real" } ] });

        // 没改（打码值传回）→ 还原成旧 key
        let mut ps = vec![json!({ "id": "p1", "api_key": "***real" })];
        restore_api_keys(&mut ps, &old);
        assert_eq!(ps, vec![json!({ "id": "p1", "api_key": "sk-real" })]);

        // 清空 → null（改用 env_key）
        let mut ps = vec![json!({ "id": "p1", "api_key": "" })];
        restore_api_keys(&mut ps, &old);
        assert_eq!(ps, vec![json!({ "id": "p1", "api_key": null })]);

        // 新 key 原样保留
        let mut ps = vec![json!({ "id": "p1", "api_key": "sk-new" })];
        restore_api_keys(&mut ps, &old);
        assert_eq!(ps, vec![json!({ "id": "p1", "api_key": "sk-new" })]);

        // 旧文件里没有该 provider：打码值 → 移除字段
        let mut ps = vec![json!({ "id": "p2", "api_key": "***xxxx" })];
        restore_api_keys(&mut ps, &old);
        assert_eq!(ps, vec![json!({ "id": "p2", "api_key": null })]);
    }

    /// 读给表单前 env / headers 的值一律打码，键名留着（用户要知道配了哪些）
    #[test]
    fn mcp_secret_values_are_masked_and_keys_stay() {
        let mut section = json!({ "mcp_servers": [
            { "name": "local", "command": "npx",
              "env": { "GITHUB_TOKEN": "ghp_abcdef", "LOG_LEVEL": "debug" } },
            { "name": "hosted", "url": "https://mcp.example.com/mcp",
              "headers": { "Authorization": "Bearer sk-12345" } },
        ]});
        mask_secrets(&mut section);
        assert_eq!(
            section,
            json!({ "mcp_servers": [
                { "name": "local", "command": "npx",
                  "env": { "GITHUB_TOKEN": "***cdef", "LOG_LEVEL": "***ebug" } },
                { "name": "hosted", "url": "https://mcp.example.com/mcp",
                  "headers": { "Authorization": "***2345" } },
            ]})
        );
    }

    /// 打码值按 server 名 + 键名还原：改名、改地址都不冲掉密钥；用户新敲的值原样保留
    #[test]
    fn mcp_secrets_restore_around_other_edits() {
        let old = json!({ "mcp_servers": [
            { "name": "hosted", "url": "https://old.example.com/mcp",
              "headers": { "Authorization": "Bearer real", "X-Api-Key": "k-real" },
              "env": { "TOKEN": "env-real" } },
        ]});

        let mut servers = json!([
            { "name": "hosted-renamed", "url": "https://new.example.com/mcp",
              "headers": { "Authorization": "***real", "X-Api-Key": "k-typed" },
              "env": { "TOKEN": "***-real" } }
        ]);
        restore_mcp_secrets(&mut servers, &old).expect("每个打码值都有旧值可还原");
        assert_eq!(
            servers,
            json!([
                { "name": "hosted-renamed", "url": "https://new.example.com/mcp",
                  "headers": { "Authorization": "Bearer real", "X-Api-Key": "k-typed" },
                  "env": { "TOKEN": "env-real" } }
            ])
        );
    }

    /// 没有旧值的打码值不许落盘：新 server、已有 server 上新写的键都拒，
    /// 原因指名是哪个 server 的哪个键
    #[test]
    fn masked_value_without_old_counterpart_is_refused() {
        let old = json!({ "mcp_servers": [
            { "name": "hosted", "url": "https://mcp.example.com/mcp",
              "headers": { "Authorization": "Bearer real" } },
        ]});

        let mut new_server = json!([
            { "name": "hosted", "url": "https://mcp.example.com/mcp",
              "headers": { "Authorization": "Bearer real" } },
            { "name": "brand-new", "url": "https://other.example.com/mcp",
              "headers": { "Authorization": "***real" } }
        ]);
        let error =
            restore_mcp_secrets(&mut new_server, &old).expect_err("新 server 的打码值必须被拒");
        assert_eq!(
            error,
            "MCP server 'brand-new' 的 headers 键 Authorization 是打码值但没有旧值可还原\
             （打码值只表示「没改动」；新 server 与新键请直接写明文或 ${VAR}）"
        );

        let mut new_key = json!([
            { "name": "hosted", "url": "https://mcp.example.com/mcp",
              "headers": { "Authorization": "Bearer real", "X-Api-Key": "***-key" } }
        ]);
        let error = restore_mcp_secrets(&mut new_key, &old).expect_err("新键的打码值必须被拒");
        assert!(
            error.contains("hosted") && error.contains("X-Api-Key"),
            "{error}"
        );
    }

    /// 删掉一个 server 后，中间插进来的新 server 不能按位置拿到别人的密钥
    #[test]
    fn inserted_server_does_not_inherit_a_neighbours_secret() {
        let old = json!({ "mcp_servers": [
            { "name": "first", "url": "https://a.example.com/mcp",
              "headers": { "Authorization": "Bearer A" } },
            { "name": "second", "url": "https://b.example.com/mcp",
              "headers": { "Authorization": "Bearer B" } },
        ]});
        let mut servers = json!([
            { "name": "first", "url": "https://a.example.com/mcp", "headers": {} },
            { "name": "inserted", "url": "https://c.example.com/mcp",
              "headers": { "Authorization": "***er B" } },
            { "name": "second", "url": "https://b.example.com/mcp", "headers": {} }
        ]);
        let error = restore_mcp_secrets(&mut servers, &old).expect_err("没有旧值可还原");
        assert!(error.contains("inserted"), "{error}");
    }
}
