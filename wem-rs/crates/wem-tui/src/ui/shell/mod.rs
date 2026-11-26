//! 外壳与固定控件
//!
//! - screen：整屏布局与渲染顺序（ui::render 唯一入口）
//! - bands：底部区块栈（每块自报高度，从底边往上堆叠）
//! - header：顶部状态栏（连接 + model + context%）
//! - input：输入框（双横线夹内容 + 光标定位）
//! - units：执行单元条（常驻输入框上方，固定两行）
//! - queue：排队区（运行中入队的消息，两行）
//! - hints：键位提示的单一来源（输入引导与各浮层底行共用）

pub mod bands;
pub mod header;
pub mod hints;
pub mod input;
pub mod queue;
pub mod screen;
pub mod units;
