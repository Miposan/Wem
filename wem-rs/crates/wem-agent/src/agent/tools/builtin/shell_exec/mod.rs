//! shell_exec 工具。四件：tool 是工具本身（声明、输入策略、两个实现与注册入口）；
//! args 解析模型参数；facts 给权限引擎交命令事实；exec 编排前台等待与转后台。
//! 解释器差异与命令拼装在 agent::shell（平台进程层）。

mod args;
mod exec;
mod facts;
mod tool;

pub(crate) use tool::register;
