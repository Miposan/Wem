//! 整块浮起的面
//!
//! - approval：权限审批全屏卡片（风险来自服务端决策原因，客户端不猜）
//! - question：提问面板（ask_user 逐题选择；贴底不遮历史）
//! - picker：会话选择 / 命令补全 / 模型 / 帮助 / 历史 / 回退浮层
//! - config_form：/config 模型配置表单（状态机在 app::overlay::config_form）
//! - context_view：下一次 Step 上下文的全屏观察页

pub mod approval;
pub mod config_form;
pub mod context_view;
pub mod picker;
pub mod question;
