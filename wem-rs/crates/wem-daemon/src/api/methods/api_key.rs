//! 配置里的 api_key 打码与还原（agent.config / audio.config 共用）。
//!
//! 表单语义只此一份：读的时候原文不发给任何客户端，写的时候「没改动」和
//! 「清掉」靠打码前缀与空串区分。

use serde_json::Value;

/// api_key 打码：非空则换成 *** + 尾 4 位（原文不发给任何客户端）
pub(crate) fn mask_api_key(v: &mut Value) {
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
        *v = Value::String(format!("{}{tail}", wem_protocol::config::MASKED_KEY_PREFIX));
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
            Some(k) if wem_protocol::config::is_masked_key(k) => {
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

#[cfg(test)]
mod tests {
    use super::{mask_api_key, restore_api_keys};
    use serde_json::json;

    #[test]
    fn mask_and_restore_roundtrip() {
        let mut v = json!("sk-abcdef123456");
        mask_api_key(&mut v);
        assert_eq!(v, json!("***3456"));

        let old = json!({ "providers": [ { "id": "p1", "api_key": "sk-real" } ] });

        // 没改（打码值传回）→ 还原成旧 key
        let mut ps = vec![json!({ "id": "p1", "api_key": "***real" })];
        restore_api_keys(&mut ps, &old);
        assert_eq!(ps[0]["api_key"], json!("sk-real"));

        // 清空 → null（改用 env_key）
        let mut ps = vec![json!({ "id": "p1", "api_key": "" })];
        restore_api_keys(&mut ps, &old);
        assert!(ps[0]["api_key"].is_null());

        // 新 key 原样保留
        let mut ps = vec![json!({ "id": "p1", "api_key": "sk-new" })];
        restore_api_keys(&mut ps, &old);
        assert_eq!(ps[0]["api_key"], json!("sk-new"));

        // 旧文件里没有该 provider：打码值 → 移除字段
        let mut ps = vec![json!({ "id": "p2", "api_key": "***xxxx" })];
        restore_api_keys(&mut ps, &old);
        assert!(ps[0]["api_key"].is_null());
    }
}
