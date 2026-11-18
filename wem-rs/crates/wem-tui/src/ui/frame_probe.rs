//! 手动基准：按键回显路径的两段成本——「处理一个字符」与「画一帧」。
//! 不作为回归门槛，改渲染/按键路径后跑一次确认没退化：
//! cargo test -p wem-tui --lib frame_render_cost_probe -- --ignored --nocapture

use std::time::Instant;

use crate::app::ChatEntry;
use crate::test_support::test_app;

#[tokio::test]
#[ignore]
async fn frame_render_cost_probe() {
    let mut app = test_app().await;
    // 造一段"长对话"：200 条助手正文（含 markdown）+ 20 张工具卡
    for i in 0..200 {
        app.main.chat.push_entry(ChatEntry::AssistantText {
            text: format!("第 {i} 条正文，带 **粗体** 与 `代码`，还有一句中文说明。"),
            thinking: None,
            parsed: Default::default(),
        });
        if i % 10 == 0 {
            app.main.chat.push_entry(ChatEntry::SystemInfo {
                text: format!("第 {i} 条系统提示"),
            });
        }
    }
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 50)).unwrap();

    // 预热：首帧要建块缓存，不计入
    term.draw(|f| crate::ui::render(f, &mut app)).unwrap();

    let n = 200;
    let started = Instant::now();
    for _ in 0..n {
        app.needs_redraw = true;
        term.draw(|f| crate::ui::render(f, &mut app)).unwrap();
    }
    let per = started.elapsed().as_secs_f64() * 1000.0 / n as f64;
    println!("每帧渲染 {per:.3} ms（160x50，200 条正文）");

    // 输入变化帧：只改输入框，用来对比"打字那一帧"的成本
    let started = Instant::now();
    for i in 0..n {
        app.input.text.push(char::from(b'a' + (i % 26) as u8));
        app.input.cursor = app.input.text.len();
        term.draw(|f| crate::ui::render(f, &mut app)).unwrap();
    }
    let per = started.elapsed().as_secs_f64() * 1000.0 / n as f64;
    println!("打字帧 {per:.3} ms（只改输入框）");

    // 按键处理本身：一个字符从 handle_key 到输入框可见，中间不该有重活
    let started = Instant::now();
    let n = 1000;
    for i in 0..n {
        app.handle_key(crate::test_support::key(crossterm::event::KeyCode::Char(
            char::from(b'a' + (i % 26) as u8),
        )));
    }
    let per = started.elapsed().as_secs_f64() * 1000.0 / n as f64;
    println!("处理一个字符 {per:.3} ms");

    // 流式帧：每帧有一条新内容入列（对话越长，越能看出每帧是否 O(条目数)）
    for total in [200usize, 1000, 4000] {
        let mut app = test_app().await;
        for i in 0..total {
            app.main.chat.push_entry(ChatEntry::SystemInfo {
                text: format!("第 {i} 条历史"),
            });
        }
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 50)).unwrap();
        term.draw(|f| crate::ui::render(f, &mut app)).unwrap(); // 预热建块
        let n = 60;
        let started = Instant::now();
        for i in 0..n {
            app.main.chat.push_entry(ChatEntry::SystemInfo {
                text: format!("流式新增 {i}"),
            });
            term.draw(|f| crate::ui::render(f, &mut app)).unwrap();
        }
        let per = started.elapsed().as_secs_f64() * 1000.0 / n as f64;
        println!("流式帧（已有 {total} 条）{per:.3} ms");
    }

    // 打字帧 × 对话长度：这块只改输入框，与历史无关才叫合格
    for total in [200usize, 1000, 4000] {
        let mut app = test_app().await;
        for i in 0..total {
            app.main.chat.push_entry(ChatEntry::SystemInfo {
                text: format!("第 {i} 条历史"),
            });
        }
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 50)).unwrap();
        term.draw(|f| crate::ui::render(f, &mut app)).unwrap();
        let n = 200;
        let started = Instant::now();
        for i in 0..n {
            app.input.text.push(char::from(b'a' + (i % 26) as u8));
            app.input.cursor = app.input.text.len();
            term.draw(|f| crate::ui::render(f, &mut app)).unwrap();
        }
        let per = started.elapsed().as_secs_f64() * 1000.0 / n as f64;
        println!("打字帧（已有 {total} 条）{per:.3} ms");
    }

    // 真实流式：每帧往 streaming_text 追加一段（AgentEvent::TextDelta 的路径）
    for total in [200usize, 1000, 4000] {
        let mut app = test_app().await;
        for i in 0..total {
            app.main.chat.push_entry(ChatEntry::SystemInfo {
                text: format!("第 {i} 条历史"),
            });
        }
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 50)).unwrap();
        term.draw(|f| crate::ui::render(f, &mut app)).unwrap();
        let n = 200;
        let started = Instant::now();
        for i in 0..n {
            app.main
                .chat
                .streaming_text
                .push_str(&format!("第{i}个词 "));
            term.draw(|f| crate::ui::render(f, &mut app)).unwrap();
        }
        let per = started.elapsed().as_secs_f64() * 1000.0 / n as f64;
        println!(
            "流式文本帧（已有 {total} 条，尾部 {} 字节）{per:.3} ms",
            app.main.chat.streaming_text.len()
        );
    }
}
