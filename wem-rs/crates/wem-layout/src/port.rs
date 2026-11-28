//! 连接端口的约定：这台机器上 daemon 监听哪个口，客户端连哪个口
//!
//! 端口不是报文的一部分，是「这台机器怎么摆」的一种，与数据根同一类。

use super::paths::is_dev;

/// 生产默认端口（对外文档口径不变）。改端口需要 daemon 和客户端同时改：
/// daemon 侧在 wem daemon --port 参数，客户端侧在 WEM_PORT 环境变量
pub const DEFAULT_PORT: u16 = 6809;

/// 当前构建的默认端口：生产 = DEFAULT_PORT，开发构建偏移一档——开发机上
/// dev daemon 和正式安装的 prod daemon 常常同时在跑，错开端口互不误连
/// （dev 探活连上旧 prod daemon 是最难排查的一类错乱）。WEM_PORT 仍然覆盖一切
pub fn default_port() -> u16 {
    if is_dev() {
        DEFAULT_PORT + 1
    } else {
        DEFAULT_PORT
    }
}
