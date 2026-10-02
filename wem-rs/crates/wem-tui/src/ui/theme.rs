//! 配色方案模块 —— 可切换的多主题系统
//!
//! 内置 6 套经典终端配色（终端 coding 场景流行方案）：
//! - Fresh（默认）— 清新薄荷青调，明亮活泼
//! - Tokyo Night — 深色蓝紫调，对比度高
//! - Catppuccin Mocha — 柔和温暖深色
//! - Nord — 冷色北欧极简
//! - Gruvbox Dark — 复古暖色
//! - One Dark — 经典 IDE 蓝（Atom）
//!
//! 切换方式：tui-state.json 里的主题名（启动时读取），或 /theme <名称> 命令
//! （运行时切换并写回）。TUI 不读 wem.json——那是 daemon 的配置文件
//!
//! 设计：
//! - Theme struct 持有全部语义色 + 方案名
//! - 全局 OnceLock<RwLock<Theme>> 激活当前方案（首次访问惰性初始化为默认）
//! - 渲染层通过 theme::text() 等函数取色（读锁，无竞争时纳秒级）
//! - set 写新方案（切换主题时调用，不在渲染热路径上）

use std::sync::{OnceLock, RwLock, RwLockReadGuard};

use ratatui::style::Color;

// ─── Theme 定义 ───────────────────────────────────────────────

/// 一套完整的语义化配色方案
#[derive(Clone)]
pub struct Theme {
    /// 方案标识名（/theme 列表标星、config 匹配用）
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
    /// 压在 accent 底色上的前景色（header 项目 chip / footer toast /
    /// 命令补全选中行 / 跳到底按钮）。accent 是亮色，用 select_fg 这类浅色
    /// 压在它上面只有 1.1–2.3:1（one-dark 上几乎看不清），得用深墨色
    pub on_accent: Color,
    /// header 面板背景（比终端背景亮一档，把状态栏从内容区浮出来）
    pub header_bg: Color,
    // Diff 着色
    pub diff_added_bg: Color,
    pub diff_deleted_bg: Color,
    /// 工具卡三档状态底色（待定 / 成功 / 失败；Pi 与 Codex 同款——整卡
    /// 底色编码状态，一眼扫出哪张卡在跑、哪张炸了）
    pub tool_pending_bg: Color,
    pub tool_success_bg: Color,
    pub tool_error_bg: Color,
    /// 代码块底色（中性 surface 色；此前借用 diff_added_bg——代码块与
    /// diff 新增行同色系，语义混淆）
    pub code_bg: Color,
}

impl Theme {
    /// Fresh — 清新薄荷调，明亮活泼（默认）
    pub fn fresh() -> Self {
        Self {
            name: "fresh",
            text: Color::Rgb(230, 232, 236),     // 纯净近白
            inactive: Color::Rgb(118, 125, 137), // 中性灰
            subtle: Color::Rgb(85, 92, 103),     // 深中性灰
            border: Color::Rgb(42, 46, 54),      // 深灰
            accent: Color::Rgb(88, 166, 255),    // 清爽蓝
            success: Color::Rgb(98, 210, 120),   // 明绿
            error: Color::Rgb(240, 95, 95),      // 标准红
            warning: Color::Rgb(232, 176, 78),   // 琥珀黄
            user_msg_bg: Color::Rgb(26, 28, 35), // 纯净深灰
            select_bg: Color::Rgb(56, 56, 56),   // 中性灰
            select_fg: Color::Rgb(230, 232, 236),
            on_accent: Color::Rgb(14, 19, 28),
            header_bg: Color::Rgb(30, 34, 44),
            diff_added_bg: Color::Rgb(22, 38, 28),
            diff_deleted_bg: Color::Rgb(42, 24, 26),
            tool_pending_bg: Color::Rgb(30, 33, 44),
            tool_success_bg: Color::Rgb(24, 38, 30),
            tool_error_bg: Color::Rgb(42, 26, 28),
            code_bg: Color::Rgb(30, 32, 38),
        }
    }

    /// Tokyo Night — 深色蓝紫调，终端 coding 经典
    pub fn tokyo_night() -> Self {
        Self {
            name: "tokyo-night",
            text: Color::Rgb(192, 202, 245),     // fg
            inactive: Color::Rgb(115, 122, 162), // subtext
            subtle: Color::Rgb(86, 95, 137),     // comment
            border: Color::Rgb(41, 46, 66),
            accent: Color::Rgb(122, 162, 247),  // blue
            success: Color::Rgb(158, 206, 106), // green
            error: Color::Rgb(247, 118, 142),   // red
            warning: Color::Rgb(224, 175, 104), // yellow
            user_msg_bg: Color::Rgb(26, 27, 38),
            select_bg: Color::Rgb(36, 40, 71),
            select_fg: Color::Rgb(192, 202, 245),
            on_accent: Color::Rgb(26, 27, 38),
            header_bg: Color::Rgb(36, 40, 59),
            diff_added_bg: Color::Rgb(26, 37, 32),
            diff_deleted_bg: Color::Rgb(43, 27, 32),
            tool_pending_bg: Color::Rgb(31, 34, 55),
            tool_success_bg: Color::Rgb(26, 42, 36),
            tool_error_bg: Color::Rgb(46, 29, 38),
            code_bg: Color::Rgb(33, 36, 52),
        }
    }

    /// Catppuccin Mocha — 柔和温暖深色，低饱和度
    pub fn catppuccin_mocha() -> Self {
        Self {
            name: "catppuccin-mocha",
            text: Color::Rgb(205, 214, 244),     // text
            inactive: Color::Rgb(148, 156, 164), // subtext0
            subtle: Color::Rgb(108, 112, 134),   // overlay0
            border: Color::Rgb(88, 91, 112),     // surface2
            accent: Color::Rgb(137, 180, 250),   // blue
            success: Color::Rgb(166, 227, 161),  // green
            error: Color::Rgb(243, 139, 168),    // red
            warning: Color::Rgb(249, 226, 175),  // yellow
            user_msg_bg: Color::Rgb(24, 24, 37), // mantle
            select_bg: Color::Rgb(49, 50, 68),   // surface0
            select_fg: Color::Rgb(205, 214, 244),
            on_accent: Color::Rgb(30, 30, 46),
            header_bg: Color::Rgb(36, 37, 54),
            diff_added_bg: Color::Rgb(30, 40, 35),
            diff_deleted_bg: Color::Rgb(45, 30, 38),
            tool_pending_bg: Color::Rgb(44, 42, 58),
            tool_success_bg: Color::Rgb(34, 48, 40),
            tool_error_bg: Color::Rgb(52, 34, 42),
            code_bg: Color::Rgb(40, 40, 50),
        }
    }

    /// Nord — 冷色北欧极简，冰蓝灰调
    pub fn nord() -> Self {
        Self {
            name: "nord",
            text: Color::Rgb(216, 222, 233),     // nord4
            inactive: Color::Rgb(143, 188, 187), // nord7 (frost dim)
            subtle: Color::Rgb(76, 86, 106),     // nord3
            border: Color::Rgb(46, 52, 64),      // nord0
            accent: Color::Rgb(129, 161, 193),   // nord9
            success: Color::Rgb(163, 190, 140),  // nord14
            error: Color::Rgb(191, 97, 106),     // nord11
            warning: Color::Rgb(235, 203, 139),  // nord13
            user_msg_bg: Color::Rgb(40, 45, 59),
            select_bg: Color::Rgb(46, 52, 64),
            select_fg: Color::Rgb(236, 239, 244),
            on_accent: Color::Rgb(36, 41, 51),
            header_bg: Color::Rgb(59, 66, 82),
            diff_added_bg: Color::Rgb(31, 45, 36),
            diff_deleted_bg: Color::Rgb(49, 32, 36),
            tool_pending_bg: Color::Rgb(50, 56, 68),
            tool_success_bg: Color::Rgb(44, 58, 52),
            tool_error_bg: Color::Rgb(56, 44, 50),
            code_bg: Color::Rgb(48, 52, 62),
        }
    }

    /// Gruvbox Dark — 复古暖色，高对比黄绿调
    pub fn gruvbox_dark() -> Self {
        Self {
            name: "gruvbox-dark",
            text: Color::Rgb(235, 219, 178),     // fg
            inactive: Color::Rgb(146, 131, 116), // gray
            subtle: Color::Rgb(102, 92, 84),     // bg4
            border: Color::Rgb(60, 56, 54),      // bg1
            accent: Color::Rgb(131, 165, 152),   // blue
            success: Color::Rgb(184, 187, 38),   // green
            error: Color::Rgb(251, 73, 52),      // red
            warning: Color::Rgb(250, 189, 47),   // yellow
            user_msg_bg: Color::Rgb(40, 40, 40),
            select_bg: Color::Rgb(60, 56, 54),
            select_fg: Color::Rgb(235, 219, 178),
            on_accent: Color::Rgb(40, 40, 40),
            header_bg: Color::Rgb(52, 49, 47),
            diff_added_bg: Color::Rgb(40, 50, 25),
            diff_deleted_bg: Color::Rgb(50, 30, 28),
            tool_pending_bg: Color::Rgb(52, 47, 38),
            tool_success_bg: Color::Rgb(48, 54, 36),
            tool_error_bg: Color::Rgb(58, 40, 36),
            code_bg: Color::Rgb(48, 45, 38),
        }
    }

    /// One Dark — 经典 IDE 蓝（Atom 同款），均衡中性
    pub fn one_dark() -> Self {
        Self {
            name: "one-dark",
            text: Color::Rgb(171, 178, 191),   // fg
            inactive: Color::Rgb(92, 99, 112), // comment
            subtle: Color::Rgb(75, 82, 99),    // gutter
            border: Color::Rgb(45, 51, 64),
            accent: Color::Rgb(97, 175, 239),   // blue
            success: Color::Rgb(152, 195, 121), // green
            error: Color::Rgb(224, 108, 117),   // red
            warning: Color::Rgb(229, 192, 122), // yellow
            user_msg_bg: Color::Rgb(33, 37, 43),
            select_bg: Color::Rgb(50, 56, 70),
            select_fg: Color::Rgb(171, 178, 191),
            on_accent: Color::Rgb(30, 34, 43),
            header_bg: Color::Rgb(40, 45, 56),
            diff_added_bg: Color::Rgb(32, 45, 32),
            diff_deleted_bg: Color::Rgb(45, 30, 35),
            tool_pending_bg: Color::Rgb(42, 46, 58),
            tool_success_bg: Color::Rgb(36, 50, 44),
            tool_error_bg: Color::Rgb(54, 38, 42),
            code_bg: Color::Rgb(40, 44, 52),
        }
    }

    /// 按名称解析方案；未知名称回退 fresh（默认）
    pub fn from_name(name: &str) -> Self {
        match name.to_lowercase().as_str() {
            "tokyo-night" | "tokyo" => Self::tokyo_night(),
            "catppuccin" | "catppuccin-mocha" | "mocha" => Self::catppuccin_mocha(),
            "nord" => Self::nord(),
            "gruvbox" | "gruvbox-dark" => Self::gruvbox_dark(),
            "one-dark" | "onedark" | "atom" => Self::one_dark(),
            _ => Self::fresh(),
        }
    }

    /// 全部内置方案名（/theme 列表用，顺序即展示顺序）
    pub fn names() -> &'static [&'static str] {
        &[
            "fresh",
            "tokyo-night",
            "catppuccin-mocha",
            "nord",
            "gruvbox-dark",
            "one-dark",
        ]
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

/// 设置配色方案（启动时从 config 加载，或 /theme 命令运行时切换）
pub fn set(theme: Theme) {
    *CURRENT
        .get_or_init(|| RwLock::new(Theme::fresh()))
        .write()
        .unwrap() = theme;
}

/// 当前激活的方案名（/theme 列表标星用）
pub fn current_name() -> String {
    current().name.to_string()
}

/// 主题名（静态引用版）：热路径键比较用，免 String 分配
pub fn current_name_static() -> &'static str {
    current().name
}

// ─── 取色函数（渲染层调用，读锁无竞争时纳秒级）──────────────

pub fn text() -> Color {
    current().text
}
pub fn inactive() -> Color {
    current().inactive
}
pub fn subtle() -> Color {
    current().subtle
}
pub fn border() -> Color {
    current().border
}
pub fn accent() -> Color {
    current().accent
}
pub fn success() -> Color {
    current().success
}
pub fn error() -> Color {
    current().error
}
pub fn warning() -> Color {
    current().warning
}
pub fn user_msg_bg() -> Color {
    current().user_msg_bg
}
pub fn select_bg() -> Color {
    current().select_bg
}
pub fn select_fg() -> Color {
    current().select_fg
}
pub fn on_accent() -> Color {
    current().on_accent
}
pub fn header_bg() -> Color {
    current().header_bg
}
pub fn diff_added_bg() -> Color {
    current().diff_added_bg
}
pub fn diff_deleted_bg() -> Color {
    current().diff_deleted_bg
}
pub fn tool_pending_bg() -> Color {
    current().tool_pending_bg
}
pub fn tool_success_bg() -> Color {
    current().tool_success_bg
}
pub fn tool_error_bg() -> Color {
    current().tool_error_bg
}
pub fn code_bg() -> Color {
    current().code_bg
}

#[cfg(test)]
mod tests {
    use super::*;

    /// names() 列出的每个主题都必须经 from_name 可达（曾经 tokyo-night
    /// 挂在列表里但查找分支缺失，选了静默回退 fresh）
    #[test]
    fn every_listed_theme_is_reachable() {
        for n in Theme::names() {
            let t = Theme::from_name(n);
            assert_eq!(
                t.name, *n,
                "names() 列出 {n}，from_name 解析成了 {}",
                t.name
            );
        }
    }

    /// 压在 accent 底上的前景必须够亮够暗（WCAG 对比度 ≥ 4.5）：
    /// 此前四处 chip/按钮拿 select_fg 压在 accent 上，最差的 one-dark
    /// 只有 1.1:1，选中行几乎看不清
    #[test]
    fn on_accent_contrast_is_readable() {
        for n in Theme::names() {
            let t = Theme::from_name(n);
            let ratio = contrast_ratio(t.on_accent, t.accent);
            assert!(ratio >= 4.5, "{n}: on_accent/accent 对比度只有 {ratio:.2}");
        }
    }

    /// WCAG 相对亮度对比度（(L1+0.05)/(L2+0.05)）
    fn contrast_ratio(a: Color, b: Color) -> f64 {
        let (l1, l2) = (luminance(a), luminance(b));
        let (hi, lo) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn luminance(c: Color) -> f64 {
        let Color::Rgb(r, g, b) = c else { return 0.0 };
        let f = |v: u8| {
            let s = v as f64 / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b)
    }
}
