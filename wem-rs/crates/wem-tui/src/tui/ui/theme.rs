//! 配色方案模块 —— 可切换的多主题系统
//!
//! 内置 5 套经典终端配色（终端 coding 场景流行方案）：
//! - **Fresh**（默认）— 清新薄荷青调，明亮活泼
//! - **Tokyo Night** — 深色蓝紫调，对比度高
//! - **Catppuccin Mocha** — 柔和温暖深色
//! - **Nord** — 冷色北欧极简
//! - **Gruvbox Dark** — 复古暖色
//! - **One Dark** — 经典 IDE 蓝（Atom）
//!
//! 切换方式：wem.json 的 `"theme": "tokyo-night"`（启动时），或 `/theme <名称>` 命令（运行时）。
//!
//! 设计：
//! - [`Theme`] struct 持有全部语义色 + 方案名
//! - 全局 `OnceLock<RwLock<Theme>>` 激活当前方案（首次访问惰性初始化为默认）
//! - 渲染层通过 `theme::text()` 等函数取色（读锁，无竞争时纳秒级）
//! - [`set`] 写新方案（切换主题时调用，不在渲染热路径上）

use std::sync::{OnceLock, RwLock, RwLockReadGuard};

use ratatui::style::Color;

// ─── Theme 定义 ───────────────────────────────────────────────

/// 一套完整的语义化配色方案
#[derive(Clone)]
pub struct Theme {
    /// 方案标识名（`/theme` 列表标星、config 匹配用）
    pub name: &'static str,
    // 文字层级（由主到次）
    pub text: Color,
    pub inactive: Color,
    pub subtle: Color,
    pub border: Color,
    // 语义强调
    pub accent: Color,
    pub success: Color,
    pub error: Color,
    pub warning: Color,
    // 特殊
    pub user_msg_bg: Color,
    pub select_bg: Color,
    pub select_fg: Color,
    // Diff 着色
    pub diff_added_bg: Color,
    pub diff_deleted_bg: Color,
}

impl Theme {
    /// Fresh — 清新薄荷调，明亮活泼（默认）
    pub fn fresh() -> Self {
        Self {
            name: "fresh",
            text: Color::Rgb(230, 232, 236),       // 纯净近白
            inactive: Color::Rgb(118, 125, 137),    // 中性灰
            subtle: Color::Rgb(85, 92, 103),        // 深中性灰
            border: Color::Rgb(42, 46, 54),         // 深灰
            accent: Color::Rgb(88, 166, 255),       // 清爽蓝
            success: Color::Rgb(98, 210, 120),      // 明绿
            error: Color::Rgb(240, 95, 95),         // 标准红
            warning: Color::Rgb(232, 176, 78),      // 琥珀黄
            user_msg_bg: Color::Rgb(26, 28, 35),    // 纯净深灰
            select_bg: Color::Rgb(56, 56, 56),      // 中性灰
            select_fg: Color::Rgb(230, 232, 236),
            diff_added_bg: Color::Rgb(22, 38, 28),
            diff_deleted_bg: Color::Rgb(42, 24, 26),
        }
    }

    /// Tokyo Night — 深色蓝紫调，终端 coding 经典
    #[allow(dead_code)] // 通过 from_name("tokyo-night") 字符串查找调用
    pub fn tokyo_night() -> Self {
        Self {
            name: "tokyo-night",
            text: Color::Rgb(192, 202, 245),   // fg
            inactive: Color::Rgb(115, 122, 162), // subtext
            subtle: Color::Rgb(86, 95, 137),    // comment
            border: Color::Rgb(41, 46, 66),
            accent: Color::Rgb(122, 162, 247),  // blue
            success: Color::Rgb(158, 206, 106), // green
            error: Color::Rgb(247, 118, 142),   // red
            warning: Color::Rgb(224, 175, 104), // yellow
            user_msg_bg: Color::Rgb(26, 27, 38),
            select_bg: Color::Rgb(36, 40, 71),
            select_fg: Color::Rgb(192, 202, 245),
            diff_added_bg: Color::Rgb(26, 37, 32),
            diff_deleted_bg: Color::Rgb(43, 27, 32),
        }
    }

    /// Catppuccin Mocha — 柔和温暖深色，低饱和度
    pub fn catppuccin_mocha() -> Self {
        Self {
            name: "catppuccin-mocha",
            text: Color::Rgb(205, 214, 244),   // text
            inactive: Color::Rgb(148, 156, 164), // subtext0
            subtle: Color::Rgb(108, 112, 134),  // overlay0
            border: Color::Rgb(88, 91, 112),    // surface2
            accent: Color::Rgb(137, 180, 250),  // blue
            success: Color::Rgb(166, 227, 161), // green
            error: Color::Rgb(243, 139, 168),   // red
            warning: Color::Rgb(249, 226, 175), // yellow
            user_msg_bg: Color::Rgb(24, 24, 37), // mantle
            select_bg: Color::Rgb(49, 50, 68),  // surface0
            select_fg: Color::Rgb(205, 214, 244),
            diff_added_bg: Color::Rgb(30, 40, 35),
            diff_deleted_bg: Color::Rgb(45, 30, 38),
        }
    }

    /// Nord — 冷色北欧极简，冰蓝灰调
    pub fn nord() -> Self {
        Self {
            name: "nord",
            text: Color::Rgb(216, 222, 233),   // nord4
            inactive: Color::Rgb(143, 188, 187), // nord7 (frost dim)
            subtle: Color::Rgb(76, 86, 106),    // nord3
            border: Color::Rgb(46, 52, 64),     // nord0
            accent: Color::Rgb(129, 161, 193),  // nord9
            success: Color::Rgb(163, 190, 140), // nord14
            error: Color::Rgb(191, 97, 106),    // nord11
            warning: Color::Rgb(235, 203, 139), // nord13
            user_msg_bg: Color::Rgb(40, 45, 59),
            select_bg: Color::Rgb(46, 52, 64),
            select_fg: Color::Rgb(236, 239, 244),
            diff_added_bg: Color::Rgb(31, 45, 36),
            diff_deleted_bg: Color::Rgb(49, 32, 36),
        }
    }

    /// Gruvbox Dark — 复古暖色，高对比黄绿调
    pub fn gruvbox_dark() -> Self {
        Self {
            name: "gruvbox-dark",
            text: Color::Rgb(235, 219, 178),   // fg
            inactive: Color::Rgb(146, 131, 116), // gray
            subtle: Color::Rgb(102, 92, 84),    // bg4
            border: Color::Rgb(60, 56, 54),     // bg1
            accent: Color::Rgb(131, 165, 152),  // blue
            success: Color::Rgb(184, 187, 38),  // green
            error: Color::Rgb(251, 73, 52),     // red
            warning: Color::Rgb(250, 189, 47),  // yellow
            user_msg_bg: Color::Rgb(40, 40, 40),
            select_bg: Color::Rgb(60, 56, 54),
            select_fg: Color::Rgb(235, 219, 178),
            diff_added_bg: Color::Rgb(40, 50, 25),
            diff_deleted_bg: Color::Rgb(50, 30, 28),
        }
    }

    /// One Dark — 经典 IDE 蓝（Atom 同款），均衡中性
    pub fn one_dark() -> Self {
        Self {
            name: "one-dark",
            text: Color::Rgb(171, 178, 191),   // fg
            inactive: Color::Rgb(92, 99, 112),  // comment
            subtle: Color::Rgb(75, 82, 99),     // gutter
            border: Color::Rgb(45, 51, 64),
            accent: Color::Rgb(97, 175, 239),   // blue
            success: Color::Rgb(152, 195, 121), // green
            error: Color::Rgb(224, 108, 117),   // red
            warning: Color::Rgb(229, 192, 122), // yellow
            user_msg_bg: Color::Rgb(33, 37, 43),
            select_bg: Color::Rgb(50, 56, 70),
            select_fg: Color::Rgb(171, 178, 191),
            diff_added_bg: Color::Rgb(32, 45, 32),
            diff_deleted_bg: Color::Rgb(45, 30, 35),
        }
    }

    /// 按名称解析方案；未知名称回退 Tokyo Night（默认）
    pub fn from_name(name: &str) -> Self {
        match name.to_lowercase().as_str() {
            "catppuccin" | "catppuccin-mocha" | "mocha" => Self::catppuccin_mocha(),
            "nord" => Self::nord(),
            "gruvbox" | "gruvbox-dark" => Self::gruvbox_dark(),
            "one-dark" | "onedark" | "atom" => Self::one_dark(),
            _ => Self::fresh(),
        }
    }

    /// 全部内置方案名（`/theme` 列表用，顺序即展示顺序）
    pub fn names() -> &'static [&'static str] {
        &["fresh", "tokyo-night", "catppuccin-mocha", "nord", "gruvbox-dark", "one-dark"]
    }
}

// ─── 全局激活（运行时可切换）──────────────────────────────────

static CURRENT: OnceLock<RwLock<Theme>> = OnceLock::new();

fn current() -> RwLockReadGuard<'static, Theme> {
    CURRENT
        .get_or_init(|| RwLock::new(Theme::fresh()))
        .read()
        .unwrap()
}

/// 设置配色方案（启动时从 config 加载，或 `/theme` 命令运行时切换）
pub fn set(theme: Theme) {
    *CURRENT
        .get_or_init(|| RwLock::new(Theme::fresh()))
        .write()
        .unwrap() = theme;
}

/// 当前激活的方案名（`/theme` 列表标星用）
pub fn current_name() -> String {
    current().name.to_string()
}

// ─── 取色函数（渲染层调用，读锁无竞争时纳秒级）──────────────

pub fn text() -> Color { current().text }
pub fn inactive() -> Color { current().inactive }
pub fn subtle() -> Color { current().subtle }
pub fn border() -> Color { current().border }
pub fn accent() -> Color { current().accent }
pub fn success() -> Color { current().success }
pub fn error() -> Color { current().error }
pub fn warning() -> Color { current().warning }
pub fn user_msg_bg() -> Color { current().user_msg_bg }
pub fn select_bg() -> Color { current().select_bg }
pub fn select_fg() -> Color { current().select_fg }
pub fn diff_added_bg() -> Color { current().diff_added_bg }
pub fn diff_deleted_bg() -> Color { current().diff_deleted_bg }

// ── 权限模式色（footer mode chip / 输入符统一来源）──
// Wem 只有 bypass（全自动；deny/危险路径仍拦），红色提示"自动模式"

/// 权限模式 → 对应语义色（header mode chip / 输入符提示共用）
pub fn mode_color(mode: wem_core::agent::permission::PermissionMode) -> Color {
    use wem_core::agent::permission::PermissionMode;
    match mode {
        PermissionMode::Bypass => error(),
    }
}

/// 权限模式 → 短标签（header chip / 共用）
pub fn mode_label(mode: wem_core::agent::permission::PermissionMode) -> &'static str {
    use wem_core::agent::permission::PermissionMode;
    match mode {
        PermissionMode::Bypass => "bypass",
    }
}
