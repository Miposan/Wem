//! 键盘事件处理（impl App 扩展，子模块入口）
//!
//! 一个文件一个变化理由：
//! - dispatch：顶层按键路由与视图滚动键（先判「归谁」）
//! - input：主输入框的编辑键、粘贴路由、回车提交、↑/↓ 语义
//! - esc：Esc 语义栈、Ctrl+C 退出守卫、草稿暂存
//! - observe：执行单元环（Alt+←/→ 循环观察视图、Ctrl+X 终止单元）
//! - question：提问面板（单选 / 多选 / 「其它」自由文本）
//! - landing：启动页（过滤、进入、新建、删除两段确认）
//! - overlay：浮层分发（picker / context / rewind / history / model / approval）
//!
//! 所有文件都是同一个模块里的 impl App 块。

mod dispatch;
mod esc;
mod input;
mod landing;
mod observe;
mod overlay;
mod question;
