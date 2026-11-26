//! 鼠标/滚轮操作（impl App 扩展）
//!
//! 滚轮滚动、选区、点击折叠行展开。

use crate::app::{App, Modal};

impl App {
    pub fn wheel_scroll(&mut self, up: bool) {
        if self.landing {
            // 启动页滚的是会话列表本身（此前误走浮层滚轮：picker.kind 默认
            // Help，直接 return——长列表只能用键盘滚）
            let n = self.landing_state.filtered_sessions().len();
            if n == 0 {
                return;
            }
            const DELTA: usize = 3;
            let sel = &mut self.landing_state.selected;
            *sel = if up {
                sel.saturating_sub(DELTA)
            } else {
                (*sel + DELTA).min(n - 1)
            };
            self.needs_redraw = true;
            return;
        }
        // 滚轮归属与按键同一判据：浮层里滚列表；审批卡是静态选择（滚轮无效，
        // 也不该滚到背后的聊天流）；**提问面板占底部、历史照读，滚轮照滚历史**
        match self.modal() {
            Some(Modal::Picker) => {
                self.overlay_wheel(up);
                return;
            }
            Some(Modal::Context) => {
                self.context_view.scroll_by(if up { -3 } else { 3 });
                self.needs_redraw = true;
                return;
            }
            Some(Modal::Approval) => return,
            Some(Modal::Question) => {}
            None => {}
        }
        // 滚轮与键盘滚动键共用同一分派（主视图聊天区 / 子 agent 视图 /
        // 任务视图各滚自己的）
        const WHEEL_LINES: u16 = 3;
        if up {
            self.scroll_up_view(WHEEL_LINES);
        } else {
            self.scroll_down_view(WHEEL_LINES);
        }
    }

    /// 浮层里的滚轮：移动列表选中项。三个列表（会话 / 模型 / 历史 / 快照）
    /// 共用 picker.selected；配置表单与帮助是静态内容，滚轮不动
    fn overlay_wheel(&mut self, up: bool) {
        const DELTA: usize = 3;
        let n = match self.picker.kind {
            super::OverlayKind::Model => self.agent.models.len(),
            super::OverlayKind::History => self.picker.filtered_history(&self.input.history).len(),
            super::OverlayKind::Rewind => self.picker.rewind_points.len(),
            super::OverlayKind::Config | super::OverlayKind::Help => return,
        };
        if n == 0 {
            return;
        }
        if up {
            self.picker.selected = self.picker.selected.saturating_sub(DELTA);
        } else {
            self.picker.selected = (self.picker.selected + DELTA).min(n - 1);
        }
        self.needs_redraw = true;
    }

    /// 左键按下：定焦点 + 记落点（点击 vs 拖选用）并起选区。只在 Chat 视图、
    /// 无模态时——任务视图是纯文本流（active_scroll_mut 返回 None，天然无选区）。
    ///
    /// 执行单元条常驻（聊天与文档视图都在），它的点击先判：命中条段即记落点
    /// 返回（条点击与视图 / 焦点无关）
    ///
    /// 焦点归属：落在**输入框内**→ 输入框拿焦点（不建选区）；落在**别处（对话流
    /// body）**→ 输入失焦，此后方向键与滚轮滚对话流而不是翻输入历史。这是终端把
    /// 滚轮转成方向键时「滚轮想滚对话、却在翻历史」的正解
    pub fn mouse_press(&mut self, col: u16, row: u16) {
        // 启动页没有聊天/输入/执行单元条：input_area 等布局事实是上一会话的
        // 残留，点击不该落到不可见目标上（与滚轮的 landing 判据一致）
        if self.landing {
            return;
        }
        if matches!(self.modal(), Some(Modal::Context)) {
            return;
        }
        // 条点击优先（条常驻、与视图无关）：命中即记落点返回
        if self.units.hit_test(col, row).is_some() {
            self.mouse_down = Some((col, row));
            return;
        }
        // 落点记在 App 上（不记在滚动状态里）：按-抬之间观察目标可能变化，
        // 记在滚动状态会被静默丢弃
        self.mouse_down = Some((col, row));
        let a = self.input_area;
        let in_input = col >= a.x
            && col < a.x.saturating_add(a.width)
            && row >= a.y
            && row < a.y.saturating_add(a.height);
        if in_input && self.input_editable() {
            self.input_focused = true;
            // 落点即光标：点哪里光标就到哪里（此前点了只聚焦、光标留在原处）。
            // 同时把落点记成选区锚点——按下不动就是普通点击，拖出去就是选区
            let at = self.input.byte_at_screen(self.input_area, col, row);
            self.input.cursor = at;
            self.input.sel_anchor = Some(at);
            self.input_drag = true;
            self.needs_redraw = true;
            return;
        }
        if self.input_editable() {
            self.input_focused = false;
            self.needs_redraw = true;
        }
        // 拖选不受只读闸限制：选区是「读」的能力——后台任务视图的输出
        // 恰恰是最想复制的东西（此前只读闸把它一并挡住，任务页里选不了字）
        if let Some(s) = self.active_scroll_mut() {
            s.selection_start(col, row);
        }
    }

    pub fn mouse_drag(&mut self, col: u16, row: u16) {
        if self.landing {
            return;
        }
        // 输入框内拖选：锚点不动，光标跟着走（选区 = 锚点到光标）
        if self.input_drag {
            self.input.cursor = self.input.byte_at_screen(self.input_area, col, row);
            self.needs_redraw = true;
            return;
        }
        // 同上：拖选与可编辑性无关（只读视图也能选中复制）
        self.selection_update(col, row);
    }

    /// 左键抬起：收选区（拖选即复制），返回是否「点击」（位移 ≤2 格）。
    /// 点击分派见 click_at
    pub fn mouse_release(&mut self, col: u16, row: u16) -> bool {
        if self.landing {
            self.mouse_down = None;
            return false;
        }
        // 输入框里的这次手势到此结束：拖出了选区就复制（与对话区同一手感）。
        // 只是点一下（锚点与光标重合）则什么都不做——光标已经落好了
        if std::mem::take(&mut self.input_drag) {
            self.mouse_down = None;
            if let Some(text) = self.input.selected_text().map(str::to_string) {
                // 复用对话区的回执链路（run.rs 消费 copied_text → 写剪贴板 + 提示）
                self.main.scroll.copied_text = Some(text);
            }
            self.input.clear_selection();
            self.needs_redraw = true;
            return true;
        }
        // 点击判定挂 App（与滚动状态解耦）：落点在 App 上，按-抬之间观察目标
        // 变化也不会丢——条上点击「时好时坏」的根因就在这个耦合
        //
        // 拖过就不是点击：短距离拖选（≤2 格）曾按点击处理——选区被清、
        // 不复制、也没有回执，用户只看到「选了却什么都没发生」
        let is_click = self
            .mouse_down
            .take()
            .map(|(dc, dr)| {
                (dc as isize - col as isize).abs() <= 2 && (dr as isize - row as isize).abs() <= 2
            })
            .unwrap_or(false);
        // 本次手势是否真的拖出了选区。不能用 has_selection()：上一次拖选留下的
        // 选区会让这次普通点击被当成「继续拖选」，于是点击被吞掉（实拍：选完文字
        // 之后点单元条切不了 agent 视图）。也不能只看 is_dragging：单击按下时
        // start() 同样置位。两个条件一起才等于「这次按下-拖动形成了选区」
        let dragged_now = self
            .active_scroll()
            .is_some_and(|s| s.selection.is_dragging && s.selection.has_selection());
        // 抬起那一格就是选区终点：终端的拖拽事件会被合并或漏发最后一格，
        // 只靠上一条 drag 事件收选区，复制出来的文本就少一个字符
        if dragged_now {
            self.selection_update(col, row);
        }
        let mut dragged = false;
        if let Some(s) = self.active_scroll_mut() {
            dragged = dragged_now;
            if is_click && !dragged {
                s.selection.clear();
            }
            s.selection_finish();
        }
        let is_click = is_click && !dragged;
        // 点击分派不按可编辑性整体闸：单元条是导航控件，观察只读视图
        //（任务视图）时也必须能点它切走。只读的既有判据在 click_at 内部
        // 对「输入相关目标」单独生效
        if is_click {
            self.click_at(col, row);
        }
        is_click
    }

    /// 单击分派：执行单元条 → 跳到底按钮 → 折叠行。后两处只在「真的画过的
    /// 视图」里命中——任务视图没有折叠行也没有跳底按钮，主对话停画之后残留
    /// 在状态里的行号不该再被点到（此前会展开看不见的折叠行）
    fn click_at(&mut self, col: u16, row: u16) {
        if let Some(target) = self.units.hit_test(col, row) {
            self.request_observe(target);
            return;
        }
        // 任务视图：纯文本流，没有折叠行也没有跳底按钮
        if matches!(self.units.observe, super::ObserveTarget::Task(_)) {
            return;
        }
        // 跳到底按钮画在哪个对话视图上就作用于哪个（子 agent 观察视图同样
        // 渲染它）；命中后必须 return——漏了会把点击透传给后面的折叠行
        if let Some(btn) = self.active_scroll().and_then(|s| s.jump_to_bottom_btn)
            && col >= btn.x
            && col < btn.x + btn.width
            && row >= btn.y
            && row < btn.y + btn.height
        {
            if let Some(s) = self.active_scroll_mut() {
                s.auto_follow = true;
            }
            self.needs_redraw = true;
            return;
        }
        self.handle_thinking_click(row);
        self.handle_tool_click(row);
    }

    pub fn selection_update(&mut self, col: u16, row: u16) {
        if let Some(s) = self.active_scroll_mut() {
            s.selection_update(col, row);
        }
    }

    /// 点击折叠行 / 工具卡行：作用于当前视图。任务视图没有这些东西，
    /// active_chat_mut 返回 None 即自然空操作
    pub fn handle_thinking_click(&mut self, row: u16) {
        let toggled = self
            .active_chat_mut()
            .is_some_and(|c| c.toggle_thinking_at_row(row));
        if toggled {
            self.needs_redraw = true;
        }
    }

    pub fn handle_tool_click(&mut self, row: u16) {
        let toggled = self
            .active_chat_mut()
            .is_some_and(|c| c.toggle_tool_at_row(row));
        if toggled {
            self.needs_redraw = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::test_app;

    /// 拖选回归：真实整屏渲染后在对话区按下并拖动 → 应产生选区（抬键即复制）。
    /// 实拍「鼠标选不了内容」的判据就落在这里：任一闸（模态 / 可编辑性 /
    /// 布局回写）把 mouse_drag 挡住，选区都不会建立
    #[tokio::test]
    async fn drag_selects_text_in_chat_area() {
        let mut app = test_app().await;
        app.main
            .chat
            .push_entry(crate::app::chat::ChatEntry::SystemInfo {
                text: "可被选中的一行文字".into(),
            });
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        term.draw(|f| crate::ui::render(f, &mut app)).unwrap();
        let ca = app.main.scroll.chat_area;
        assert!(ca.height > 0, "渲染后对话区应有高度");

        // 选第一行（有正文的那行）：空行没有 cell 可上色，测了也说明不了问题
        app.mouse_press(ca.x + 2, ca.y);
        app.mouse_drag(ca.x + 10, ca.y);
        app.mouse_release(ca.x + 10, ca.y);
        assert!(
            app.main.scroll.selection.has_selection(),
            "拖选应建立选区（anchor/focus 都被填上）"
        );
        // 像素级：再渲染一帧，选区行应铺上选区底色（数据有、画面没有也是 bug）
        term.draw(|f| crate::ui::render(f, &mut app)).unwrap();
        let buf = term.backend().buffer();
        let select_bg = crate::ui::base::theme::select_bg();
        let painted = (ca.y..=ca.y)
            .any(|row| (ca.x..ca.x + 40).any(|x| buf[(x, row)].style().bg == Some(select_bg)));
        assert!(painted, "选区应在画面上铺出选区底色");

        // 抬键即复制：渲染帧把 pending_copy 消费成 copied_text（run.rs 据此
        // 写剪贴板并给「已复制」回执）——这条链断在任一处，用户都看不到提示
        let copied = app.main.scroll.copied_text.clone().unwrap_or_default();
        assert!(
            copied.contains("可被选中"),
            "选中应产出文本（run.rs 的回执依赖它）: {copied:?}"
        );
    }

    /// 短距离拖选（≤2 格）不是点击：此前按点击处理——选区被清、不复制、
    /// 也没有「已复制」回执，用户看到的就是「选了却什么都没发生」
    #[tokio::test]
    async fn short_drag_still_copies_instead_of_counting_as_click() {
        let mut app = test_app().await;
        app.main
            .chat
            .push_entry(crate::app::chat::ChatEntry::SystemInfo {
                text: "短拖也要能复制".into(),
            });
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        term.draw(|f| crate::ui::render(f, &mut app)).unwrap();
        let ca = app.main.scroll.chat_area;

        app.mouse_press(ca.x + 2, ca.y);
        app.mouse_drag(ca.x + 4, ca.y); // 位移 2 格：在旧的点击阈值内
        app.mouse_release(ca.x + 4, ca.y);
        assert!(
            app.main.scroll.selection.has_selection(),
            "短拖也应保留选区"
        );
        term.draw(|f| crate::ui::render(f, &mut app)).unwrap();
        assert!(
            app.main
                .scroll
                .copied_text
                .as_deref()
                .is_some_and(|t| !t.is_empty()),
            "短拖抬键也应产出复制文本（回执依赖它）"
        );
    }

    /// 点击「跳到最新」按钮：按-抬同一格 → auto_follow 复位，视图贴底。
    /// 仿真渲染写回的按钮矩形与真实点击坐标
    #[tokio::test]
    async fn click_jump_to_bottom_refollows() {
        let mut app = test_app().await;
        app.main.scroll.auto_follow = false;
        app.main.scroll.offset = 5;
        app.main.scroll.jump_to_bottom_btn = Some(ratatui::layout::Rect {
            x: 30,
            y: 20,
            width: 10,
            height: 1,
        });
        app.mouse_press(35, 20);
        app.mouse_release(35, 20);
        assert!(app.main.scroll.auto_follow, "点击跳到最新应恢复贴底跟随");
    }

    /// 子 agent 观察视图里点「跳到最新」：按钮画在那个视图就作用于那个视图，
    /// 且命中后不透传——此前命中判定写死主视图，点击漏给后面的折叠行处理器
    #[tokio::test]
    async fn click_jump_to_bottom_works_in_sub_view() {
        use crate::test_support::roster_with;

        let mut app = test_app().await;
        app.units.apply_roster(roster_with(&["s1"], &[]));
        app.units
            .set_observe(crate::app::ObserveTarget::Sub("s1".into()));
        {
            let view = app.units.views.entry("s1".into()).or_default();
            view.scroll.auto_follow = false;
            view.scroll.offset = 5;
            view.scroll.jump_to_bottom_btn = Some(ratatui::layout::Rect {
                x: 30,
                y: 20,
                width: 10,
                height: 1,
            });
        }

        app.mouse_press(35, 20);
        app.mouse_release(35, 20);

        let view = app.units.views.get("s1").unwrap();
        assert!(view.scroll.auto_follow, "子视图的按钮应作用于子视图");
        assert!(
            !app.main.scroll.auto_follow || app.main.scroll.offset == 0,
            "主视图不受影响"
        );
    }

    /// 点击定焦点：点对话流 body 让输入失焦、点输入框重新聚焦
    #[tokio::test]
    async fn click_sets_input_focus() {
        let mut app = test_app().await;
        // 模拟渲染层回写的输入框区域：屏底一条
        app.input_area = ratatui::layout::Rect {
            x: 0,
            y: 20,
            width: 80,
            height: 3,
        };
        app.mouse_press(10, 5); // 点在对话流 body
        assert!(!app.input_focused, "点对话流应让输入失焦");
        app.mouse_press(10, 21); // 点在输入框内
        assert!(app.input_focused, "点输入框应聚焦输入");
    }

    /// 全链路：点击执行单元条的一段 → 切换观察目标
    ///（press 记落点 → release 判点击 → click_at 命中条 → set_observe）
    #[tokio::test]
    async fn click_unit_bar_switches_observe() {
        use crate::app::ObserveTarget;
        let mut app = test_app().await;
        // 布局：输入框在上（y=17..20），单元条在下（y=20，一行）
        app.input_area = ratatui::layout::Rect {
            x: 0,
            y: 17,
            width: 80,
            height: 3,
        };
        app.units.bar_area = Some(ratatui::layout::Rect {
            x: 0,
            y: 20,
            width: 80,
            height: 1,
        });
        app.units.bar_segments = vec![
            (ObserveTarget::Main, 20, 1, 10),
            (ObserveTarget::Sub("s1".into()), 20, 14, 10),
        ];
        app.mouse_press(18, 20);
        app.mouse_release(18, 20);
        assert_eq!(
            app.units.observe,
            ObserveTarget::Sub("s1".into()),
            "点条上子 agent 段应切换观察目标"
        );
    }

    /// 残留选区不该吃掉点击：选完文字再点单元条，视图切换必须照常发生。
    /// 抬键位置曾被无条件当成「拖选终点」，于是这次点击被判成拖选而吞掉
    #[tokio::test]
    async fn leftover_selection_does_not_swallow_bar_click() {
        use crate::app::ObserveTarget;
        let mut app = test_app().await;
        app.units.bar_area = Some(ratatui::layout::Rect {
            x: 0,
            y: 20,
            width: 80,
            height: 1,
        });
        app.units.bar_segments = vec![
            (ObserveTarget::Main, 20, 1, 10),
            (ObserveTarget::Sub("s1".into()), 20, 14, 10),
        ];
        // 上一次拖选留下的选区：拖动已经结束，高亮还挂着
        app.main.scroll.selection.start(0, 2);
        app.main.scroll.selection.update(0, 6);
        app.main.scroll.selection.finish();
        assert!(app.main.scroll.selection.has_selection());

        app.mouse_press(18, 20);
        app.mouse_release(18, 20);

        assert_eq!(
            app.units.observe,
            ObserveTarget::Sub("s1".into()),
            "残留选区不该把点击吞成拖选"
        );
        assert!(
            !app.main.scroll.selection.has_selection(),
            "点击之后残留选区应被清掉"
        );
    }

    /// 观察任务（只读视图）时点单元条仍能切走：只读闸曾把整个 click_at
    /// 闸死——任务视图里点条毫无反应，「一进后台 shell 就换不了视图」
    #[tokio::test]
    async fn bar_click_switches_away_from_read_only_task_view() {
        use crate::app::ObserveTarget;
        let mut app = test_app().await;
        app.units.set_observe(ObserveTarget::Task("t1".into()));
        app.units.bar_area = Some(ratatui::layout::Rect {
            x: 0,
            y: 20,
            width: 80,
            height: 2,
        });
        app.units.bar_segments = vec![
            (ObserveTarget::Main, 20, 1, 10),
            (ObserveTarget::Sub("s1".into()), 20, 14, 10),
        ];
        app.mouse_press(18, 20);
        app.mouse_release(18, 20);
        assert_eq!(
            app.units.observe,
            ObserveTarget::Sub("s1".into()),
            "只读任务视图点单元条应能切走"
        );
    }

    /// 端到端：真实整屏渲染（名册带一个运行中的子 agent）后，点条上那段
    /// 切换观察目标——验证渲染回写的段位与点击坐标真的对得上
    #[tokio::test]
    async fn click_unit_bar_after_real_render_switches_observe() {
        use crate::app::ObserveTarget;
        use wem_protocol::agent::session::{RosterEntry, SessionRoster};

        let mut app = test_app().await;
        let e = |id: &str, status: &str| RosterEntry {
            id: id.into(),
            agent_id: Some(id.into()),
            name: String::new(),
            summary: format!("任务 {id}"),
            status: status.into(),
            model: "test".into(),
            running_tasks: 0,
        };
        app.units.apply_roster(SessionRoster {
            main_agent: e("main", "idle"),
            sub_agents: vec![e("s1", "running")],
            tasks: vec![],
        });
        // 真实整屏渲染：回写 bar_area / bar_segments
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 30)).unwrap();
        term.draw(|f| crate::ui::render(f, &mut app)).unwrap();
        let area = app.units.bar_area.expect("渲染后应有条区域");
        let (_, _, x, w) = app
            .units
            .bar_segments
            .iter()
            .find(|(t, _, _, _)| *t == ObserveTarget::Sub("s1".into()))
            .cloned()
            .expect("应有 s1 段");
        let cx = x + w / 2;
        app.mouse_press(cx, area.y);
        app.mouse_release(cx, area.y);
        assert_eq!(
            app.units.observe,
            ObserveTarget::Sub("s1".into()),
            "渲染后点条上子 agent 段应切换观察目标"
        );
    }

    /// 点条「时好时坏」的根因回归：按-抬之间观察目标变化（名册刷新触发
    /// set_observe），这次点击也不该丢——落点判定挂 App 上、与滚动状态解耦
    #[tokio::test]
    async fn click_survives_observe_change_between_press_and_release() {
        use crate::app::ObserveTarget;
        let mut app = test_app().await;
        app.units.bar_area = Some(ratatui::layout::Rect {
            x: 0,
            y: 20,
            width: 80,
            height: 1,
        });
        app.units.bar_segments = vec![
            (ObserveTarget::Main, 20, 1, 10),
            (ObserveTarget::Sub("s1".into()), 20, 14, 10),
        ];
        app.mouse_press(18, 20); // 落在 s1 段
        // 按-抬之间观察目标被事件改掉（旧实现会把这次点击静默丢弃）
        app.units.set_observe(ObserveTarget::Sub("s2".into()));
        app.mouse_release(18, 20);
        assert_eq!(
            app.units.observe,
            ObserveTarget::Sub("s1".into()),
            "观察目标在按-抬之间变化，这次点击也不该丢"
        );
    }

    // ─── 输入框选区 ───────────────────────────────────────────

    /// 输入框里按下-拖动-抬起：选中这一段并复制（与对话区同一手感），
    /// 复制后清选区（否则后面的 Ctrl+C 会一直走复制分支）
    #[tokio::test]
    async fn dragging_inside_the_input_selects_and_copies() {
        let mut app = test_app().await;
        app.input.text = "hello world".into();
        app.input.cursor = 0;
        app.input.wrap_width = 38;
        app.input_area = ratatui::layout::Rect::new(0, 20, 40, 3);
        app.input_focused = true;

        app.mouse_press(2, 21); // 内容行行首（左边框 1 列 + 行首空格 1 列）
        app.mouse_drag(7, 21); // 拖 5 列
        app.mouse_release(7, 21);

        assert_eq!(
            app.main.scroll.copied_text.as_deref(),
            Some("hello"),
            "拖选的前 5 个字符应被复制"
        );
        assert!(app.input.selection().is_none(), "复制后选区应清掉");
    }

    /// 点输入框即定位光标（此前点了只聚焦、光标留在原处）
    #[tokio::test]
    async fn click_inside_the_input_places_the_caret() {
        let mut app = test_app().await;
        app.input.text = "hello".into();
        app.input.cursor = 0;
        app.input.wrap_width = 38;
        app.input_area = ratatui::layout::Rect::new(0, 20, 40, 3);

        app.mouse_press(4, 21); // 第 3 个字符前
        app.mouse_release(4, 21);

        assert_eq!(app.input.cursor, 2, "光标应落在点击处");
        assert!(app.input.selection().is_none(), "单击不建立选区");
        assert!(app.input_focused, "点输入框要拿到焦点");
    }
}
