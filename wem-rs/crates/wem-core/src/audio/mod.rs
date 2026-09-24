//! Audio — 语音识别域
//!
//! 模块组织：
//! - dispatch — 统一入口（transcribe / status / warmup：选后端、校验、分发）
//! - selection — 后端选型（配置生效项，本地模型缺省回退）
//! - local — 本地后端（sherpa-onnx SenseVoice + VAD）
//! - openai — HTTP 后端（OpenAI 兼容端点）

pub mod dispatch;
pub mod local;
pub mod openai;
pub mod selection;

pub use dispatch::{status, transcribe, warmup};
