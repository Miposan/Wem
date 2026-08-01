//! UI 配色 —— 对标 Claude Code 的语义化真彩色主题
//!
//! Claude Code 用语义命名 + 中等饱和度 RGB（而非鲜艳的 16 色原色），
//! 视觉克制、信息为主。Wem 跑在深色终端，采用深色友好的真彩色板。
//! 所有 widget 经此取色，集中管理、整体可调，避免各处散落的 Color:: 硬编码。
//!
//! 色板来源：参考 Claude Code `utils/theme.ts` 的语义结构
//! （text / inactive / subtle / accent / success / error / warning / border），
//! 数值按深色背景对比度调整。

use ratatui::style::Color;

// ── 文字层级（由主到次）──
pub const TEXT: Color     = Color::Rgb(224, 228, 235); // 正文 / 主信息
pub const INACTIVE: Color = Color::Rgb(135, 143, 155); // 次要（标签、统计值、边框文字）
pub const SUBTLE: Color   = Color::Rgb(95, 103, 115);  // 更淡（提示、占位、分隔）
pub const BORDER: Color   = Color::Rgb(58, 64, 76);    // 边框 / 分隔线

// ── 语义强调 ──
pub const ACCENT: Color   = Color::Rgb(99, 155, 235);  // 标题 / 强调 / 链接（中蓝）
pub const BRAND: Color    = Color::Rgb(215, 119, 87);  // 品牌橙（宠物 / 标识）
pub const SUCCESS: Color  = Color::Rgb(130, 200, 130); // 成功（✓）/ 用户消息
pub const ERROR: Color    = Color::Rgb(224, 108, 117); // 错误 / 危险
pub const WARNING: Color  = Color::Rgb(229, 192, 123); // 警告 / 代码 / 上下文告警

// ── 内联代码 / 权限蓝（对标 Claude Code permission rgb(177,185,249)）──
pub const PERMISSION: Color = Color::Rgb(177, 185, 249);

// ── 用户消息背景（对标 Claude Code userMessageBackground，暗灰块区分角色）──
pub const USER_MSG_BG: Color = Color::Rgb(42, 46, 52);

// ── 选中态（命令补全等反色高亮）──
pub const SELECT_BG: Color = Color::Rgb(60, 90, 140);
pub const SELECT_FG: Color = Color::Rgb(235, 240, 248);

// ── Diff 着色（对标 CodeWhale / Claude Code diff_render）──
pub const DIFF_ADDED_BG: Color = Color::Rgb(30, 60, 40);     // + 行暗绿底
pub const DIFF_DELETED_BG: Color = Color::Rgb(70, 35, 40);   // - 行暗红底
// word 级（词级高亮，比底色亮一档，精确标出改动词）
pub const DIFF_ADDED_WORD: Color = Color::Rgb(56, 166, 96);
pub const DIFF_DELETED_WORD: Color = Color::Rgb(179, 89, 107);

// ── 权限模式色（header/footer/输入符统一来源）──
// default=绿（安全）/ acceptEdits=黄（半自动）/ bypass=红（全自动危险）/ plan=蓝（只读）
pub const MODE_DEFAULT: Color = SUCCESS;
pub const MODE_ACCEPT: Color = WARNING;
pub const MODE_BYPASS: Color = ERROR;
pub const MODE_PLAN: Color = ACCENT;

/// 权限模式 → 对应语义色（header mode chip / footer / 输入符提示 共用）
pub fn mode_color(mode: wem_core::agent::permission::PermissionMode) -> Color {
    use wem_core::agent::permission::PermissionMode;
    match mode {
        PermissionMode::Default => MODE_DEFAULT,
        PermissionMode::AcceptEdits => MODE_ACCEPT,
        PermissionMode::Bypass => MODE_BYPASS,
        PermissionMode::Plan => MODE_PLAN,
    }
}

/// 权限模式 → 短标签（footer chip / header 共用）
pub fn mode_label(mode: wem_core::agent::permission::PermissionMode) -> &'static str {
    use wem_core::agent::permission::PermissionMode;
    match mode {
        PermissionMode::Default => "default",
        PermissionMode::AcceptEdits => "accept",
        PermissionMode::Bypass => "bypass",
        PermissionMode::Plan => "plan",
    }
}
