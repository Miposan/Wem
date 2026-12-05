//! 模型可见文案的出口：system 段、注入提示、摘要请求。
//!
//! 文案是可配置 harness 的一部分，不是内核里的字符串——措辞住在业务侧
//!（wem-agent 的 DefaultPrompt），内核只管在正确的时机调正确的方法。
//! 不给默认实现：一给默认值，那段文案就变成事实上的产品文案，又漏回内核。

use std::path::Path;

use crate::agent::context::EnvironmentSnapshot;
use crate::agent::ledger::MessageKind;

/// 模型可见文案的出口。实现在业务侧；内核只决定「什么时候说」，不决定「说什么」
pub trait PromptText: Send + Sync {
    // ─── system 段（每步发给模型的 system） ───────────────────────

    /// 主 agent 身份段（角色定义 + 工作目录；不放时间——秒级时间戳会让前缀缓存失效）
    fn main_identity(&self, working_dir: &Path) -> String;
    /// 子 agent 身份段：被派出去执行任务的 agent，产出交回启动者
    fn sub_agent_identity(&self, parent: &str, task_summary: &str) -> String;
    /// 复制子 agent 的身份段：上下文克隆自启动者当时的现场
    fn copy_identity(&self, parent: &str, task_summary: &str) -> String;
    /// 全局助手身份段
    fn assistant_identity(&self, working_dir: &Path) -> String;
    /// 全局助手的行为规则
    fn assistant_rules(&self) -> String;
    /// 主 agent 的行为规则
    fn rules(&self) -> String;
    /// 子 agent 的精简规则（随身份 override 一起追加）
    fn sub_agent_rules(&self) -> String;
    /// 安全段（与角色定义分离：override 也不该失去安全底线）
    fn safety(&self) -> String;
    /// 工具指南段：本 Step 可用工具的使用说明（guides = 工具名 + 用法）
    fn tools_section(&self, guides: &[(&str, &str)]) -> String;
    /// 文件夹说明书整段（AGENTS.md 系列；truncated = 总量超限被截断）
    fn folder_doc(&self, entries: &[(&Path, &str)], truncated: bool) -> String;
    /// 环境块的初始段（首次组装进 system 静态尾部）
    fn environment_block(&self, snapshot: &EnvironmentSnapshot) -> String;
    /// 环境变化的注入段（进消息流）
    fn environment_update(&self, snapshot: &EnvironmentSnapshot) -> String;

    // ─── 注入提示（框架塞进消息流的私话） ─────────────────────────

    /// 子 agent 想结束但没交报告时的催促
    fn nudge_stalled(&self) -> String;
    /// 一批工具调用结构坏掉、整批丢弃时给模型的说明（errors = 各条错误）
    fn tool_calls_incomplete(&self, errors: &str) -> String;
    /// 取消导致没执行的调用补的结果
    fn cancelled_tool_result(&self) -> String;
    /// stop hook 拒绝收尾时注入的理由
    fn stop_hook_block(&self, reason: &str) -> String;
    /// 压缩多次仍接近窗口上限的警告
    fn compact_stalled(&self) -> String;
    /// 机械折叠的摘要：丢了什么、留了什么（正文按来源标注）
    fn fold_digest(&self, digest: &FoldDigest) -> String;
    /// 重复工具结果的占位（指向上文那条原文）
    fn repeat_result_stub(&self) -> String;
    /// 找不到对应调用的工具结果的占位
    fn lost_result_placeholder(&self, tool_use_id: &str) -> String;
    /// daemon 退休时对在跑任务的交代（None = 没有在跑的任务）
    fn task_interruption(&self, running: &[TaskLine<'_>]) -> Option<String>;
    /// 后台任务的进度报告（elapsed = 已运行时长的可读写法）
    fn background_progress(&self, elapsed: &str, tail: &str) -> String;
    /// 后台任务长时间没动静的提醒
    fn background_silent(&self, elapsed: &str, tail: &str) -> String;
    /// 作业超过时限被框架停下时的完成通知（带任务摘要）
    fn background_timed_out(&self, summary: &str) -> String;

    /// 非 vision 模型的图片降级文案：模型收到的文字占位（发图会被 400，
    /// 宁可降级让它知道「这里原本有一张图」）
    fn no_vision_support(&self) -> String;

    // ─── 摘要（压缩时被调用的模型） ───────────────────────────────

    /// 摘要指令（接在真实请求前缀后面；files = 本次对话动过的文件清单）
    fn summary_request(&self, files: &str) -> String;
    /// 摘要产物写回历史时的包装
    fn earlier_summary(&self, summary: &str) -> String;
    /// 摘要里「动过的文件」那一行的标记：上一版 checkpoint 靠它继承文件轨迹
    fn files_touched_marker(&self) -> &str;
}

/// 机械折叠的数据面：丢了什么、留了哪些正文（内核算数，措辞归实现）
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FoldDigest {
    pub dropped_results: usize,
    pub dropped_bytes: usize,
    pub dropped_errors: usize,
    pub dropped_reasoning: usize,
    /// 保留下来的对话正文：(来源种类, 正文)
    pub kept: Vec<(MessageKind, String)>,
}

/// 退休交代里的一条在跑任务
pub struct TaskLine<'a> {
    pub summary: &'a str,
    pub id: &'a str,
}
