//! Markdown 渲染 —— Parse/Render 分离 + 缓存
//!
//! parse(text) → ParsedMarkdown（宽度无关，含 syntect 高亮），缓存到 ChatEntry。
//! render_parsed(parsed, width) → Vec<Line>（宽度感知 word-wrap + 边框）。
//! resize 时只重走 render，零解析开销。
//!
//! 分文件：
//! - parse — 块级 AST、pulldown-cmark 事件机、syntect 高亮（整块 + 增量）、流式边界扫描
//! - render — 宽度感知排版（块 → 行、折行）
//! - code — 代码框构件（与 streaming 共用同一份形状）
//! - table — 表格布局与绘制

mod code;
mod parse;
mod render;
mod table;

pub use code::{code_body_line, code_bottom_line, code_content_w, code_inner, code_top_line};
pub use parse::{parse, stable_prefix_len, IncrementalHighlighter, MdBlock, ParsedMarkdown};
pub use render::{render_parsed, render_parsed_trim};
