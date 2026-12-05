//! ArtifactStore — 工具产物的存储出口
//!
//! 落盘不是内核的职责：内核只产出「这条结果太大」的事实，业务决定存哪、
//! 存不存。实现住 wem-agent（会话数据目录的布局在那里）

use std::path::{Path, PathBuf};

use crate::vocabulary::ToolArtifactRef;

/// 存不了：原因如实带回，由调用方决定怎么留痕——落盘失败不把一次成功的
/// 工具调用变成错误，预览照发、只是没有全文路径
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ArtifactError(
    #[source]
    #[from]
    pub std::io::Error,
);

/// 工具产物的存储出口
#[async_trait::async_trait]
pub trait ArtifactStore: Send + Sync {
    /// 结果太大，你决定存哪、存不存；给我一个能取回的引用
    async fn put_text(&self, content: &str) -> Result<ToolArtifactRef, ArtifactError>;

    /// 二进制产出（图片、资源 blob）：同一目录按扩展名存，返回路径
    async fn put_binary(&self, bytes: &[u8], extension: &str) -> Result<PathBuf, ArtifactError>;

    /// 这个路径是不是你存过的产物。读到自己写的产物就不再落一次盘——
    /// 再落只会让模型在产物之间循环
    fn is_artifact(&self, path: &Path) -> bool;
}
