//! 键位提示的单一来源
//!
//! footer 右侧与各浮层底行以前各拼一份：符号体系那轮统一到了 ⌃⇧⌥⇥⏎，但
//! **内容**仍在分叉——同一个会话列表，footer 写「字符 过滤 / ⇥ 切范围」，
//! 浮层底行写「删除（输入过滤时为普通字符）」且多一条「Esc 关闭」。用户在同
//! 一屏看到两套说法，改一处也不会同步另一处。
//!
//! 现在提示按上下文在下面定义，取用方是：
//! - footer 右侧（按宽度取舍，放不下整条丢）
//! - 各浮层底行（全量显示）
//!
//! 例外：审批卡与提问卡是**卡片**，键位行里键带语义色（允许绿 / 拒绝红），
//! 它们保留自己的排版，但条目从这里取（`approval` / `question`）。

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::theme;
use crate::app::config_form::ConfigStage;
use crate::app::{App, AppPhase, AppView, Modal, ObserveTarget, OverlayKind};

/// 一条提示：键 + 说明
pub type Hint = (&'static str, &'static str);

// ─── 浮层（modal）────────────────────────────────────────────

const SESSION: &[Hint] = &[
    ("↑↓", "选择"),
    ("⏎", "恢复"),
    ("d", "删除"),
    ("字符", "过滤"),
    ("⇥", "切范围"),
    ("Esc", "关闭"),
];
/// 会话删除的确认态（首次 d 之后）：再按 d 才真删——删除不可恢复
const SESSION_CONFIRM: &[Hint] = &[("d", "确认删除"), ("其它键", "取消")];
const MODEL: &[Hint] = &[("↑↓", "选择"), ("⏎", "切换"), ("Esc", "关闭")];
const HELP: &[Hint] = &[("Esc/⏎/?", "关闭")];
const HISTORY: &[Hint] = &[
    ("↑↓", "选择"),
    ("⏎", "填入"),
    ("字符", "过滤"),
    ("Esc", "关闭"),
];
const REWIND: &[Hint] = &[("↑↓", "选择"), ("⏎", "撤销"), ("Esc", "关闭")];
const CONFIG_LIST: &[Hint] = &[
    ("↑↓", "选择"),
    ("⏎", "进入"),
    ("a", "新增"),
    ("d", "删除"),
    ("s", "保存"),
    ("Esc", "退出"),
];
pub(crate) const CONFIG_EDIT: &[Hint] = &[
    ("↑↓", "字段"),
    ("⏎", "编辑"),
    ("←→", "协议"),
    ("r", "拉取"),
    ("s", "保存"),
    ("d", "删模型"),
    ("Esc", "返回"),
];
const CONFIG_PICK: &[Hint] = &[
    ("↑↓", "选择"),
    ("⏎", "确定"),
    ("字符", "过滤"),
    ("Esc", "返回"),
];

/// 审批卡的键位（键带语义色，卡片自己排版，条目取自这里）。
/// 单独命名是为了让卡片按名字取，不靠下标
pub(crate) const APPROVAL_ALLOW: Hint = ("y/⏎", "允许一次");
pub(crate) const APPROVAL_ALWAYS_ALLOW: Hint = ("a", "始终允许");
pub(crate) const APPROVAL_ALWAYS_DENY: Hint = ("d", "始终拒绝");
pub(crate) const APPROVAL_DENY: Hint = ("n/Esc", "拒绝");
/// 展开 / 收起完整参数（安全审查要能看全待批原文）
pub(crate) const APPROVAL_FULL: Hint = ("⌃O", "完整参数");
pub(crate) const APPROVAL_ABORT: Hint = ("⌃C", "中止本轮");

pub(crate) const APPROVAL: &[Hint] = &[
    APPROVAL_ALLOW,
    APPROVAL_ALWAYS_ALLOW,
    APPROVAL_ALWAYS_DENY,
    APPROVAL_DENY,
    APPROVAL_FULL,
    APPROVAL_ABORT,
];

/// 提问卡
pub(crate) const QUESTION_SELECT: Hint = ("↑↓", "选择");
pub(crate) const QUESTION_CONFIRM: Hint = ("⏎", "确认");
/// Esc 的语义是整批放弃（不是跳过单题）——提示与行为对齐
pub(crate) const QUESTION_SKIP: Hint = ("Esc", "放弃作答");
/// 多题时的题间切换（←→ / ⇥⇧⇥）
pub(crate) const QUESTION_SWITCH: Hint = ("←→", "换题");
/// 多选题专用（面板按 multi_select 条件显示）
pub(crate) const QUESTION_TOGGLE: Hint = ("空格", "勾选");
/// 自由文本输入态（「其它…」）：左右移编辑、回车提交、Esc 回到选项
pub(crate) const QUESTION_EDIT: Hint = ("←→", "移动");
pub(crate) const QUESTION_SUBMIT: Hint = ("⏎", "提交");
pub(crate) const QUESTION_BACK: Hint = ("Esc", "返回");

pub(crate) const QUESTION: &[Hint] = &[QUESTION_SELECT, QUESTION_CONFIRM, QUESTION_SKIP];
/// 多选题的选择组（空格勾选）
const QUESTION_MULTI: &[Hint] = &[
    QUESTION_SELECT,
    QUESTION_TOGGLE,
    QUESTION_CONFIRM,
    QUESTION_SKIP,
];
/// 多题：补「换题」；多题 + 多选
const QUESTION_MANY: &[Hint] = &[
    QUESTION_SELECT,
    QUESTION_SWITCH,
    QUESTION_CONFIRM,
    QUESTION_SKIP,
];
const QUESTION_MULTI_MANY: &[Hint] = &[
    QUESTION_SELECT,
    QUESTION_TOGGLE,
    QUESTION_SWITCH,
    QUESTION_CONFIRM,
    QUESTION_SKIP,
];
/// 自由文本输入态的键位组
const QUESTION_EDIT_GROUP: &[Hint] = &[QUESTION_EDIT, QUESTION_SUBMIT, QUESTION_BACK];

/// 按当前模态取提示表——**「谁收键谁出提示」的唯一判据**。
///
/// 此前 footer 按「modal 是不是 Some」二分成 overlay/context，而 overlay 只
/// 按 picker.kind 查表：审批或提问挂起时 picker 没开、kind 是上一次浮层的
/// 残留值，于是安全对话框正下方显示的是会话列表的键位（「d 删除」在审批里
/// 实际是「始终拒绝」）。现在分派与按键路由读同一个 modal()
pub(crate) fn for_modal(app: &App) -> &'static [Hint] {
    match app.modal() {
        Some(Modal::Picker) => overlay(app),
        Some(Modal::Approval) => APPROVAL,
        Some(Modal::Question) => question(app),
        None => context(app),
    }
}

/// 提问面板的提示组：输入态给编辑组，选项态按「多选 / 多题」四选一
fn question(app: &App) -> &'static [Hint] {
    let Some(q) = app.agent.pending_question.as_ref() else {
        return QUESTION;
    };
    if q.typing {
        return QUESTION_EDIT_GROUP;
    }
    match (q.multi_select(), q.questions.len() > 1) {
        (true, true) => QUESTION_MULTI_MANY,
        (true, false) => QUESTION_MULTI,
        (false, true) => QUESTION_MANY,
        (false, false) => QUESTION,
    }
}

/// 浮层开着时的键位（浮层种类 + 配置表单的层）
pub(crate) fn overlay(app: &App) -> &'static [Hint] {
    match app.picker.kind {
        OverlayKind::Session => {
            if app.picker.confirm_delete {
                SESSION_CONFIRM
            } else {
                SESSION
            }
        }
        OverlayKind::Model => MODEL,
        OverlayKind::Help => HELP,
        OverlayKind::History => HISTORY,
        OverlayKind::Rewind => REWIND,
        OverlayKind::Config => match app.config_form.stage {
            ConfigStage::List => CONFIG_LIST,
            ConfigStage::Edit => CONFIG_EDIT,
            ConfigStage::PickModel | ConfigStage::PickDefault => CONFIG_PICK,
        },
    }
}

// ─── 常态上下文（无浮层）──────────────────────────────────────

const OBSERVE_VIEW: &[Hint] = &[
    ("⌃←→", "切换单元"),
    ("⌃X", "终止"),
    ("⇧↑↓", "滚动"),
    ("⌃C", "中断"),
];
const DOCS_EDIT: &[Hint] = &[("Esc", "保存"), ("⇥", "保存并回对话")];
const DOCS_STATUS: &[Hint] = &[("Esc", "清提示")];
const DOCS_BROWSE: &[Hint] = &[
    ("↑↓", "选择"),
    ("⏎", "打开"),
    ("?", "帮助"),
    ("⇥", "回对话"),
];
const IDLE_EMPTY: &[Hint] = &[
    ("?", "帮助"),
    ("/cmd", "命令"),
    ("⌃R", "历史"),
    ("⇥", "文档"),
    ("⇧↑↓", "滚动"),
];
// 忙时的中断键（⌃C）已提到状态行固定显示（footer），此处不再重复——核心中断
// 入口保持固定视觉位置，不随 hints 宽度被裁。排队时补「取回」入口
const BUSY_QUEUED: &[Hint] = &[("⌥↑", "取回排队")];
const BUSY: &[Hint] = &[];
const CANCELLING: &[Hint] = &[("⌃C", "强制退出等待")];

/// 当前上下文的键位（浮层开着时用 overlay）
pub(crate) fn context(app: &App) -> &'static [Hint] {
    // 观察视图（看子 agent / 任务）：提示切换与终止键，盖过常规提示
    if app.view == AppView::Chat && app.units.observe != ObserveTarget::Main {
        return OBSERVE_VIEW;
    }
    if app.view == AppView::Docs {
        return match app.docs.mode {
            crate::app::docs_state::DocsMode::Edit => DOCS_EDIT,
            crate::app::docs_state::DocsMode::Browse if !app.docs.status.is_empty() => DOCS_STATUS,
            crate::app::docs_state::DocsMode::Browse => DOCS_BROWSE,
        };
    }
    match app.phase {
        AppPhase::Idle if app.input.text.is_empty() => IDLE_EMPTY,
        AppPhase::Idle => &[],
        AppPhase::Thinking | AppPhase::Streaming | AppPhase::ExecutingTools => {
            if app.agent.queued_inputs.is_empty() {
                BUSY
            } else {
                BUSY_QUEUED
            }
        }
        // 等待审批 / 提问由 for_modal 先行分派（数据在则模态在，走不到这里）；
        // 留空作兜底——真走到这步说明状态漂移，宁可不提示也不给错键位
        AppPhase::WaitingPermission | AppPhase::WaitingQuestion => &[],
        AppPhase::Cancelling => CANCELLING,
    }
}

/// 渲染成一行（浮层底行用；footer 按自己的宽度取舍排版）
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 每个浮层都必须写清「怎么出去」：用户被困在浮层里是产品级事故
    #[test]
    fn every_overlay_documents_its_escape() {
        for (name, table) in [
            ("session", SESSION),
            ("model", MODEL),
            ("help", HELP),
            ("history", HISTORY),
            ("rewind", REWIND),
            ("config-list", CONFIG_LIST),
            ("config-edit", CONFIG_EDIT),
            ("config-pick", CONFIG_PICK),
        ] {
            assert!(
                table.iter().any(|(k, _)| k.contains("Esc")),
                "{name} 浮层没写怎么关"
            );
        }
    }

    /// 审批挂起时提示表按模态给（footer 曾借上次浮层的 kind 查成会话列表：
    /// 安全对话框下写着「d 删除」，而 d 的实际语义是「始终拒绝」）
    #[tokio::test]
    async fn modal_hints_follow_the_modal() {
        let mut app = crate::test_support::test_app().await;
        app.agent.pending_permission_ctx = Some(crate::app::PendingPermissionCtx::new(
            "shell_exec".into(),
            serde_json::json!({}),
            "需要确认".into(),
            wem_protocol::permission::DecisionReason::Default,
            vec![],
        ));
        let hints = for_modal(&app);
        assert!(
            hints.iter().any(|(k, _)| k.contains('y')),
            "应给审批键位: {hints:?}"
        );
        assert!(
            !hints.iter().any(|(k, _)| k.contains('⇥')),
            "不该是会话列表的键位: {hints:?}"
        );
    }

    /// 空闲给帮助入口、排队给取回入口、观察视图给终止入口、取消中给强制退出
    /// （卡住 / 找不到入口都是用户最先碰到的问题）。忙时的 ⌃C 中断键已移到状态行
    /// 固定显示（footer），不在 hints 里重复
    #[test]
    fn context_offers_escape_hatches() {
        assert!(IDLE_EMPTY.iter().any(|(k, _)| *k == "?"));
        assert!(BUSY_QUEUED.iter().any(|(k, _)| k.contains('↑')));
        assert!(OBSERVE_VIEW.iter().any(|(k, _)| k.contains('X')));
        assert!(CANCELLING.iter().any(|(k, _)| k.contains('C')));
    }
}
