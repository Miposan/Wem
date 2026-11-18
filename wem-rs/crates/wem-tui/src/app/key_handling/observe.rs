//! 执行单元环的键：Alt+←/→ 循环观察视图、Ctrl+X 终止当前单元
//! （Ctrl+←/→ 归还输入框的词间跳转，见 handle_observe_key 的注释）。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::App;

impl App {
    /// 执行单元环键：Alt+←/→ 循环切换观察视图、Ctrl+X 终止当前观察单元。
    /// Ctrl+←/→ 归还 readline 词间跳转（一键一义）：Ctrl 方向键在任何终端
    /// 里都是词移动的肌肉记忆，此前被观察环劫持——写长句时按一下整个视图
    /// 被切走、回车目标也跟着变。其余键照常路由
    pub(super) fn handle_observe_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if !ctrl && !alt {
            return false;
        }
        match key.code {
            KeyCode::Left if ctrl => {
                self.input.move_word_left();
                true
            }
            KeyCode::Right if ctrl => {
                self.input.move_word_right();
                true
            }
            // Left/Right 走到这里只剩 Alt 组合（Ctrl 已被上面两个分支收走）
            KeyCode::Left => {
                self.cycle_observe(-1);
                true
            }
            KeyCode::Right => {
                self.cycle_observe(1);
                true
            }
            KeyCode::Char('x') => {
                self.request_stop();
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use crate::app::ObserveTarget;
    use crate::test_support::test_app;

    /// 编辑中的 Ctrl+←/→ 是词间跳转，不再被观察环劫持
    #[tokio::test]
    async fn ctrl_arrows_move_words_while_editing() {
        let mut app = test_app().await;
        app.input_focused = true;
        app.input.text = "abc def".into();
        app.input.cursor = app.input.text.len();
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
        assert_eq!(app.input.cursor, 4, "Ctrl+← 应跳到上一个词首");
        assert!(
            matches!(app.units.observe, ObserveTarget::Main),
            "编辑中 Ctrl+← 不该切观察视图"
        );
    }
}
