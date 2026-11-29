//! Audio — 语音识别域
//!
//! 模块组织：
//! - dispatch — 统一入口（transcribe / status：选后端、校验、分发）
//! - config — provider 配置（后端形态、单个 provider、audio 段）
//! - selection — 后端选型（配置生效项，本地模型缺省回退）
//! - local — 本地后端（sherpa-onnx SenseVoice + VAD）
//! - openai — HTTP 后端（OpenAI 兼容端点）

pub mod config;
pub mod dispatch;
pub mod local;
pub mod openai;
pub mod selection;

pub use config::{AudioBackend, AudioConfig, AudioProvider};
pub use dispatch::{ActiveBackend, AudioError, AudioStatus, TranscribeSegment, status, transcribe};
