//! server.info 的返回：对面是哪个构建、说的是哪一版协议。
//!
//! 两个客户端连上时对比自己的 protocol_version：不一致说明对方的协议语义不同，
//! 最常见的情形是本机还跑着一个没重启的旧 daemon。构建版本（git 短哈希 +
//! dirty 标记）分辨不了这件事，它只说明「这是哪一次编译」。

use serde::{Deserialize, Serialize};

/// server.info 的返回。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    /// daemon 的构建版本（git 短哈希 + dirty 标记）
    pub version: String,
    /// 协议语义版本（wire::jsonrpc::PROTOCOL_VERSION）
    pub protocol_version: u32,
}
