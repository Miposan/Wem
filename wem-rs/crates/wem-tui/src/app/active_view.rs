//! 当前视图分派 —— 主对话 / 子 agent 观察视图 / 任务
//!
//! 观察目标（UnitsState.observe）决定按键、滚轮、选区、光标落在谁身上。这些
//! 分派此前散在十来处：按键侧四个滚动函数各写一个三臂 match、鼠标侧三个访问器
//! 加两个点击处理器、渲染侧选区高亮、复制消费——加一个观察目标或改一处语义
//! 要挨个改，漏改的表现各不相同（滚动不动 / 点击无反应 / 复制错内容）。
//!
//! 集中在这里之后，各处的写法统一成「拿当前视图，没有就什么都不做」。

use crate::app::{App, ChatState, ChatView, ObserveTarget, ScrollState};

impl App {
    /// 当前视图（任务视图是纯文本流，没有对话与滚动状态 → None）
    pub(crate) fn active_view(&self) -> Option<&ChatView> {
        match self.units.observe {
            ObserveTarget::Main => Some(&self.main),
            ObserveTarget::Sub(ref id) => self.units.views.get(id),
            // 任务视图是纯文本流，没有对话条目
            ObserveTarget::Task(_) => None,
        }
    }

    pub(crate) fn active_view_mut(&mut self) -> Option<&mut ChatView> {
        match self.units.observe.clone() {
            ObserveTarget::Main => Some(&mut self.main),
            ObserveTarget::Sub(id) => self.units.views.get_mut(&id),
            ObserveTarget::Task(_) => None,
        }
    }

    /// 当前视图的滚动状态。三种观察目标共用一种滚动模型（offset + auto_follow）
    /// ——任务视图那份存在 units.task_scrolls 里（每个任务一份，与子 agent 的
    /// ChatView 同构）
    pub(crate) fn active_scroll(&self) -> Option<&ScrollState> {
        match &self.units.observe {
            ObserveTarget::Main => Some(&self.main.scroll),
            ObserveTarget::Sub(id) => self.units.views.get(id).map(|v| &v.scroll),
            ObserveTarget::Task(id) => self.units.task_scrolls.get(id),
        }
    }

    pub(crate) fn active_scroll_mut(&mut self) -> Option<&mut ScrollState> {
        match self.units.observe.clone() {
            ObserveTarget::Main => Some(&mut self.main.scroll),
            ObserveTarget::Sub(id) => self.units.views.get_mut(&id).map(|v| &mut v.scroll),
            ObserveTarget::Task(id) => Some(self.units.task_scrolls.entry(id).or_default()),
        }
    }

    /// 当前视图的对话状态（观察子 agent 时是子视图自己的；任务视图无）
    pub(crate) fn active_chat_mut(&mut self) -> Option<&mut ChatState> {
        self.active_view_mut().map(|v| &mut v.chat)
    }

    /// 上下翻（键盘与滚轮共用）
    pub(crate) fn scroll_up_view(&mut self, n: u16) {
        if let Some(s) = self.active_scroll_mut() {
            s.scroll_up(n as usize);
        }
        self.load_older_history();
    }

    pub(crate) fn scroll_down_view(&mut self, n: u16) {
        if let Some(s) = self.active_scroll_mut() {
            s.scroll_down(n as usize);
        }
    }

    /// 跳到最早（offset 归零）
    pub(crate) fn scroll_to_top(&mut self) {
        if let Some(s) = self.active_scroll_mut() {
            s.scroll_to_top();
        }
        self.load_older_history();
        self.needs_redraw = true;
    }

    /// 跳回最新（贴底跟随）
    pub(crate) fn scroll_to_bottom(&mut self) {
        if let Some(s) = self.active_scroll_mut() {
            s.scroll_to_bottom();
        }
        self.needs_redraw = true;
    }
}
