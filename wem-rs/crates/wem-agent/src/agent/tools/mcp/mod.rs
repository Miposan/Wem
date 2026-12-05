//! MCP (Model Context Protocol) 客户端接入
//!
//! 文件按一条链路的一段分：
//! - transport — 怎么跟 server 说话：握手、重连、一次请求、各类等待的上界
//! - command — 怎么把配置里的命令起成进程：Windows 上按 PATH + PATHEXT 补全
//!   （npx 实为 npx.cmd，不补全就一律 program not found）
//! - manager — 连接与装配：让已连接的 server 集合与配置对齐，把每个 server 的
//!   整套工具原子替换进注册表
//! - capabilities — server 声明了哪些能力面，据此装配这个 server 的整套工具
//! - resources / prompts — 两个可选能力面的工具本体
//! - pagination — 清单翻页（四种 */list 共用）
//!
//! 名字仍从这里转出：crate 其余部分用 crate::agent::tools::mcp::McpRegistry，
//! 不必关心分到哪个文件。
//!
//! ## 工作流程
//!
//! 1. McpRegistry::sync() 让已连接的 server 集合与配置对齐：daemon 启动和
//!    配置热重载走同一个入口，新加的连接并装进注册表，删掉的断开并移出
//! 2. 每个 server 通过子进程（stdin/stdout）或 HTTP 通信，使用 MCP 协议握手
//! 3. 握手结果里声明的能力面决定装哪些工具：tools 一直都在，resources 与
//!    prompts 声明了才有（见 capabilities）
//! 4. 工具名一律 mcp__{server}__{name}，远端工具与能力面工具同一套前缀
//! 5. server 推来 tools / resources / prompts 的 list_changed 时，按 server
//!    把整组工具原子替换进注册表
//! 6. 连接、发现、调用各有耗时上界（见 transport）

mod capabilities;
mod command;
mod pagination;
mod prompts;
mod registry;
mod resources;
mod transport;

pub use registry::{McpRegistry, McpServerConfig};
