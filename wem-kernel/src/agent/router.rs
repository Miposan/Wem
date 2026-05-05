//! Router — 用户输入路由分类
//!
//! 使用小模型（router model）快速分类用户输入：
//! - direct_answer:  通用问答，无需加载 task 上下文
//! - create_task:    创建新任务
//! - resume_task:    恢复已有任务（附带 task_id）
//! - continue_task:  继续当前活跃 task

use crate::agent::model_registry::{ModelRegistry, ModelRole};
use crate::agent::provider::Message;
use crate::agent::task_context::{ContextLoader, TaskSummary};
use crate::block_system::service::wem;
use crate::repo::Db;

/// 路由决策
#[derive(Debug, Clone)]
pub enum RouteDecision {
    /// 直接回答，不加载 task 上下文
    DirectAnswer,
    /// 创建新任务
    CreateTask { title: String },
    /// 恢复已有任务
    ResumeTask { task_id: String },
    /// 继续当前活跃 task
    ContinueTask,
}

/// 路由器：用小模型分类用户输入
pub struct Router;

impl Router {
    /// 分析用户输入，返回路由决策
    pub async fn classify(
        user_input: &str,
        db: &Db,
        registry: &ModelRegistry,
    ) -> RouteDecision {
        // 1. 获取 task 列表 + 当前 active task
        let _ = ContextLoader::ensure_workspace(db);
        let tasks = ContextLoader::list_tasks(db).unwrap_or_default();
        let active_task_id = wem::find_active_task(db).ok().flatten().map(|b| b.id);

        // 2. 构建 router prompt
        let system = build_router_prompt(&tasks, active_task_id.as_deref());
        let messages = vec![Message::user(user_input.to_string())];

        // 3. 调用 router model
        let (provider, model) = registry.get(ModelRole::Router);
        let response = provider
            .complete(&system, &messages, 0.0, Some(model))
            .await
            .unwrap_or_default();

        // 4. 解析响应
        parse_route_response(&response, &tasks, active_task_id.as_deref())
    }
}

fn build_router_prompt(tasks: &[TaskSummary], active_task_id: Option<&str>) -> String {
    let mut prompt = String::from(
        "You are a task router. Classify the user's message into exactly one category.\n\
         Respond with ONLY one of these formats (no other text):\n\
         - DIRECT_ANSWER\n\
         - CREATE_TASK: <task title>\n\
         - RESUME_TASK: <task_id>\n\
         - CONTINUE_TASK\n\n\
         Rules:\n\
         - If the user is asking a simple question or having casual conversation, respond DIRECT_ANSWER.\n\
         - If the user is starting new work or a new topic, respond CREATE_TASK: <title>.\n\
         - If the user's message clearly relates to an existing task, respond RESUME_TASK: <task_id>.\n\
         - If the user is clearly continuing the currently active task, respond CONTINUE_TASK.\n\
         - When in doubt, prefer DIRECT_ANSWER.\n\n"
    );

    if tasks.is_empty() {
        prompt.push_str("Current tasks: (none)\n");
    } else {
        prompt.push_str("Current tasks:\n");
        for t in tasks {
            let active_marker = if active_task_id == Some(t.id.as_str()) { " [ACTIVE]" } else { "" };
            prompt.push_str(&format!("  {}{}\n", t.to_router_line(), active_marker));
        }
    }

    prompt
}

fn parse_route_response(response: &str, tasks: &[TaskSummary], active_task_id: Option<&str>) -> RouteDecision {
    let trimmed = response.trim();

    if trimmed == "CONTINUE_TASK" {
        if active_task_id.is_some() {
            return RouteDecision::ContinueTask;
        }
        // 没有 active task，无法 continue
        return RouteDecision::DirectAnswer;
    }

    if trimmed.starts_with("RESUME_TASK:") {
        let task_id = trimmed["RESUME_TASK:".len()..].trim().to_string();
        if let Some(matched) = find_task_by_id_prefix(&task_id, tasks) {
            // 如果 resume 的就是当前 active task，等价于 continue
            if active_task_id == Some(matched.id.as_str()) {
                return RouteDecision::ContinueTask;
            }
            return RouteDecision::ResumeTask { task_id: matched.id.clone() };
        }
        return RouteDecision::DirectAnswer;
    }

    if trimmed.starts_with("CREATE_TASK:") {
        let title = trimmed["CREATE_TASK:".len()..].trim().to_string();
        if !title.is_empty() {
            return RouteDecision::CreateTask { title };
        }
    }

    RouteDecision::DirectAnswer
}

fn find_task_by_id_prefix<'a>(prefix: &str, tasks: &'a [TaskSummary]) -> Option<&'a TaskSummary> {
    // 精确匹配
    if let Some(t) = tasks.iter().find(|t| t.id == prefix) {
        return Some(t);
    }
    // 前缀匹配（Router 可能只返回 ID 前 8 位）
    tasks.iter().find(|t| t.id.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_direct_answer() {
        let result = parse_route_response("DIRECT_ANSWER", &[], None);
        assert!(matches!(result, RouteDecision::DirectAnswer));
    }

    #[test]
    fn parse_create_task() {
        let result = parse_route_response("CREATE_TASK: Implement login", &[], None);
        match result {
            RouteDecision::CreateTask { title } => assert_eq!(title, "Implement login"),
            other => panic!("Expected CreateTask, got {:?}", other),
        }
    }

    #[test]
    fn parse_continue_task() {
        let result = parse_route_response("CONTINUE_TASK", &[], Some("abc123"));
        assert!(matches!(result, RouteDecision::ContinueTask));
    }

    #[test]
    fn parse_continue_task_without_active_falls_back() {
        let result = parse_route_response("CONTINUE_TASK", &[], None);
        assert!(matches!(result, RouteDecision::DirectAnswer));
    }

    #[test]
    fn parse_resume_task_exact() {
        let tasks = vec![TaskSummary {
            id: "20260505143000123Ab5".to_string(),
            title: "Test task".to_string(),
        }];
        let result = parse_route_response("RESUME_TASK: 20260505143000123Ab5", &tasks, None);
        match result {
            RouteDecision::ResumeTask { task_id } => {
                assert_eq!(task_id, "20260505143000123Ab5");
            }
            other => panic!("Expected ResumeTask, got {:?}", other),
        }
    }

    #[test]
    fn parse_resume_active_task_becomes_continue() {
        let tasks = vec![TaskSummary {
            id: "20260505143000123Ab5".to_string(),
            title: "Test task".to_string(),
        }];
        let result = parse_route_response("RESUME_TASK: 20260505143000123Ab5", &tasks, Some("20260505143000123Ab5"));
        assert!(matches!(result, RouteDecision::ContinueTask));
    }

    #[test]
    fn parse_resume_task_prefix() {
        let tasks = vec![TaskSummary {
            id: "20260505143000123Ab5".to_string(),
            title: "Test task".to_string(),
        }];
        let result = parse_route_response("RESUME_TASK: 20260505", &tasks, None);
        match result {
            RouteDecision::ResumeTask { task_id } => {
                assert_eq!(task_id, "20260505143000123Ab5");
            }
            other => panic!("Expected ResumeTask, got {:?}", other),
        }
    }

    #[test]
    fn parse_resume_task_not_found_fallback() {
        let result = parse_route_response("RESUME_TASK: nonexistent", &[], None);
        assert!(matches!(result, RouteDecision::DirectAnswer));
    }

    #[test]
    fn parse_unknown_defaults_to_direct() {
        let result = parse_route_response("something random", &[], None);
        assert!(matches!(result, RouteDecision::DirectAnswer));
    }
}
