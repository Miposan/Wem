//! 配置提交编排 — 构建、应用、落盘三者的先后顺序只在这里定。
//!
//! 配置热重载（config/watch）与 RPC 写配置（agent.config.write / audio.config.write）
//! 共用这一份提交语义，几条路径不会各写一遍而漂移。

use std::sync::Arc;

use wem_protocol::settings::{Config, McpServerConfig};

use super::file::{build_config, commit_config, load, read_config_value, write_config_value};
use crate::DaemonState;

/// 两阶段提交的落定阶段：reload_config 先构建（构建全成才换运行时），成功后才
/// 换进程内配置快照。
///
/// MCP 对齐不在这条链上：它要把连接与发现的账付完（挂死的端点各占一个上界，
/// 见 wem-agent 的 mcp），所以只把新的 server 列表投给后台循环就返回。结果的
/// 去处不变——注册表的来源失败表，agent.mcp.status 与 source_get 读它
pub(crate) fn apply(
    state: &DaemonState,
    cfg: Arc<Config>,
) -> Result<wem_agent::agent::sessions::ReloadSummary, String> {
    let settings = super::kernel::agent_settings(&cfg.agent);
    // 档的合法性在换运行时之前判：越界/未知名不让它进任何新会话
    //（写盘路径与热重载共用这里，一次校验两条入口都覆盖）
    super::validate::validate_profiles(&cfg.agent.profile, &state.session_manager.tool_registry())?;
    let summary = state.session_manager.reload_config(&settings)?;
    state
        .mcp_align
        .request(&super::kernel::mcp_servers(&cfg.agent.mcp_servers));
    commit_config(cfg);
    Ok(summary)
}

/// 配置界面写路径的唯一实现：读全文 → 改一个段 → 构建并应用 → 落盘。
///
/// 两条 RPC（agent.config.write / audio.config.write）与它们各自的表单语义
/// 只差「改哪一段」，提交顺序必须共用这一份：
/// 1. 先构建并应用（reload 构建全成才换运行时）——失败就地返回，磁盘没动过；
/// 2. 再落盘——失败把运行时回滚回去，磁盘与内存不能各说一套。
///
/// 闭包拿旧段（还原打码 key 用）与新段（待写内容）自己改；段内容不合法就
/// 返回 Err——退回时磁盘和运行时都还是旧的。
pub(crate) fn edit_section<F>(
    state: &DaemonState,
    section: &str,
    edit: F,
) -> Result<(Arc<Config>, wem_agent::agent::sessions::ReloadSummary), String>
where
    F: FnOnce(&serde_json::Value, &mut serde_json::Value) -> Result<(), String>,
{
    let mut full = read_config_value()?;
    let Some(object) = full.as_object_mut() else {
        return Err("配置文件根必须是 JSON 对象".into());
    };
    let old = object
        .get(section)
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let mut new = old.clone();
    edit(&old, &mut new)?;
    object.insert(section.to_string(), new);

    let previous = load();
    let cfg = build_config(&full)?;
    let summary = apply(state, cfg.clone())?;
    if let Err(error) = write_config_value(&full) {
        if let Err(rollback) = apply(state, previous) {
            tracing::error!("配置落盘失败后回滚运行时也失败: {rollback}");
        }
        return Err(error);
    }
    Ok((cfg, summary))
}

/// 写入 agent.mcp_servers 这一节：只替换这一节的值，段里其它字段（providers、
/// hooks、手写注释…）原样保留。非法的 server 列表在这里退回并给出人话原因，
/// 不走到落盘——写进文件后连接时才炸，用户只看得到「连不上」
pub(crate) fn set_mcp_servers(
    section: &mut serde_json::Value,
    servers: &serde_json::Value,
) -> Result<(), String> {
    let parsed: Vec<McpServerConfig> = serde_json::from_value(servers.clone())
        .map_err(|e| format!("mcp_servers 格式不正确（未写入）: {e}"))?;
    super::validate::validate_mcp_servers(&parsed)?;
    section["mcp_servers"] = servers.clone();
    Ok(())
}

#[cfg(test)]
mod tests {
    /// 写 mcp 一节只动这一节：段里别的字段原值保留
    #[test]
    fn set_mcp_servers_replaces_only_that_section() {
        let mut section = serde_json::json!({
            "default_model": "m",
            "providers": [{ "id": "p" }],
            "hooks": [{ "event": "x" }],
        });
        let servers = serde_json::json!([
            { "name": "local", "command": "npx", "args": ["-y", "server"] },
            {
                "name": "hosted",
                "url": "https://mcp.example.com/mcp",
                "headers": { "Authorization": "Bearer ${MCP_TOKEN}" }
            }
        ]);

        super::set_mcp_servers(&mut section, &servers).expect("合法 server 列表");

        assert_eq!(
            section,
            serde_json::json!({
                "default_model": "m",
                "providers": [{ "id": "p" }],
                "hooks": [{ "event": "x" }],
                "mcp_servers": servers,
            })
        );
    }

    /// 非法输入退回，段内容一个字都不改
    #[test]
    fn set_mcp_servers_rejects_illegal_input_without_touching_the_section() {
        let mut section = serde_json::json!({ "providers": [] });
        let before = section.clone();

        let error = super::set_mcp_servers(
            &mut section,
            &serde_json::json!([{ "name": "a__b", "command": "npx" }]),
        )
        .expect_err("名字含 __ 必须被拒");
        assert!(error.contains("不能含 __"), "{error}");
        assert_eq!(section, before);

        let error = super::set_mcp_servers(&mut section, &serde_json::json!({ "name": "x" }))
            .expect_err("不是数组必须被拒");
        assert!(error.contains("mcp_servers 格式不正确"), "{error}");
        assert_eq!(section, before);
    }
}
