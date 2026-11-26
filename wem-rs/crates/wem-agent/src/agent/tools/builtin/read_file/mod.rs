//! read_file 工具。mod 是入口；tool 是工具本体（声明、分页与超长行的策略、
//! 两个实现与注册入口）；lines 是文本通道（行号视图与分派）；artifact 是
//! 落盘产物的按范围续读；image 是图片通道。

mod artifact;
mod image;
mod lines;
mod tool;

pub(crate) use tool::register;
