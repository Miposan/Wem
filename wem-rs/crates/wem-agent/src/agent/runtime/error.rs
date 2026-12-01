//! runtime 域的失败形态：一次 run 以 AgentError 收尾，panic 隔离出口把 payload
//! 还原成可读文案。循环本体、工具闸门、会话通知层三处都要隔离 panic，提取器
//! 住在这里而不是循环本体。

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("Invalid loop phase transition: {0}")]
    InvalidPhaseTransition(String),

    #[error("Provider request failed: {0}")]
    ProviderError(String),

    #[error("Event log write failed: {0}")]
    EventLog(String),

    #[error("Stream processing failed: {0}")]
    StreamError(String),

    /// 内部错误（panic 隔离的出口；正常路径不应产生）
    #[error("Internal error: {0}")]
    Internal(String),

    /// 上下文超长（provider 明确报告）——run 层做填账 + 就地压缩 + 重发一次
    #[error("Context too long: {0}")]
    ContextTooLong(String),

    /// 流中断且已有产出（断流保全的出口）：partial 内容由 run 层落盘，
    /// 轮次以可恢复错误收尾（不自动重放——内容会重复）
    #[error("Stream interrupted with partial output")]
    StreamInterrupted { text: String, thinking: String },
}

/// 从 panic payload 提取可读信息（panic! 的 &str 与 String 两种形态）
pub(crate) fn panic_message(payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&'static str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::panic_message;

    /// 两种 payload 都还原为可读文案
    #[test]
    fn panic_message_reads_both_payloads() {
        let p = std::panic::catch_unwind(|| panic!("boom")).unwrap_err();
        let p2 = std::panic::catch_unwind(|| panic!("{}", String::from("owned"))).unwrap_err();
        assert_eq!(panic_message(&p), "boom");
        assert_eq!(panic_message(&p2), "owned");
    }
}
