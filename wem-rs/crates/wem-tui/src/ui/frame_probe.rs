//! 手动基准：按键回显路径的两段成本——「处理一个字符」与「画一帧」，
//! 外加「解析一条含公式的正文」。不作为回归门槛，改渲染/解析路径后跑一次：
//! cargo test -p wem-tui --lib frame_render_cost_probe -- --ignored --nocapture

use std::time::Instant;

use crate::app::ChatEntry;
use crate::test_support::test_app;

/// 公式渲染结果直出：用来肉眼检查符号表与排版（换行、上下标、积分号）
#[test]
#[ignore]
fn math_render_probe() {
    for sample in [
        r"$\int_0^1 x^2 \, dx = \frac{1}{3}$",
        r"$\sum_{i=1}^{n} i^2$",
        r"$a_i^2 + b_{i+1}$",
        r"$\alpha + \beta = \gamma$",
        "$$\n\\int_0^1 x^2 \\, dx = \\frac{1}{3}\n$$",
        // 我发给用户的那条样本（带粗体标题行 + 空行 + $$ 块）原样走一遍
        "**块级 · 定积分**：\n\n$$\n\\int_0^1 x^2 \\, dx = \\frac{1}{3}\n$$\n",
    ] {
        let parsed = crate::ui::markdown::parse(sample);
        let lines = crate::ui::markdown::render_parsed(&parsed, 80);
        let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        println!("{sample} => {text:?}");
    }
}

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

    // 解析成本：公式开了以后，正文里的每个 $ 都会走一遍 LaTeX 渲染器。
    // 一段带 shell 片段（$env:… $VAR）与公式的正文，解析要多久
    let sample = "成本示例：$env:PATH 与 $VAR 不是公式；价格 $5 与 $10。\
                  真公式 $E = mc^2$、$\\frac{a}{b}$、$\\sum_{i=1}^{n} i^2$。\
                  \n\n$$\n\\int_0^1 x^2 dx\n$$\n\n再来一段说明文字，混着 `代码` 与 **粗体**。";
    let n = 200;
    let started = Instant::now();
    for _ in 0..n {
        let _ = crate::ui::markdown::parse(sample);
    }
    let per = started.elapsed().as_secs_f64() * 1000.0 / n as f64;
    println!("解析一条含公式正文 {per:.3} ms");

    // 病态样本：一大段里到处是 $（粘进来的 shell 脚本 / 价格表）。
    // 配不成对时解析器要反复往后找闭合 $——这里量它是不是超线性
    for dollars in [100usize, 400, 1600] {
        let mut text = String::new();
        for i in 0..dollars {
            text.push_str(&format!("第{i}项 $env:VAR{i} 价格 ${i}；"));
        }
        let started = Instant::now();
        let _ = crate::ui::markdown::parse(&text);
        println!(
            "解析 {dollars} 个未配对 $ 的段落 {:.3} ms",
            started.elapsed().as_secs_f64() * 1000.0
        );
    }

    // 流式尾部：没有空行的长段落会被整段当作「可变尾部」每帧重解析。
    // 这里量不同长度下的单次成本（每帧都要付）
    for kb in [2usize, 8, 20] {
        let unit = "$x^2$ 与 $env:PATH 混排的说明文字，重复填充以凑出长度。";
        let text = unit.repeat((kb * 1024 / unit.len()).max(1));
        let started = Instant::now();
        let _ = crate::ui::markdown::parse(&text);
        println!(
            "解析 {kb}KB 的流式尾部 {:.3} ms",
            started.elapsed().as_secs_f64() * 1000.0
        );
    }
}
