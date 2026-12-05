//! builtin — 内置工具：一个工具一个文件；有多面的工具是 foo.rs 加同名目录。
//!
//! 平台（Tool trait、注册表、执行门）在内核；这里只有用平台写出来的具体工具。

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
pub(crate) mod write_file;

use crate::agent::tools::ToolRegistry;

/// 把内置工具注册进注册表（装配期调一次）。平台不认识任何具体工具；
/// 注册顺序沿用原先 ToolRegistry::new() 里的次序
pub fn register(registry: &ToolRegistry) {
    read_file::register(registry);
    write_file::register(registry);
    apply_patch::register(registry);
    // glob/grep 不走 register_fs：搜索根目录不是「要碰的目标文件」，
    // 危险路径检查管写目标；敏感目录的搜索靠 gitignore 感知遍历拦
    glob::register(registry);
    grep::register(registry);
    shell_exec::register(registry);
    current_time::register(registry);
    // timer：agent 自设的定时唤醒——替代「反复读 task_output」的轮询
    timer::register(registry);
    ask_user::register(registry);
    task_list::register(registry);
    task_output::register(registry);
    task_terminate::register(registry);
    source_list::register(registry);
    source_get::register(registry);
    history_search::register(registry);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tool_source::ToolSource;
    use crate::agent::tools::{ToolHandler, ToolOrigin};

    /// 注册结果：每一种工具落到各自的能力面（Plain / Fs / Shell）与来源
    #[test]
    fn handler_shape_follows_registration_entry() {
        let registry = ToolRegistry::new();
        register(&registry);

        let plain = registry.get("current_time").unwrap();
        assert!(matches!(plain.handler, ToolHandler::Plain(_)));
        assert_eq!(plain.origin, ToolOrigin::BuiltIn);
        assert!(
            plain
                .path_targets(&serde_json::json!({}), std::path::Path::new("."))
                .is_empty()
        );
        assert!(plain.command_target(&serde_json::json!({})).is_none());

        let fs = registry.get("write_file").unwrap();
        assert!(matches!(fs.handler, ToolHandler::Fs(_)));
        assert!(fs.command_target(&serde_json::json!({})).is_none());

        let shell = registry.get("shell_exec").unwrap();
        assert!(matches!(shell.handler, ToolHandler::Shell(_)));
        assert!(
            shell
                .path_targets(&serde_json::json!({}), std::path::Path::new("."))
                .is_empty()
        );
    }

    /// 内置工具按来源分组（source_list 靠它回答「有哪些能力」）
    #[test]
    fn builtin_operations_are_grouped_by_source() {
        let registry = ToolRegistry::new();
        register(&registry);
        assert_eq!(
            registry.source_operations(&ToolSource::builtin("filesystem")),
            vec!["apply_patch", "read_file", "write_file"]
        );
        assert_eq!(
            registry.source_operations(&ToolSource::builtin("search")),
            vec!["glob", "grep"]
        );
        assert_eq!(
            registry.source_operations(&ToolSource::builtin("shell")),
            vec!["shell_exec"]
        );

        let read_file = registry.get("read_file").unwrap();
        assert_eq!(
            read_file.source.as_ref(),
            Some(&ToolSource::builtin("filesystem"))
        );
        assert!(!read_file.spec.overview.is_empty());
        assert_eq!(read_file.spec.model_def().name, "read_file");
    }

    /// 每个操作一份完整规格（目录、披露、执行声明共用）
    #[test]
    fn every_operation_has_a_complete_spec() {
        let registry = ToolRegistry::new();
        register(&registry);
        for name in registry.all_names() {
            let entry = registry.get(&name).expect("名称必须能取回条目");
            assert_eq!(entry.spec.name, name);
            assert!(!entry.spec.overview.trim().is_empty(), "{name} 缺少概述");
            assert!(
                !entry.spec.description.trim().is_empty(),
                "{name} 缺少用途说明"
            );
            assert!(
                entry.spec.input_schema.is_object(),
                "{name} 的参数声明必须是 JSON 对象"
            );
        }
    }
}
