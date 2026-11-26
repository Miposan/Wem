//! 键位提示的单一来源
//!
//! 各浮层底行与审批、提问卡片共用一份键位文案，避免同一操作在两处写法不同。
//!
//! 取用方是各浮层底行，以及自己排版的审批卡和提问卡。
//!
//! 例外：审批卡与提问卡是卡片，键位行里键带语义色（允许绿 / 拒绝红），
//! 它们保留自己的排版，但条目从这里取（approval / question）。

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::app::overlay::config_form::ConfigStage;
use crate::app::{App, OverlayKind};
use crate::ui::base::theme;

/// 一条提示：键 + 说明
pub type Hint = (&'static str, &'static str);

// ─── 浮层（modal）────────────────────────────────────────────

const MODEL: &[Hint] = &[("↑↓", "选择"), ("Enter", "切换"), ("Esc", "关闭")];
/// 帮助页自己排版（内容会超屏、要与「… 还有更多」同排一行），条目取这一条
pub(crate) const HELP: &[Hint] = &[("Esc/Enter/?", "关闭")];
const HISTORY: &[Hint] = &[
    ("↑↓", "选择"),
    ("Enter", "填入"),
    ("字符", "过滤"),
    ("Esc", "关闭"),
];
const REWIND: &[Hint] = &[("↑↓", "选择"), ("Enter", "撤销"), ("Esc", "关闭")];
const CONTEXT: &[Hint] = &[
    ("Tab", "切换"),
    ("↑↓", "滚动"),
    ("PgUp/PgDn", "翻页"),
    ("r", "刷新"),
    ("c", "压缩"),
    ("b", "回退"),
    ("x", "清空"),
    ("Esc", "返回"),
];
const CONFIG_LIST: &[Hint] = &[
    ("↑↓", "选择"),
    ("Enter", "进入"),
    ("a", "新增"),
    ("d", "删除（按两下）"),
    ("r", "刷 MCP"),
    ("s", "保存"),
    ("Esc", "退出"),
];
const CONFIG_EDIT: &[Hint] = &[
    ("↑↓", "字段"),
    ("Enter", "编辑"),
    ("←→", "协议"),
    ("r", "拉取"),
    ("s", "保存"),
    ("d", "删模型"),
    ("Esc", "返回"),
];
const CONFIG_MCP_EDIT: &[Hint] = &[
    ("↑↓", "字段"),
    ("Enter", "编辑"),
    ("←→", "形态"),
    ("a", "加一行"),
    ("s", "保存"),
    ("d", "删行"),
    ("Esc", "返回"),
];
/// 密文行的说明（键位行末尾追加）：值已被 daemon 打码，这一行的 Enter 有非
/// 默认语义——不输入就是保持旧值。不说清楚，用户只能靠试
const MASKED_ROW_NOTE: &str = "值已打码：输入新值回车替换，直接回车保持不变";
const CONFIG_PICK: &[Hint] = &[
    ("↑↓", "选择"),
    ("Enter", "确定"),
    ("字符", "过滤"),
    ("Esc", "返回"),
];

/// 审批卡的键位（键带语义色，卡片自己排版，条目取自这里）。
/// 单独命名是为了让卡片按名字取，不靠下标
pub(crate) const APPROVAL_ALLOW: Hint = ("y/Enter", "允许一次");
pub(crate) const APPROVAL_ALWAYS_ALLOW: Hint = ("a", "始终允许");
pub(crate) const APPROVAL_ALWAYS_DENY: Hint = ("d", "始终拒绝");
pub(crate) const APPROVAL_DENY: Hint = ("n/Esc", "拒绝");
/// 展开 / 收起完整参数（安全审查要能看全待批原文）
pub(crate) const APPROVAL_FULL: Hint = ("Ctrl+O", "完整参数");
pub(crate) const APPROVAL_ABORT: Hint = ("Ctrl+C", "中止本轮");

/// 提问卡
pub(crate) const QUESTION_SELECT: Hint = ("↑↓", "选择");
pub(crate) const QUESTION_CONFIRM: Hint = ("Enter", "确认");
/// Esc 的语义是整批放弃（不是跳过单题）——提示与行为对齐
pub(crate) const QUESTION_SKIP: Hint = ("Esc", "放弃作答");
/// 多题时的题间切换（←→ / TabShift+Tab）
pub(crate) const QUESTION_SWITCH: Hint = ("←→", "换题");
/// 多选题专用（面板按 multi_select 条件显示）
pub(crate) const QUESTION_TOGGLE: Hint = ("空格", "勾选");
/// 自由文本输入态（「其它…」）：左右移编辑、回车提交、Esc 回到选项
pub(crate) const QUESTION_EDIT: Hint = ("←→", "移动");
pub(crate) const QUESTION_SUBMIT: Hint = ("Enter", "提交");
pub(crate) const QUESTION_BACK: Hint = ("Esc", "返回");

/// 浮层开着时的键位（浮层种类 + 配置表单的层）
pub(crate) fn overlay(app: &App) -> &'static [Hint] {
    match app.picker.kind {
        OverlayKind::Model => MODEL,
        OverlayKind::Help => HELP,
        OverlayKind::History => HISTORY,
        OverlayKind::Rewind => REWIND,
        OverlayKind::Config => match app.config_form.stage {
            ConfigStage::List => CONFIG_LIST,
            ConfigStage::Edit => CONFIG_EDIT,
            ConfigStage::McpEdit => CONFIG_MCP_EDIT,
            ConfigStage::PickModel | ConfigStage::PickMcpShape | ConfigStage::PickDefault => {
                CONFIG_PICK
            }
        },
    }
}

pub(crate) fn context() -> &'static [Hint] {
    CONTEXT
}

/// 渲染成一行（浮层底行用）
pub(crate) fn line(hints: &[Hint]) -> Line<'static> {
    let mut spans: Vec<Span> = vec![Span::raw(" ")];
    for (i, (key, desc)) in hints.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(
            *key,
            Style::default()
                .fg(theme::subtle())
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!(" {desc}"),
            Style::default().fg(theme::subtle()),
        ));
    }
    Line::from(spans)
}

/// 键位条目 → span 序列（间距比底行宽一档，表单页字段多、条目挤在一起难认）
fn hint_spans(hints: &[Hint], dirty: bool) -> Vec<Span<'static>> {
    let mut spans: Vec<Span> = vec![Span::raw(" ")];
    for (i, (key, desc)) in hints.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        let style = if dirty && matches!(*key, "s" | "r") {
            Style::default()
                .fg(theme::accent())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::subtle())
        };
        spans.push(Span::styled(*key, style));
        spans.push(Span::styled(
            format!(" {desc}"),
            Style::default().fg(theme::subtle()),
        ));
    }
    spans
}

/// 编辑页的键位行：有未保存改动时把「保存 / 拉取」这类主操作加粗强调——
/// 表单里改过东西却没保存，是最容易白干的一类操作。条目仍取自同一张表
pub(crate) fn edit_line(hints: &[Hint], dirty: bool) -> Line<'static> {
    Line::from(hint_spans(hints, dirty))
}

/// MCP 编辑页的键位行：光标停在被 daemon 打码的密文行上时，末尾追加一句
/// 这一行 Enter 的含义（见 MASKED_ROW_NOTE）
pub(crate) fn mcp_edit_line(hints: &[Hint], dirty: bool, masked: bool) -> Line<'static> {
    let mut spans = hint_spans(hints, dirty);
    if masked {
        spans.push(Span::styled(
            format!("   {MASKED_ROW_NOTE}"),
            Style::default().fg(theme::warning()),
        ));
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 每个浮层都必须写清「怎么出去」：用户被困在浮层里是产品级事故
    #[test]
    fn every_overlay_documents_its_escape() {
        for (name, table) in [
            ("model", MODEL),
            ("help", HELP),
            ("history", HISTORY),
            ("rewind", REWIND),
            ("context", CONTEXT),
            ("config-list", CONFIG_LIST),
            ("config-edit", CONFIG_EDIT),
            ("config-mcp-edit", CONFIG_MCP_EDIT),
            ("config-pick", CONFIG_PICK),
        ] {
            assert!(
                table.iter().any(|(k, _)| k.contains("Esc")),
                "{name} 浮层没写怎么关"
            );
        }
    }
}
