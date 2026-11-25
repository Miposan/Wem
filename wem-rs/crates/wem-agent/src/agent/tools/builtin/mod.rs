//! builtin — 内置工具：一个工具一个文件；有多面的工具是 foo.rs 加同名目录。

pub(crate) mod apply_patch;
pub(crate) mod ask_user;
pub(crate) mod current_time;
pub(crate) mod glob;
pub(crate) mod grep;
pub(crate) mod history_search;
pub(crate) mod read_file;
pub(crate) mod shell_exec;
pub(crate) mod source_get;
pub(crate) mod source_list;
pub(crate) mod task_list;
pub(crate) mod task_output;
pub(crate) mod task_terminate;
pub(crate) mod timer;
pub(crate) mod web_fetch;
pub(crate) mod web_search;
pub(crate) mod write_file;
