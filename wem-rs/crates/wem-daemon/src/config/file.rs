//! 配置文件执行层 — wem.json 的查找、解析、快照、原子写
//!
//! 配置文件是 daemon 的资产，客户端不读它（TUI 的连接端口走 wem-layout 的默认
//! 端口，主题走自己的 tui-state.json）。形状在 wem_protocol::settings，取值规则
//! 与打码判定在 validate——都是写文件的这一端的事。

use std::sync::{Arc, OnceLock, RwLock};

use wem_protocol::settings::{Config, McpServerConfig};

use crate::DaemonState;

static CONFIG: OnceLock<RwLock<Arc<Config>>> = OnceLock::new();

/// 读当前配置快照（首次调用从文件加载；之后返回 reload 后的最新值）
pub(crate) fn load() -> Arc<Config> {
    let cell = CONFIG.get_or_init(|| RwLock::new(Arc::new(load_initial())));
    cell.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// 热更新构建阶段：重读配置文件并解析（不动进程内快照）。
/// 两阶段提交：read_config 成功 + reload_config 构建成功后 commit_config。
pub(crate) fn read_config() -> Result<Arc<Config>, String> {
    build_config(&read_config_value()?)
}

/// 配置原文 → 可用快照（解析 + daemon 补的缺省值 + 环境变量覆盖）。写盘路径也走这里做校验：
/// 先在内存构建成功，才允许落盘——校验规则只有一份，写和读不会各判各的
pub(crate) fn build_config(value: &serde_json::Value) -> Result<Arc<Config>, String> {
    serde_json::from_value::<Config>(value.clone())
        .map(finalize)
        .map_err(|e| format!("配置校验失败（未写入）: {e}"))
}

/// 解析成功后的统一收尾：daemon 算的缺省值 + 环境变量覆盖（优先级最高）
fn finalize(mut config: Config) -> Arc<Config> {
    apply_runtime_defaults(&mut config);
    Arc::new(config)
}

/// 读配置文件原文为 JSON（配置界面用：保留未知字段，编辑不丢用户手写内容）
pub(crate) fn read_config_value() -> Result<serde_json::Value, String> {
    let path = wem_layout::config_path();
    let content =
        std::fs::read_to_string(&path).map_err(|e| format!("读取 {} 失败: {e}", path.display()))?;
    serde_json::from_str(&content).map_err(|e| format!("解析 {} 失败: {e}", path.display()))
}

/// 写回配置文件：先按 Config 校验，临时文件 + rename 原子落盘
pub(crate) fn write_config_value(v: &serde_json::Value) -> Result<(), String> {
    build_config(v)?;
    let providers_empty = v
        .get("agent")
        .and_then(|a| a.get("providers"))
        .and_then(|p| p.as_array())
        .map(|a| a.is_empty())
        .unwrap_or(false);
    if providers_empty {
        return Err("providers 不能为空（至少配置一个模型端点）".to_string());
    }
    let path = wem_layout::config_path();
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    write_json_atomic(&path, v)
}

/// 临时文件 + rename 原子落盘（daemon 唯一的 JSON 写盘实现；wem.json、
/// settings.json 与工作空间清单共用）。编辑器式原子保存的读端也依赖这套语义
pub(crate) fn write_json_atomic(
    path: &std::path::Path,
    value: &serde_json::Value,
) -> Result<(), String> {
    let pretty = serde_json::to_string_pretty(value).map_err(|e| format!("序列化失败: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, pretty).map_err(|e| format!("写入临时文件失败: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("落盘失败: {e}"))
}

/// 热更新落盘阶段：替换进程内快照
pub(crate) fn commit_config(cfg: Arc<Config>) {
    let cell = CONFIG.get_or_init(|| RwLock::new(Arc::new(load_initial())));
    *cell.write().unwrap_or_else(|e| e.into_inner()) = cfg;
}

/// 两阶段提交的落定阶段：reload_config 先构建（构建全成才换运行时），成功后才
/// 换进程内配置快照。
/// 配置热重载（config/watch）与 RPC 写配置（agent.config.write）共用这一份，
/// 两条路径的提交语义不会各写一遍而漂移。
///
/// MCP 对齐不在这条链上：它要把连接与发现的账付完（挂死的端点各占一个上界，
/// 见 wem-agent 的 mcp），所以只把新的 server 列表投给后台循环就返回。结果的
/// 去处不变——注册表的来源失败表，agent.mcp.status 与 source_get 读它
pub(crate) fn apply(
    state: &DaemonState,
    cfg: Arc<Config>,
) -> Result<wem_agent::agent::sessions::ReloadSummary, String> {
    let settings = crate::config::kernel::agent_settings(&cfg.agent);
    let summary = state.session_manager.reload_config(&settings)?;
    state
        .mcp_align
        .request(&crate::config::kernel::mcp_servers(&cfg.agent.mcp_servers));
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

/// 首次加载：宽松策略——失败回退默认值（保进程可启动）
fn load_initial() -> Config {
    let config_path = wem_layout::config_path();
    let mut config = match std::fs::read_to_string(&config_path) {
        Ok(content) => match serde_json::from_str(&content) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("配置解析失败，使用默认值: {e}");
                Config::default()
            }
        },
        Err(_) => {
            // 首次运行（或配置被删）：落一份空模板——用户至少知道配置该放
            // 哪、长什么样；供应商由设置界面补上（空 providers 不阻止内核启动）
            let template = serde_json::json!({ "agent": { "providers": [] } });
            if write_json_atomic(&config_path, &template).is_ok() {
                tracing::info!(
                    path = %config_path.display(),
                    "首次运行：已生成配置模板（providers 为空，进设置添加供应商）"
                );
            }
            Config::default()
        }
    };
    apply_runtime_defaults(&mut config);
    config
}

/// daemon 补的缺省值，然后环境变量覆盖（优先级最高）。读路径（build_config）与
/// 首次加载（load_initial）共用这一份，两条路径不会各补各的
fn apply_runtime_defaults(config: &mut Config) {
    apply_defaults(config);
    apply_env_overrides(config);
}

/// 配置文件没写的东西由 daemon 补齐。数据根是本机的约定（wem-layout），不是配置
/// 文件的形状：形状在 wem_protocol::settings，缺省值的计算留在用它的这一端。
/// 不补的话空路径会让 init 在进程当前目录建库——TUI 拉起的 daemon 和桌面端拉起
/// 的会各建各的
fn apply_defaults(config: &mut Config) {
    if config.database.path.is_empty() {
        config.database.path = wem_layout::default_db_path().to_string_lossy().into_owned();
    }
}

/// 环境变量覆盖（优先级最高）
fn apply_env_overrides(config: &mut Config) {
    if let Ok(path) = std::env::var("WEM_DB_PATH") {
        config.database.path = path;
    }
    if let Ok(model) = std::env::var("WEM_DEFAULT_MODEL") {
        config.agent.default_model = model;
    }
}

#[cfg(test)]
mod tests {
    /// 校验只有一份：写盘前必须先在内存构建成功，构建失败就不会碰文件
    #[test]
    fn build_config_rejects_wrong_types() {
        // 构建会补上数据根下的默认库路径，先把数据根指到临时目录
        crate::tests::init_test_data_root();
        let error = super::build_config(&serde_json::json!({ "agent": { "max_tokens": "很多" } }))
            .expect_err("max_tokens 应为数字");
        assert!(
            error.contains("配置校验失败"),
            "错误文案应说明未写入: {error}"
        );
    }

    /// 空配置取全部默认值：构建阶段不该向文件要东西
    #[test]
    fn build_config_fills_defaults() {
        crate::tests::init_test_data_root();
        let config = super::build_config(&serde_json::json!({})).expect("空配置可构建");
        assert!(config.agent.providers.is_empty());
        assert!(
            !config.database.path.is_empty(),
            "数据库路径有默认值（数据根下的 wem.db）"
        );
    }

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
