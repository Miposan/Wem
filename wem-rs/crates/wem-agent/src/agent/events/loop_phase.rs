//! 循环阶段 — 一轮之内的细粒度阶段（准备 / 等模型 / 执行工具 / 完成）。
//!
//! 出线的另一份同名（wem-protocol 的 event::Phase），由 daemon 投影过去。
//! 阶段之间允许怎么走也住这里：它是这个枚举自己的规则，循环只是照着执行——
//! 走到非法的一步就报错，整轮打断。

/// AgentLoop 当前处在哪一步。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopPhase {
    Initializing,
    PreparingStep,
    GeneratingModel,
    ExecutingTools,
    Completed,
    Cancelled,
    Failed,
}

impl LoopPhase {
    /// 只放行相邻阶段之间的转移（原地不动也算合法：同一阶段重复广播无副作用）。
    /// 跳步视为循环本身的错误，不静默放行
    pub(crate) fn can_advance_to(self, next: Self) -> bool {
        use LoopPhase::*;

        if self == next {
            return true;
        }

        matches!(
            (self, next),
            (Initializing, PreparingStep)
                | (Initializing, Cancelled)
                | (Initializing, Failed)
                | (PreparingStep, GeneratingModel)
                | (PreparingStep, Completed)
                | (PreparingStep, Cancelled)
                | (PreparingStep, Failed)
                | (GeneratingModel, ExecutingTools)
                | (GeneratingModel, Completed)
                | (GeneratingModel, Cancelled)
                | (GeneratingModel, Failed)
                | (ExecutingTools, PreparingStep)
                | (ExecutingTools, Cancelled)
                | (ExecutingTools, Failed)
        )
    }
}
