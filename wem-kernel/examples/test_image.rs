//! 最小测试：用 ratatui-image 渲染一个纯色方块，验证基本能力。

use std::io;

use crossterm::{
    event::{self, Event, KeyCode},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, layout::Rect, Terminal};
use ratatui_image::{picker::Picker, Image, Resize};

fn main() {
    // 设置终端
    enable_raw_mode().unwrap();
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen).unwrap();
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).unwrap();

    // 创建一个 80×80 纯橙色图像（完全不透明）
    let img = image::RgbaImage::from_pixel(80, 80, image::Rgba([255, 140, 50, 255]));
    let dyn_img = image::DynamicImage::ImageRgba8(img);

    // 初始化 Picker，Windows Terminal 误报 Sixel，强制 Halfblocks
    let mut picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
    picker.set_protocol_type(ratatui_image::picker::ProtocolType::Halfblocks);
    eprintln!("=== ratatui-image test ===");
    eprintln!("protocol: {:?}", picker.protocol_type());
    eprintln!("font_size: {:?}", picker.font_size());

    let area = Rect::new(2, 1, 20, 10);

    // 测试 Scale
    let proto = picker
        .new_protocol(dyn_img.clone(), area, Resize::Scale(None))
        .unwrap();
    eprintln!("Scale proto area: {:?}", proto.area());

    // 测试 Fit
    let proto_fit = picker
        .new_protocol(dyn_img.clone(), area, Resize::Fit(None))
        .unwrap();
    eprintln!("Fit proto area: {:?}", proto_fit.area());

    terminal.draw(|f| {
        // 渲染 Scale 版本
        f.render_widget(Image::new(&proto), area);

        // 在图像下方输出信息
        let info = ratatui::widgets::Paragraph::new(ratatui::text::Line::from(
            "Orange block above? Press q to quit.",
        ));
        f.render_widget(info, Rect::new(0, 12, 40, 1));
    }).unwrap();

    // 等待退出
    loop {
        if let Event::Key(key) = event::read().unwrap() {
            if key.code == KeyCode::Char('q') {
                break;
            }
        }
    }

    // 恢复终端
    disable_raw_mode().unwrap();
    execute!(io::stdout(), LeaveAlternateScreen).unwrap();
}
