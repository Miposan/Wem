//! AgentComm — Agent 通信状态（WS client/session/event/pending）
//!
//! 持有 daemon 连接、当前 session、event receiver、以及所有 pending 标记
//! （handle_key 是 sync，tick 异步消耗 pending）。

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::broadcast;

use wem_protocol::wire::agent::event::AgentEvent;

use crate::app::input::{
    byte_at_display_width, char_end_at, char_start_before, display_col, visual_row_of, wrap_rows,
};
use crate::daemon_api::DaemonApi;

/// 待审批的权限请求上下文（供 CLI 渲染 y/a/n 提示）
#[derive(Debug, Clone)]
pub struct PendingPermissionCtx {
    /// PermissionRequired 事件里的全局唯一审批 id；回执必须原样带回
    pub approval_id: String,
    /// 工具名（事件字段直取，不再从说明文案里解析）
    pub tool_name: String,
    /// 调用参数（卡片里渲染 command / path 等关键字段——用户盲批的最小信息）
    pub args: serde_json::Value,
    pub message: String,
    /// 引擎为什么问（规则命中 / 安全检查 / 无规则兜底）：风险标注由它派生，
    /// 客户端不按参数名自己猜
    pub reason: wem_protocol::wire::agent::permission::DecisionReason,
    pub suggestions: Vec<wem_protocol::wire::agent::permission::RuleUpdate>,
    /// 卡片弹出时刻：最初一小段窗口（APPROVAL_GRACE）忽略按键——用户打字
    /// 途中的回车不该被当成「允许高危操作」。人的按键间隔 50-150ms，残留
    /// 击键不能算「用户已交互」（Claude Code 有同款窗口）
    pub shown_at: Instant,
    /// 查看完整参数（Ctrl+O）：卡片默认截到卡宽，展开后按卡宽折行铺开全文——
    /// 安全审查要能看到待批的原始命令，不能只给几十列
    pub expanded: bool,
}

impl PendingPermissionCtx {
    pub fn new(
        tool_name: String,
        args: serde_json::Value,
        message: String,
        reason: wem_protocol::wire::agent::permission::DecisionReason,
        suggestions: Vec<wem_protocol::wire::agent::permission::RuleUpdate>,
    ) -> Self {
        Self::with_approval_id(String::new(), tool_name, args, message, reason, suggestions)
    }

    /// 由 PermissionRequired 事件构造：保留 approval_id 供回执精确路由。
    pub fn with_approval_id(
        approval_id: String,
        tool_name: String,
        args: serde_json::Value,
        message: String,
        reason: wem_protocol::wire::agent::permission::DecisionReason,
        suggestions: Vec<wem_protocol::wire::agent::permission::RuleUpdate>,
    ) -> Self {
        Self {
            approval_id,
            tool_name,
            args,
            message,
            reason,
            suggestions,
            shown_at: Instant::now(),
            expanded: false,
        }
    }
}

/// 「其它…」自由文本的编辑位：文本 + 光标（字节偏移，恒在字符边界上）。
///
/// 提问面板里的自由文本不再是「只能追加 + 退格的尾巴」，而是一个能左右移动、
/// 中间插入、Delete 的输入位——与主输入框（InputState）同一套字符边界 / 显示
/// 列的语义（折行走 input::wrap_rows，移动走 input 的原语），保证两个输入场
/// 的手感一致。跨行移动（↑/↓）用 wrap_w 折行——由渲染层每帧回写。
#[derive(Debug, Clone, Default)]
pub struct FreeText {
    pub text: String,
    /// 光标字节偏移（0..=text.len()，恒在字符边界）
    pub cursor: usize,
    /// 折行宽度（内容列数）；0 = 不折行（未渲染时退化单行）
    pub wrap_w: usize,
}

impl FreeText {
    pub fn new() -> Self {
        Self::default()
    }

    /// 当前折行结果（wrap_w 为 0 时退化成单行）
    fn rows(&self) -> Vec<(usize, usize)> {
        wrap_rows(&self.text, self.wrap_w)
    }

    /// 折行分段（字节区间）——渲染逐段画、布局数行数，与编辑导航共用一份折行
    pub fn segments(&self) -> Vec<(usize, usize)> {
        self.rows()
    }

    /// 光标所在（段号，段内显示列）——渲染落真实光标用
    pub fn cursor_cell(&self) -> (usize, usize) {
        let rows = self.rows();
        let cur = visual_row_of(&rows, self.cursor);
        (cur, display_col(&self.text, rows[cur], self.cursor))
    }

    /// 在光标处插入一个字符，光标移到其后
    pub fn insert_char(&mut self, c: char) {
        self.text.insert(self.cursor, c);
        self.cursor = char_end_at(&self.text, self.cursor);
    }

    /// 左移一个字符
    pub fn move_left(&mut self) {
        if self.cursor > 0 {
            self.cursor = char_start_before(&self.text, self.cursor);
        }
    }

    /// 右移一个字符
    pub fn move_right(&mut self) {
        if self.cursor < self.text.len() {
            self.cursor = char_end_at(&self.text, self.cursor);
        }
    }

    /// Home：当前视觉行行首（与主输入框的 move_home 同一语义）
    pub fn move_home(&mut self) {
        let rows = self.rows();
        let cur = visual_row_of(&rows, self.cursor);
        self.cursor = rows[cur].0;
    }

    /// End：当前视觉行行尾
    pub fn move_end(&mut self) {
        let rows = self.rows();
        let cur = visual_row_of(&rows, self.cursor);
        self.cursor = rows[cur].1;
    }

    /// 光标移到整段末尾（进入输入态时把焦点放到尾部——接着打字就是追加）
    pub fn move_to_end(&mut self) {
        self.cursor = self.text.len();
    }

    /// 上移一个视觉行（保持显示列，钳到行尾）；已在首视觉行返回 false
    pub fn move_up(&mut self) -> bool {
        let rows = self.rows();
        let cur = visual_row_of(&rows, self.cursor);
        if cur == 0 {
            return false;
        }
        let col = display_col(&self.text, rows[cur], self.cursor);
        let (start, end) = rows[cur - 1];
        self.cursor = byte_at_display_width(&self.text, start, end, col);
        true
    }

    /// 下移一个视觉行（保持显示列，钳到行尾）；已在末视觉行返回 false
    pub fn move_down(&mut self) -> bool {
        let rows = self.rows();
        let cur = visual_row_of(&rows, self.cursor);
        if cur + 1 >= rows.len() {
            return false;
        }
        let col = display_col(&self.text, rows[cur], self.cursor);
        let (start, end) = rows[cur + 1];
        self.cursor = byte_at_display_width(&self.text, start, end, col);
        true
    }

    /// Backspace：删光标前一个字符（已在行首无操作）
    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            let prev = char_start_before(&self.text, self.cursor);
            self.text.replace_range(prev..self.cursor, "");
            self.cursor = prev;
        }
    }

    /// Delete：删光标处字符（已在行尾无操作）
    pub fn delete(&mut self) {
        if self.cursor < self.text.len() {
            let next = char_end_at(&self.text, self.cursor);
            self.text.replace_range(self.cursor..next, "");
        }
    }

    /// 是否为空（空白也算空——空答案不该提交）
    pub fn is_blank(&self) -> bool {
        self.text.trim().is_empty()
    }
}

/// 待回答的提问（ask_user；浮层逐题选择，最后一题确认后整批提交）
///
/// 这个结构同时是提问面板的唯一事实源：面板显不显示、输入框让不让位、
/// 按键归谁、底行给什么提示，全部读它有没有、处在哪个阶段——不再由 phase
/// 另记一份（两份判据曾漂移出「phase 说在提问、面板与输入框却都是空的」的
/// 死态：提交时先把 ctx 清掉、发送失败又只写回 phase）
#[derive(Debug, Clone)]
pub struct PendingQuestionCtx {
    pub questions: Vec<wem_protocol::wire::agent::event::UserQuestion>,
    /// 当前题号
    pub current: usize,
    /// 当前题内的光标：0..=options.len()。== options.len() 是客户端自动追加的
    /// 「其它…」项（自由文本）
    pub cursor: usize,
    /// 每题选中的选项索引（多选可多个；「其它」不在其中，见 custom）
    pub selected: Vec<Vec<usize>>,
    /// 每题的「其它」自由文本编辑位（None = 未用「其它」）
    pub custom: Vec<Option<FreeText>>,
    /// 正在输入「其它」自由文本（焦点在文本框）
    pub typing: bool,
    /// 非阻塞自动解决窗口（毫秒）；到点未答则按下标 0（推荐项）自动提交
    pub auto_resolution_ms: Option<u64>,
    /// 自动解决的截止时刻（创建时记；用 Instant 便于 tick 比较）
    pub auto_resolve_at: Option<Instant>,
    /// 用户已有任何交互 → 暂停自动解决（对标 Codex 的 snooze）
    pub interacted: bool,
    /// 已作答、待发送（Some = 用户已决策，tick 消费发送）。**答案落在这里而不是
    /// 清掉 ctx**：发送失败时把标记去掉就回到作答态（面板与答案都还在，用户
    /// 可再提交），成功才清整个 ctx——「已作答待发送」与「答题中」共用一个
    /// 数据，面板的存续跟着它走
    pub submitted: Option<QuestionAnswer>,
    /// 最后一题按过一次 Enter：答案已锁定，再按一次才发出去。误发一次整个提问
    /// 就作废了（实际发生过），多按一键是便宜的保险；任何其它交互都撤销它
    pub confirm_armed: bool,
}

impl PendingQuestionCtx {
    /// 由会话快照恢复（断线 / 滞后 / TUI 重启后事件已经丢了，挂起的提问
    /// 只剩快照这一个来源）。快照只记「问了什么、自动解决窗口多长」——
    /// 现场一律回到题目起点：用户尚未作答的部分本来就没有记录可言
    pub fn from_snapshot(
        questions: Vec<wem_protocol::wire::agent::event::UserQuestion>,
        auto_resolution_ms: Option<u64>,
    ) -> Self {
        let n = questions.len();
        Self {
            questions,
            current: 0,
            cursor: 0,
            selected: vec![Vec::new(); n],
            custom: vec![None; n],
            typing: false,
            auto_resolution_ms,
            // 截止时刻从重建这一刻起算：原起点没进快照，早就算不准了
            auto_resolve_at: auto_resolution_ms
                .map(|ms| Instant::now() + Duration::from_millis(ms)),
            interacted: false,
            submitted: None,
            confirm_armed: false,
        }
    }

    /// 当前题的「其它」项下标（= 选项数）
    pub fn other_index(&self) -> usize {
        self.questions
            .get(self.current)
            .map(|q| q.options.len())
            .unwrap_or(0)
    }

    /// 当前题是否多选
    pub fn multi_select(&self) -> bool {
        self.questions
            .get(self.current)
            .is_some_and(|q| q.multi_select)
    }

    /// 整批答案（按 id 映射；空题为未答）
    pub fn build_answers(&self) -> Vec<wem_protocol::wire::agent::event::QuestionAnswer> {
        self.questions
            .iter()
            .enumerate()
            .map(|(i, q)| wem_protocol::wire::agent::event::QuestionAnswer {
                id: q.id.clone(),
                selected: self.selected.get(i).cloned().unwrap_or_default(),
                custom: self.custom_text(i),
            })
            .collect()
    }

    /// 第 i 题的「其它」自由文本（None = 未用；取顶层 text，丢弃光标）
    fn custom_text(&self, i: usize) -> Option<String> {
        self.custom
            .get(i)
            .and_then(|c| c.as_ref())
            .map(|f| f.text.clone())
    }

    /// 自动解决：给每道尚无答案的题按下标 0（推荐项）填上，返回整批答案
    pub fn auto_resolve_answers(&self) -> Vec<wem_protocol::wire::agent::event::QuestionAnswer> {
        self.questions
            .iter()
            .enumerate()
            .map(|(i, q)| {
                let selected = self.selected.get(i).cloned().unwrap_or_default();
                let custom = self.custom_text(i);
                let answered = !selected.is_empty() || custom.is_some();
                wem_protocol::wire::agent::event::QuestionAnswer {
                    id: q.id.clone(),
                    selected: if answered { selected } else { vec![0] },
                    custom,
                }
            })
            .collect()
    }

    /// 未答题数（含当前题）：既没选项也没「其它」文本的题。面板标题与
    /// 「再次提交」键位行都报它；自动解决也按同一判据决定哪题要填推荐项
    pub fn unanswered_count(&self) -> usize {
        (0..self.questions.len())
            .filter(|&i| {
                self.selected.get(i).is_none_or(|s| s.is_empty())
                    && self.custom.get(i).is_none_or(|c| c.is_none())
            })
            .count()
    }
}

/// 提问的提交结果（按键 / 自动解决置位，提交时发给 daemon）。
/// 三态与 QuestionResolution 一一对应——超时按推荐项继续不是用户的决定，
/// 不能混进「用户作答」那一态
#[derive(Debug, Clone)]
pub enum QuestionAnswer {
    /// 用户作答
    Picked(Vec<wem_protocol::wire::agent::event::QuestionAnswer>),
    /// 超时：按推荐项继续（答案里有内容，但结束原因不是用户决定的）
    Auto(Vec<wem_protocol::wire::agent::event::QuestionAnswer>),
    /// 用户放弃
    Dismissed,
}

impl PendingPermissionCtx {
    /// 提取建议规则（引擎为所有 Ask 生成）：a 键落为 allow、d 键落为 deny——
    /// 同一规则值，用户按键决定方向
    pub fn suggested_rule(&self) -> Option<wem_protocol::wire::agent::permission::RuleValue> {
        use wem_protocol::wire::agent::permission::{Behavior, RuleUpdate};
        for s in &self.suggestions {
            if let RuleUpdate::AddRules {
                behavior, rules, ..
            } = s
                && *behavior == Behavior::Allow
                && !rules.is_empty()
            {
                return Some(rules[0].clone());
            }
        }
        None
    }
}

/// 待发送的输入：目标 + 文本。输入框回车把草稿交给它，tick 消费落到 WS。
/// 目标是输入栏当前跟的视图——观察子 agent 时发给它，否则发给主 agent
#[derive(Debug, Clone)]
pub struct Outgoing {
    /// None = 主 agent；Some(agent) = 子 agent（id 或名字）
    pub agent: Option<String>,
    pub text: String,
}

/// 排队中的一条输入。来源与档位由服务端在 InputQueued 事件里给出——
/// 排队区据此说明「这是什么、什么时候生效」，撤回只对用户输入开放
#[derive(Debug, Clone)]
pub struct QueuedInput {
    pub id: String,
    pub text: String,
    pub source: wem_protocol::wire::agent::run::InboundSource,
    pub delivery: wem_protocol::wire::agent::run::DeliveryMode,
}

impl Outgoing {
    /// 发给主 agent
    pub fn to_main(text: String) -> Self {
        Self { agent: None, text }
    }

    /// 发给指定子 agent
    pub fn to_sub(agent: String, text: String) -> Self {
        Self {
            agent: Some(agent),
            text,
        }
    }
}

pub struct AgentComm {
    pub client: Arc<dyn DaemonApi>,
    pub models: Vec<String>,
    pub session_id: String,
    /// 主 agent 事件订阅（启动即订、常驻不释放——后台任务完成等异步通知在
    /// 空闲时也要收；事件按会话 focus 过滤，切会话无需重订阅）
    pub rx: Option<broadcast::Receiver<AgentEvent>>,
    /// 子 agent 实时事件流（agent_id → 事件；App::new 订阅，常驻不失效）
    pub sub_rx: Option<broadcast::Receiver<(String, AgentEvent)>>,
    /// roster 推送（session_id → 名册；执行单元条数据源；App::new 订阅）
    pub roster_rx:
        Option<broadcast::Receiver<(String, wem_protocol::wire::agent::session::SessionRoster)>>,

    /// 审批事件留下的界面上下文；回执本身由异步总线立即提交。
    pub pending_permission_ctx: Option<PendingPermissionCtx>,
    /// 待回答的提问（浮层状态；key_handling 推进，最后一题确认后整批提交）。
    /// 已作答待发送的状态在它自己的 submitted 字段里——同一份数据承载
    /// 「答题中 / 已答待发」两个阶段，面板的存续不另设判据
    pub pending_question: Option<PendingQuestionCtx>,
    pub cancel_started: Option<Instant>,
    /// 排队中的输入（InputQueued/InputClaimed 事件维护）——
    /// Alt+↑ 逐条撤回编辑；只有用户输入可撤回（机器事件没有「取回」语义）
    pub queued_inputs: Vec<QueuedInput>,
    /// 连接失联起始时刻（loop 进行中断联超过阈值即放弃等待，防永久卡住）
    pub disconnected_since: Option<Instant>,
    /// 连接恢复后需要重新拉取原子快照。
    pub resync_needed: bool,
    /// 空白对话里已经敲下的第一句话：会话建好、订上之后把它发出去
    pub pending_prompt: Option<String>,
}

impl AgentComm {
    pub fn new(client: Arc<dyn DaemonApi>, models: Vec<String>, session_id: String) -> Self {
        // 三条事件流一次性订阅（broadcast receiver 常驻，不随 loop 重建）。
        // 主事件流必须在这里订上：空闲期的系统通知 / 用量 / 待审批不经过
        // 「用户先发一条消息」，等 ChatStarted 才订阅就会整段收不到
        let rx = client.subscribe_events();
        let sub_rx = client.subscribe_sub_events();
        let roster_rx = client.subscribe_roster();
        Self {
            client,
            models,
            session_id,
            rx: Some(rx),
            sub_rx: Some(sub_rx),
            roster_rx: Some(roster_rx),
            pending_permission_ctx: None,
            pending_question: None,
            cancel_started: None,
            queued_inputs: Vec::new(),
            disconnected_since: None,
            resync_needed: false,
            pending_prompt: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wem_protocol::wire::agent::event::{QuestionOption, UserQuestion};

    fn q(id: &str, n_opts: usize, multi: bool) -> UserQuestion {
        UserQuestion {
            id: id.into(),
            header: id.into(),
            question: format!("{id}?"),
            detail: None,
            options: (0..n_opts)
                .map(|i| QuestionOption {
                    label: format!("o{i}"),
                    description: String::new(),
                })
                .collect(),
            multi_select: multi,
        }
    }

    fn ctx() -> PendingQuestionCtx {
        PendingQuestionCtx {
            questions: vec![q("a", 2, false), q("b", 3, true)],
            current: 0,
            cursor: 0,
            selected: vec![Vec::new(), Vec::new()],
            custom: vec![None, None],
            typing: false,
            auto_resolution_ms: None,
            auto_resolve_at: None,
            interacted: false,
            submitted: None,
            confirm_armed: false,
        }
    }

    /// 回执按 id 映射回问题（不是按下标）——跳题 / 部分回答不错位
    #[test]
    fn build_answers_maps_by_id() {
        let mut c = ctx();
        c.selected[0] = vec![1];
        c.custom[1] = Some(FreeText {
            text: "自定义".into(),
            cursor: "自定义".len(),
            wrap_w: 0,
        });
        let a = c.build_answers();
        assert_eq!(a[0].id, "a");
        assert_eq!(a[0].selected, vec![1]);
        assert_eq!(a[0].custom, None);
        assert_eq!(a[1].id, "b");
        assert_eq!(a[1].custom.as_deref(), Some("自定义"));
    }

    /// 自动解决：已答的题保留，未答的题按下标 0（推荐项）填上
    #[test]
    fn auto_resolve_fills_recommended() {
        let mut c = ctx();
        c.selected[0] = vec![1];
        let a = c.auto_resolve_answers();
        assert_eq!(a[0].selected, vec![1], "已答保留");
        assert_eq!(a[1].selected, vec![0], "未答按下标 0 填");
    }

    /// 未答题数：「没选项也没「其它」文本」才算——用了「其它」就不再需要推荐项
    #[test]
    fn unanswered_counts_only_empty_questions() {
        let mut c = ctx();
        assert_eq!(c.unanswered_count(), 2, "两题都空");
        c.selected[0] = vec![1];
        assert_eq!(c.unanswered_count(), 1, "选了一项就不再算未答");
        c.custom[1] = Some(FreeText::new());
        assert_eq!(c.unanswered_count(), 0, "「其它」文本也是答案");
    }

    /// 「其它」项的下标 = 选项数（客户端自动追加，模型不写）
    #[test]
    fn other_index_is_options_len() {
        assert_eq!(ctx().other_index(), 2, "a 题 2 选项 → 「其它」下标 2");
    }

    // ─── 启动即订阅 ────────────────────────────────────────

    /// 三条事件流在 AgentComm 构造时就订上：主事件流等「用户先发一条消息」
    /// 才订，接续 / 重启后的待审批、收尾、系统通知、用量整段都收不到
    #[tokio::test]
    async fn event_streams_subscribed_at_startup() {
        let app = crate::test_support::test_app().await;
        assert!(app.agent.rx.is_some(), "主事件流启动即就绪");
        assert!(app.agent.sub_rx.is_some(), "子 agent 流启动即就绪");
        assert!(app.agent.roster_rx.is_some(), "roster 推送启动即就绪");
    }

    // ─── FreeText 编辑（「其它」自由文本的光标编辑）────────────

    /// 以文本建（光标置尾），便于测试
    fn ft(text: &str, wrap_w: usize) -> FreeText {
        let mut f = FreeText::new();
        f.text = text.into();
        f.move_to_end();
        f.wrap_w = wrap_w;
        f
    }

    /// 中间插入 / 左右移 / Home / End / Backspace / Delete 都按字符走
    #[test]
    fn free_text_edits_at_cursor() {
        let mut f = ft("abc", 0);
        assert_eq!(f.cursor, 3, "建时光标在尾");
        f.move_left();
        f.move_left();
        assert_eq!(f.cursor, 1);
        f.insert_char('X'); // 光标处插入
        assert_eq!(f.text, "aXbc");
        assert_eq!(f.cursor, 2);
        f.delete(); // 删光标处 'b'
        assert_eq!(f.text, "aXc");
        f.backspace(); // 删光标前 'X'
        assert_eq!(f.text, "ac");
        assert_eq!(f.cursor, 1);
        f.move_home();
        assert_eq!(f.cursor, 0);
        f.move_end();
        assert_eq!(f.cursor, 2);
        f.backspace();
        f.backspace();
        assert_eq!(f.text, "");
        f.backspace(); // 空文本再退格无操作
        assert_eq!(f.text, "");
    }

    /// 中文按字符移动 / 删除，绝不切进多字节（切割会 panic）
    #[test]
    fn free_text_never_splits_multibyte() {
        let mut f = ft("你好世界", 0);
        f.move_left();
        assert_eq!(f.cursor, "你好世".len(), "左移到「界」前，落在字符边界");
        f.backspace();
        assert_eq!(f.text, "你好界", "退格删掉「世」");
        f.move_home();
        f.delete();
        assert_eq!(f.text, "好界", "Delete 删「你」");
        f.insert_char('中');
        assert_eq!(f.text, "中好界");
    }

    /// 折行下的上下移：按视觉行保持显示列，到边界不越界
    #[test]
    fn free_text_vertical_moves_cross_wrapped_rows() {
        let mut f = ft("abcdefgh", 4); // 折成 [0,4) 与 [4,8)
        f.cursor = 6; // 第 2 视觉行、行内第 2 显示列
        assert!(f.move_up());
        assert_eq!(f.cursor, 2, "上移到上一视觉行的同一显示列");
        assert!(f.move_down());
        assert_eq!(f.cursor, 6, "下移回原列");
        f.cursor = 8;
        assert!(!f.move_down(), "末视觉行再下移返回 false");
        f.cursor = 1;
        assert!(!f.move_up(), "首视觉行再上移返回 false");
    }

    /// 空白即空答案（提交时不该收下一个「其它」）
    #[test]
    fn free_text_blank_detection() {
        assert!(ft("", 0).is_blank());
        assert!(ft("   ", 0).is_blank());
        assert!(!ft("x", 0).is_blank());
    }
}
