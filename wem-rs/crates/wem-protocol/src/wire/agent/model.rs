//! 模型清单：可路由的名字、默认是哪个，以及从服务商现拉的名单。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// agent.model.list 的返回：客户端模型下拉的数据源。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ModelList {
    /// 可路由的模型名（所有供应商的能力声明里出现过的）
    pub models: Vec<String>,
    /// 默认模型名
    pub default_model: String,
}

/// agent.provider.models 的返回：配置界面按表单当前值探测回来的名单
///（拉取成功即说明地址和 key 都配对了）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderModels {
    pub models: Vec<String>,
}
