//! shell_exec 工具。四件：tool 是工具本身（声明、输入策略、两个实现与注册入口）；
//! args 解析模型参数；facts 给权限引擎交命令事实；exec 编排前台等待与转后台；
//! pty 是「让命令接在终端上」的那条执行方式（预设应答，终端流边读边洗）。
//! 解释器差异、命令拼装与终端流清洗在 agent::process（起进程的手艺）。

mod args;
mod exec;
mod facts;
mod pty;
mod tool;

pub(crate) use tool::register;
