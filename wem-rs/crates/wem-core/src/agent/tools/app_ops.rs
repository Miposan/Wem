//! App 控制面 — 给 Agent 查询能力包的状态与 operation 目录。
//!
//! App 是系统管理能力的归组单位；模型仍调用具体 operation。这里的两个
//! operation 只读注册表派生出的 AppView，不改变授权，也不等同于本次
//! 模型请求已经声明了列出的工具。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::agent::tools::{Tool, ToolContext, ToolResult, parse_tool_args, schema_for};

/// App 相对当前工具集的披露状态。
///
/// 四个状态都在回答同一个问题：为什么这个 app 的 operation 不在本轮请求里，
/// 要让它出现得做什么。状态与随之要说的话长在同一个类型上——按标签字符串
/// 相等去分支，改一次文案提示就静默消失了
#[derive(Debug, Clone, Copy)]
enum DisclosureStatus {
    /// 核心 app：始终在工具集里
    Direct,
    /// 已启用，但 tool schema 预算满了，本轮被推迟
    Deferred,
    /// 已启用且本轮已声明
    Enabled,
    /// 未在本轮工具集中声明（用户没 opt-in）
    OptIn,
}

impl DisclosureStatus {
    /// 抬头里的短标签
    fn label(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Deferred => "deferred",
            Self::Enabled => "enabled",
            Self::OptIn => "opt-in",
        }
    }

    /// 这个状态下模型该做什么；None = 无需交代（已经能调，或本来就常在）
    fn hint(self) -> Option<&'static str> {
        match self {
            Self::OptIn => Some(
                "This app is not declared in the current tool set. Call app_set_enabled \
                 with this app id to expose its operations in the next step.",
            ),
            Self::Deferred => Some(
                "This app is enabled but the tool schema budget is full, so its \
                 operations were left out of the current declarations. Disable another \
                 optional app with app_set_enabled to free budget; this app's \
                 operations appear in the next step.",
            ),
            Self::Direct | Self::Enabled => None,
        }
    }
}

fn disclosure_status(ctx: &ToolContext, app_id: &str) -> DisclosureStatus {
    if crate::agent::tools::is_core_app(app_id) {
        DisclosureStatus::Direct
    } else if ctx.resources.deferred_apps.contains(app_id) {
        DisclosureStatus::Deferred
    } else if ctx.resources.active_apps.contains(app_id) {
        DisclosureStatus::Enabled
    } else {
        DisclosureStatus::OptIn
    }
}

fn runtime_detail(app_id: &str) -> Option<String> {
    (app_id == "builtin:shell").then(|| crate::agent::shell::current().runtime_detail())
}

pub struct AppList;

#[derive(Deserialize, JsonSchema)]
struct AppListArgs {}

#[async_trait]
impl Tool for AppList {
    fn name(&self) -> &str {
        "app_list"
    }

    fn description(&self) -> &str {
        "List installed tool apps with their id, title, and status"
    }

    fn input_schema(&self) -> Value {
        schema_for::<AppListArgs>()
    }

    fn prompt(&self) -> &str {
        "List installed apps before choosing a capability area.\n\
         Use app_get with the returned app id when you need operations, details, \
         or the reason an operation is unavailable."
    }

    fn summary(&self, _args: &Value, result: &ToolResult) -> String {
        if result.is_error() {
            "列出 App 失败".into()
        } else {
            "列出 App".into()
        }
    }

    fn is_concurrency_safe(&self, _: &Value) -> bool {
        true
    }

    async fn execute(&self, _args: Value, ctx: &ToolContext) -> ToolResult {
        let apps = ctx
            .resources
            .apps
            .app_views()
            .into_iter()
            .filter(|app| ctx.resources.visible_apps.contains(app.id.as_str()))
            .collect::<Vec<_>>();
        if apps.is_empty() {
            return ToolResult::ok("No apps are installed.");
        }
        let mut out = String::new();
        for app in apps {
            let runtime_state = ctx
                .resources
                .app_host
                .state(&wem_protocol::session::AppId::from_key(app.id.as_str()));
            out.push_str(&format!(
                "{} [{}; {}; {}] — {}\n",
                app.id,
                app.status.label(),
                format!("{runtime_state:?}").to_lowercase(),
                disclosure_status(ctx, app.id.as_str()).label(),
                app.title
            ));
            if let Some(detail) = app.detail {
                out.push_str(&format!("  {detail}\n"));
            }
            if let Some(detail) = runtime_detail(app.id.as_str()) {
                out.push_str(&format!("  {detail}\n"));
            }
        }
        ToolResult::ok(out.trim_end())
    }
}

pub struct AppGet;

#[derive(Deserialize, JsonSchema)]
struct AppGetArgs {
    /// App id returned by app_list, for example builtin:filesystem
    app_id: String,
}

#[async_trait]
impl Tool for AppGet {
    fn name(&self) -> &str {
        "app_get"
    }

    fn description(&self) -> &str {
        "Get one app's status, detail, and available operations"
    }

    fn input_schema(&self) -> Value {
        schema_for::<AppGetArgs>()
    }

    fn prompt(&self) -> &str {
        "Inspect an app before using an unfamiliar capability area.\n\
         The response lists operations and explains unavailable ones. Listing an \
         operation does not grant permission or add it to the current request."
    }

    fn summary(&self, args: &Value, _result: &ToolResult) -> String {
        let id = args.get("app_id").and_then(|v| v.as_str()).unwrap_or("?");
        format!("查询 App {id}")
    }

    fn is_concurrency_safe(&self, _: &Value) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolResult {
        let a: AppGetArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(e),
        };
        let apps = ctx
            .resources
            .apps
            .app_views()
            .into_iter()
            .filter(|app| ctx.resources.visible_apps.contains(app.id.as_str()))
            .collect::<Vec<_>>();
        let Some(app) = apps.iter().find(|app| app.id.as_str() == a.app_id) else {
            return ToolResult::soft_error(format!(
                "App {} 不存在；先用 app_list 查询可用 App",
                a.app_id
            ));
        };
        // 状态算一次：抬头里的标签与随后的下一步提示出自同一个判据
        let disclosure = disclosure_status(ctx, app.id.as_str());
        let mut out = format!(
            "{} — {} [{}; {}; {}]\n{}\n",
            app.id,
            app.title,
            app.status.label(),
            format!(
                "{:?}",
                ctx.resources
                    .app_host
                    .state(&wem_protocol::session::AppId::from_key(app.id.as_str()))
            )
            .to_lowercase(),
            disclosure.label(),
            app.overview
        );
        if let Some(hint) = disclosure.hint() {
            out.push_str(hint);
            out.push('\n');
        }
        if let Some(detail) = &app.detail {
            out.push_str(&format!("Detail: {detail}\n"));
        }
        if let Some(detail) = runtime_detail(app.id.as_str()) {
            out.push_str(&format!("Detail: {detail}\n"));
        }
        out.push_str("Operations:\n");
        for operation in &app.operations {
            let state = if operation.available {
                "available"
            } else {
                "unavailable"
            };
            out.push_str(&format!(
                "- {} [{state}] — {}\n",
                operation.name, operation.overview
            ));
            if let Some(reason) = &operation.unavailable_reason {
                out.push_str(&format!("  Reason: {reason}\n"));
            }
        }
        ToolResult::ok(out.trim_end())
    }
}

pub fn register_all(reg: &super::registry::AppRegistry) {
    let app = super::ToolAppId::builtin("app-control");
    reg.register_in(app.clone(), std::sync::Arc::new(AppList));
    reg.register_in(app, std::sync::Arc::new(AppGet));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn app_control_lists_and_gets_installed_apps() {
        let ctx = super::super::test_support::test_ctx(std::path::Path::new("."));
        let list = AppList.execute(serde_json::json!({}), &ctx).await;
        assert!(!list.is_error(), "{}", list.content);
        assert!(
            list.content.contains("builtin:filesystem"),
            "{}",
            list.content
        );
        assert!(
            list.content
                .contains("builtin:web [NeedsConfig; stopped; opt-in]"),
            "{}",
            list.content
        );

        let get = AppGet
            .execute(serde_json::json!({"app_id": "builtin:filesystem"}), &ctx)
            .await;
        assert!(!get.is_error(), "{}", get.content);
        assert!(get.content.contains("read_file"), "{}", get.content);
        assert!(get.content.contains("apply_patch"), "{}", get.content);

        let shell = AppGet
            .execute(serde_json::json!({"app_id": "builtin:shell"}), &ctx)
            .await;
        let expected_backend = if cfg!(target_os = "windows") {
            "PowerShell"
        } else {
            "sh"
        };
        assert!(
            shell
                .content
                .contains(&format!("Backend: {expected_backend}")),
            "{}",
            shell.content
        );
    }

    #[tokio::test]
    async fn app_get_rejects_unknown_app() {
        let ctx = super::super::test_support::test_ctx(std::path::Path::new("."));
        let got = AppGet
            .execute(serde_json::json!({"app_id": "builtin:nope"}), &ctx)
            .await;
        assert!(got.is_error(), "{}", got.content);
        assert!(got.content.contains("不存在"), "{}", got.content);
    }
}
