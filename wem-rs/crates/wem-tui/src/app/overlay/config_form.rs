//! ConfigForm — /config 配置表单状态（列表 → provider / MCP server 编辑 → 选择）
//!
//! 对齐 Cherry Studio 的配置流：先配 provider（连接），再从服务商拉取模型
//! 列表（拉取成功 = 地址和 key 都对，兼作连接测试），最后选定默认模型。
//! provider 之后是 MCP server 一节：增删改与「这个 server 为什么连不上」都在
//! 同一张表单里，保存即热重载。
//!
//! 交互模型（对标 Claude Code 的终端表单习惯）：
//! - 列表页：默认模型行 + provider 列表 + MCP server 列表 + 「＋ 新增 MCP
//!   server」一路 ↑↓ 导航；Enter 按行类型分发（默认模型行 → 选模型层，
//!   provider 行 / MCP 行 → 各自的编辑页，新增行 → 选形态层）；a 新增（按
//!   光标所在节）、d 删整段（不可撤销，按两下才真删）、s 或 Ctrl+S 保存
//! - 编辑页：↑↓ 选字段；文本字段 Enter 进编辑态（字符输入 / Backspace /
//!   Enter 确认 / Esc 取消）；协议用 ←→ 切换；模型行 Enter 改名、空格切
//!   视觉开关、d 删除；r 从服务商拉取模型（进拉取结果层）；Esc 回列表
//! - MCP 编辑页（McpEdit）：字段顺序由 mcp_fields 按形态展开，文本字段同
//!   编辑页；形态用 ←→ 切换、a 在当前列表尾部加一行（与「＋ 添加」行同一
//!   个动作）、d 删当前列表行、s 或 Ctrl+S 保存
//! - 拉取结果层（PickModel）：远端模型列表，Enter 添加进表单（可连续加），
//!   Esc 回编辑页
//! - 形态层（PickMcpShape）：新增 MCP server 先选 stdio / HTTP，Enter 定下
//!   形态并直接进编辑页
//! - 默认模型层（PickDefault）：全部已配模型中选一个，Enter 选定回列表
//!
//! 有未保存改动时（dirty），三张配置页底行常驻一行「未保存 · 按 s 保存」：
//! 保存回执会被下一次操作清掉，而「还没存」这件事一直成立（填完直接 Esc
//! 走人的用户，只有这一行还在提醒他）

use std::collections::HashMap;
use std::time::Instant;

use serde_json::{Value, json};

use crate::app::App;

/// 协议选项（与后端 WireApi 一一对应，循环切换用）
/// 协议选项（←→ 切换）：名字从协议层的 WireApi 派生——手抄一份的下场是
/// 加了新协议没人提醒，表单里永远切不到
pub fn wires() -> [&'static str; 3] {
    let mut out = [""; 3];
    for (i, w) in wem_protocol::agent::provider::WireApi::ALL
        .into_iter()
        .enumerate()
    {
        out[i] = w.as_str();
    }
    out
}

// ─── 表单数据 ──────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct ModelForm {
    pub id: String,
    pub vision: bool,
    /// 上下文窗口（token 数）。None = 未声明，用全局默认
    pub ctx: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderForm {
    pub id: String,
    pub name: String,
    pub wire: String,
    pub base_url: String,
    /// 打码值（***尾4）= 未修改原样传回；空串 = 清除；其他 = 新 key
    pub api_key: String,
    pub env_key: String,
    pub models: Vec<ModelForm>,
    /// 已存在的 provider 锁定 id（改 id 会导致旧 key 还原匹配失败）
    pub id_locked: bool,
    /// 读进来的原始 JSON（表单没展示的字段原样带回去）。表单是一张视图，
    /// 不是数据模型：reasoning_effort / thinking_* / max_tokens / temperature /
    /// http_headers 这些只可能手改 wem.json 的字段，保存时不能被抹掉
    pub raw: Value,
}

/// 编辑页的字段行（纵向导航的目标）。env_key 不在表单里（进阶用法手改
/// wem.json；表单保存时数据原样透传，不会被抹掉）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldRow {
    Id,
    Name,
    Wire,
    BaseUrl,
    ApiKey,
    /// 模型行：id 编辑 + 视觉开关
    Model(usize),
    /// 模型行附带的上下文窗口编辑（数字；每个模型占两个导航位）
    ModelCtx(usize),
    AddModel,
}

impl FieldRow {
    fn next(&self, model_count: usize) -> FieldRow {
        match self {
            Self::Id => Self::Name,
            Self::Name => Self::Wire,
            Self::Wire => Self::BaseUrl,
            Self::BaseUrl => Self::ApiKey,
            Self::ApiKey => {
                if model_count > 0 {
                    Self::Model(0)
                } else {
                    Self::AddModel
                }
            }
            Self::Model(i) => Self::ModelCtx(*i),
            Self::ModelCtx(i) => {
                if i + 1 < model_count {
                    Self::Model(i + 1)
                } else {
                    Self::AddModel
                }
            }
            Self::AddModel => Self::AddModel,
        }
    }

    fn prev(&self, model_count: usize) -> FieldRow {
        match self {
            Self::Id => Self::Id,
            Self::Name => Self::Id,
            Self::Wire => Self::Name,
            Self::BaseUrl => Self::Wire,
            Self::ApiKey => Self::BaseUrl,
            Self::Model(i) => {
                if *i == 0 {
                    Self::ApiKey
                } else {
                    Self::ModelCtx(i - 1)
                }
            }
            Self::ModelCtx(i) => Self::Model(*i),
            Self::AddModel => {
                if model_count > 0 {
                    Self::ModelCtx(model_count - 1)
                } else {
                    Self::ApiKey
                }
            }
        }
    }
}

/// 列表页的导航行。「默认模型」是列表第一项——选默认模型和配 provider
/// 同级（最终使用的正是一个具体模型），一路 ↑↓，Enter 按行类型分发
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListRow {
    DefaultModel,
    Provider(usize),
    Mcp(usize),
    /// MCP 节的「＋ 新增 MCP server」行。还没有 server 时它是这一节唯一的
    /// 落点——没有行可站，新增动作就无从作用（a 按所在节分发）
    AddMcp,
}

impl ListRow {
    fn next(self, provider_count: usize, mcp_count: usize) -> Self {
        match self {
            Self::DefaultModel if provider_count > 0 => Self::Provider(0),
            Self::DefaultModel if mcp_count > 0 => Self::Mcp(0),
            Self::DefaultModel => Self::AddMcp,
            Self::Provider(i) if i + 1 < provider_count => Self::Provider(i + 1),
            Self::Provider(_) if mcp_count > 0 => Self::Mcp(0),
            Self::Provider(_) => Self::AddMcp,
            Self::Mcp(i) if i + 1 < mcp_count => Self::Mcp(i + 1),
            Self::Mcp(_) | Self::AddMcp => Self::AddMcp,
        }
    }

    fn prev(self, provider_count: usize, mcp_count: usize) -> Self {
        match self {
            Self::DefaultModel => Self::DefaultModel,
            Self::Provider(0) => Self::DefaultModel,
            Self::Provider(i) => Self::Provider(i - 1),
            Self::Mcp(0) if provider_count > 0 => Self::Provider(provider_count - 1),
            Self::Mcp(0) => Self::DefaultModel,
            Self::Mcp(i) => Self::Mcp(i - 1),
            Self::AddMcp if mcp_count > 0 => Self::Mcp(mcp_count - 1),
            Self::AddMcp if provider_count > 0 => Self::Provider(provider_count - 1),
            Self::AddMcp => Self::DefaultModel,
        }
    }
}

// ─── MCP server ───────────────────────────────────────────────

/// MCP server 的形态，与 McpServerConfig 的判定同一口径：url 有值就是 HTTP，
/// 否则是 stdio 的子进程（command / args / env）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpShape {
    Stdio,
    Http,
}

impl McpShape {
    /// 全部形态（新增时的选择层照这个顺序列）
    pub const ALL: [Self; 2] = [Self::Stdio, Self::Http];

    pub fn label(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
        }
    }

    /// 选择层回填：候选是 label 字符串，认不出来的当作没选（不猜）
    fn from_label(label: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|shape| shape.label() == label)
    }

    /// ←→ 切换。只有两个形态，两个方向都是「切到另一个」
    fn toggled(self) -> Self {
        match self {
            Self::Stdio => Self::Http,
            Self::Http => Self::Stdio,
        }
    }
}

/// MCP 编辑页里的列表节。三节的行都是一个文本位，区别只在落盘时写进哪个
/// 字段：参数原样一条一行，环境变量与请求头按 KEY=VALUE 拆成 map
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpList {
    Args,
    Env,
    Headers,
}

/// 列表节的显示名（编辑页标签、添加行、错误信息共用一份）
pub fn mcp_list_label(which: McpList) -> &'static str {
    match which {
        McpList::Args => "参数",
        McpList::Env => "环境变量",
        McpList::Headers => "请求头",
    }
}

/// MCP 编辑页的字段行。列表节按形态出现（stdio：命令 + 参数 + 环境变量；
/// HTTP：地址 + 请求头），顺序由 mcp_fields 展开——导航与渲染都读它，不各
/// 写一张映射表
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpField {
    Name,
    Shape,
    Command,
    Url,
    /// 某一节的第几行
    Row(McpList, usize),
    /// 某一节末尾的「＋ 添加」行
    Add(McpList),
}

/// 编辑页的字段顺序：名字、形态、命令或地址，再逐节列出行与「＋ 添加」。
/// 空列表也有一个添加行——它是这一节唯一的落点
pub fn mcp_fields(form: &McpServerForm) -> Vec<McpField> {
    let mut out = vec![McpField::Name, McpField::Shape];
    let push_list = |out: &mut Vec<McpField>, which: McpList, len: usize| {
        out.extend((0..len).map(|i| McpField::Row(which, i)));
        out.push(McpField::Add(which));
    };
    match form.shape {
        McpShape::Stdio => {
            out.push(McpField::Command);
            push_list(&mut out, McpList::Args, form.args.len());
            push_list(&mut out, McpList::Env, form.env.len());
        }
        McpShape::Http => {
            out.push(McpField::Url);
            push_list(&mut out, McpList::Headers, form.headers.len());
        }
    }
    out
}

/// 单个 MCP server 的表单视图。三个列表都是「一行一个文本」：参数原样一行
/// 一条，环境变量与请求头一行一条 KEY=VALUE（配置里是 map，落盘时才拆）
#[derive(Debug, Clone, PartialEq)]
pub struct McpServerForm {
    pub name: String,
    pub shape: McpShape,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<String>,
    pub url: String,
    pub headers: Vec<String>,
}

impl McpServerForm {
    /// 空白 server：形态定下，字段留给编辑页填
    pub fn new(shape: McpShape) -> Self {
        Self {
            name: String::new(),
            shape,
            command: String::new(),
            args: Vec::new(),
            env: Vec::new(),
            url: String::new(),
            headers: Vec::new(),
        }
    }

    /// 列表页的「连什么」：stdio 是命令带参数，HTTP 是地址
    pub fn endpoint(&self) -> String {
        match self.shape {
            McpShape::Stdio => {
                let mut parts = vec![self.command.clone()];
                parts.extend(self.args.iter().cloned());
                parts.join(" ")
            }
            McpShape::Http => self.url.clone(),
        }
    }

    fn list(&self, which: McpList) -> &[String] {
        match which {
            McpList::Args => &self.args,
            McpList::Env => &self.env,
            McpList::Headers => &self.headers,
        }
    }

    fn list_mut(&mut self, which: McpList) -> &mut Vec<String> {
        match which {
            McpList::Args => &mut self.args,
            McpList::Env => &mut self.env,
            McpList::Headers => &mut self.headers,
        }
    }

    /// agent.config.read 里的一项 → 表单
    fn from_json(value: &Value) -> Self {
        let lines = |key: &str| -> Vec<String> {
            value
                .get(key)
                .and_then(|v| v.as_object())
                .map(|map| {
                    map.iter()
                        .map(|(name, value)| {
                            format!("{name}={}", value.as_str().unwrap_or_default())
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let url = value
            .get("url")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        Self {
            name: value
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            shape: if url.is_some() {
                McpShape::Http
            } else {
                McpShape::Stdio
            },
            command: value
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            args: value
                .get("args")
                .and_then(|v| v.as_array())
                .map(|args| {
                    args.iter()
                        .map(|arg| arg.as_str().unwrap_or_default().to_string())
                        .collect()
                })
                .unwrap_or_default(),
            env: lines("env"),
            url: url.unwrap_or_default(),
            headers: lines("headers"),
        }
    }

    /// 表单 → 配置里的一项。只写这个形态用得上的字段（stdio 不落 url，HTTP
    /// 不落 command / args / env），wem.json 里不留无意义的空节
    fn to_json(&self) -> Result<Value, String> {
        let mut obj = serde_json::Map::new();
        obj.insert("name".into(), json!(self.name));
        match self.shape {
            McpShape::Stdio => {
                obj.insert("command".into(), json!(self.command));
                if !self.args.is_empty() {
                    obj.insert("args".into(), json!(self.args));
                }
                let env = self.pairs(&self.env, McpList::Env)?;
                if !env.is_empty() {
                    obj.insert("env".into(), json!(env));
                }
            }
            McpShape::Http => {
                obj.insert("url".into(), json!(self.url));
                let headers = self.pairs(&self.headers, McpList::Headers)?;
                if !headers.is_empty() {
                    obj.insert("headers".into(), json!(headers));
                }
            }
        }
        Ok(Value::Object(obj))
    }

    /// KEY=VALUE 行 → map。表达不出来的行在这里退回（缺 = / 键名为空 / 键重复），
    /// 一条都不静默丢掉：用户改完那一行再存
    fn pairs(&self, lines: &[String], which: McpList) -> Result<HashMap<String, String>, String> {
        let field = mcp_list_label(which);
        let mut map = HashMap::new();
        for line in lines {
            let Some((key, value)) = line.split_once('=') else {
                return Err(format!(
                    "MCP server '{}' 的{field}行要写成 KEY=VALUE：{line}",
                    self.name
                ));
            };
            let key = key.trim();
            if key.is_empty() {
                return Err(format!(
                    "MCP server '{}' 的{field}行缺少键名：{line}",
                    self.name
                ));
            }
            if map.insert(key.to_string(), value.to_string()).is_some() {
                return Err(format!(
                    "MCP server '{}' 的{field}重复了键 {key}",
                    self.name
                ));
            }
        }
        Ok(map)
    }
}

/// 一行 KEY=VALUE 的键名——只在这行的值被打码时返回（*** 开头 = daemon 没给
/// 原文）。这类行进编辑态只带键名：值那格原样回传会被 daemon 当成「没改动」
/// 整个还原回去，用户接着敲在打码值后面的新密钥就白敲了
fn masked_row_key(line: &str) -> Option<String> {
    let (key, value) = line.split_once('=')?;
    wem_protocol::config::is_masked_key(value).then(|| key.to_string())
}

// ─── 状态 ─────────────────────────────────────────────────────

/// 表单所在层
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigStage {
    /// provider 列表（含顶部默认模型行）
    List,
    /// 单个 provider 的字段编辑
    Edit,
    /// 单个 MCP server 的字段编辑
    McpEdit,
    /// 远端模型列表（编辑页 r 拉取的结果；Enter 添加进表单）
    PickModel,
    /// 新增 MCP server 前的形态选择（Enter 定下形态并进编辑页）
    PickMcpShape,
    /// 默认模型选择（全部已配模型中选一个）
    PickDefault,
}

/// 列表页整段删除的确认窗口：第一次 d 只把这一行变成「再按 d 确认删除」，
/// 窗口内第二击才真删。3 秒同退出武装窗口（QUIT_ARM_WINDOW）的量级——够跟
/// 上手速，又不至于让几秒前的一次误触仍然生效
const DELETE_ARM_WINDOW: std::time::Duration = std::time::Duration::from_secs(3);

pub struct ConfigFormState {
    pub stage: ConfigStage,
    pub providers: Vec<ProviderForm>,
    pub mcp_servers: Vec<McpServerForm>,
    /// MCP 失败原因（server 名 → daemon 给的原因）。agent.mcp.status 只列没
    /// 连上的 server——「没有」不等于「原因为空」
    pub mcp_failures: HashMap<String, String>,
    pub default_model: String,
    /// 列表页选中行
    pub list_row: ListRow,
    /// 编辑页当前字段
    pub field: FieldRow,
    /// MCP 编辑页当前字段（与 field 按 stage 二者其一有效）
    pub mcp_field: McpField,
    /// 行内编辑缓冲（Some = 编辑态；None = 字段导航态）
    pub editing: Option<String>,
    /// 选择层（PickModel/PickDefault）的候选与选中索引
    pub pick_items: Vec<String>,
    pub pick_selected: usize,
    /// 选择层的过滤词（字符输入过滤候选；空 = 全部）
    pub pick_filter: String,
    /// 保存反馈（成功/失败消息，下一次操作清除）
    pub message: Option<String>,
    /// 有未保存改动（编辑/增删后置位，保存成功清零；据此做退出二次确认）
    pub dirty: bool,
    /// 退出确认已解锁（有未保存改动时第二次 Esc 才真退出）
    exit_armed: bool,
    /// 列表页整段删除的武装时刻（第一次 d 记下，窗口内第二击才真删）。
    /// 只存时刻不存布尔：过期与否在判断时现算，不需要定时器去清
    delete_armed_at: Option<Instant>,
}

impl ConfigFormState {
    pub fn new() -> Self {
        Self {
            stage: ConfigStage::List,
            providers: Vec::new(),
            mcp_servers: Vec::new(),
            mcp_failures: HashMap::new(),
            default_model: String::new(),
            list_row: ListRow::DefaultModel,
            field: FieldRow::Id,
            mcp_field: McpField::Name,
            editing: None,
            pick_items: Vec::new(),
            pick_selected: 0,
            pick_filter: String::new(),
            message: None,
            dirty: false,
            exit_armed: false,
            delete_armed_at: None,
        }
    }

    /// 全部模型候选（默认模型选择层的范围）
    pub fn all_models(&self) -> Vec<String> {
        self.providers
            .iter()
            .flat_map(|p| p.models.iter().map(|m| m.id.clone()))
            .collect()
    }

    /// 列表页的「再按 d 确认删除」是否仍然有效。判据只看时刻：窗口过了即使
    /// 没按键也为假，行上的那句提示随之消失
    pub fn delete_confirm_live(&self) -> bool {
        self.delete_armed_at
            .is_some_and(|at| at.elapsed() < DELETE_ARM_WINDOW)
    }

    /// 选择层过滤后的候选（子串匹配，大小写不敏感；filter 空 = 全部）
    pub fn filtered_pick_items(&self) -> Vec<&str> {
        let needle = self.pick_filter.to_lowercase();
        self.pick_items
            .iter()
            .filter(|m| super::fuzzy_contains(m, &needle))
            .map(String::as_str)
            .collect()
    }

    /// 保存前本地校验：返回 Some(人话错误) = 有必填字段没填好，不发请求
    /// （省得打到服务端再弹一个笼统的参数错误）
    pub fn validate(&self) -> Option<String> {
        for (i, p) in self.providers.iter().enumerate() {
            let which = if p.name.is_empty() {
                format!("#{}", i + 1)
            } else {
                format!("{}（#{}）", p.name, i + 1)
            };
            if p.id.trim().is_empty() {
                return Some(format!("provider {which} 的标识（id）为空"));
            }
            if p.base_url.trim().is_empty() {
                return Some(format!("provider {which} 的接口地址为空"));
            }
        }
        None
    }

    /// 当前编辑的 provider（编辑页/拉取层必然停在某个 provider 行上）
    fn current(&self) -> Option<&ProviderForm> {
        match self.list_row {
            ListRow::Provider(i) => self.providers.get(i),
            ListRow::DefaultModel | ListRow::Mcp(_) | ListRow::AddMcp => None,
        }
    }

    /// 当前字段的显示值（编辑态显示缓冲；导航态显示存储值）
    fn field_value(&self) -> String {
        let Some(p) = self.current() else {
            return String::new();
        };
        if let Some(buf) = &self.editing {
            return buf.clone();
        }
        match self.field {
            FieldRow::Id => p.id.clone(),
            FieldRow::Name => p.name.clone(),
            FieldRow::BaseUrl => p.base_url.clone(),
            FieldRow::ApiKey => p.api_key.clone(),
            FieldRow::Wire => p.wire.clone(),
            FieldRow::Model(i) => p.models.get(i).map(|m| m.id.clone()).unwrap_or_default(),
            FieldRow::ModelCtx(i) => p
                .models
                .get(i)
                .map(|m| m.ctx.map(|c| c.to_string()).unwrap_or_default())
                .unwrap_or_default(),
            _ => String::new(),
        }
    }

    /// MCP 编辑页当前字段的显示值（编辑态显示缓冲；导航态显示存储值）。
    /// 形态与「＋ 添加」不是文本位，显示空
    pub fn mcp_value(&self) -> String {
        if let Some(buf) = &self.editing {
            return buf.clone();
        }
        let Some(server) = self.mcp_form() else {
            return String::new();
        };
        match self.mcp_field {
            McpField::Name => server.name.clone(),
            McpField::Command => server.command.clone(),
            McpField::Url => server.url.clone(),
            McpField::Row(which, i) => server.list(which).get(i).cloned().unwrap_or_default(),
            McpField::Shape | McpField::Add(_) => String::new(),
        }
    }

    /// 进编辑态的初始缓冲。密钥行（值被打码）只带「键名=」，值那格留给用户重打
    fn mcp_edit_seed(&self) -> String {
        let value = self.mcp_value();
        if !matches!(self.mcp_field, McpField::Row(..)) {
            return value;
        }
        match masked_row_key(&value) {
            Some(key) => format!("{key}="),
            None => value,
        }
    }

    /// 光标停在的被 daemon 打码的密文行上（值以 *** 开头）。这一行的 Enter
    /// 有非默认语义——什么都不输就是保持旧值，键位行要把它说出来
    pub fn mcp_field_masked(&self) -> bool {
        let McpField::Row(which, i) = self.mcp_field else {
            return false;
        };
        let Some(server) = self.mcp_form() else {
            return false;
        };
        server
            .list(which)
            .get(i)
            .is_some_and(|line| masked_row_key(line).is_some())
    }

    /// 确认编辑（Enter）。api_key 例外：空缓冲 = 取消——没输入就是没改动，
    /// 不让「看一眼」变成「清掉 key」（真要清除用编辑态 Ctrl+K）
    fn commit_or_cancel_edit(&mut self) {
        if self.stage == ConfigStage::Edit
            && self.field == FieldRow::ApiKey
            && self.editing.as_deref().is_some_and(str::is_empty)
        {
            self.editing = None;
            return;
        }
        self.commit_edit();
    }

    /// 确认编辑：把缓冲写回字段（写入即视为有未保存改动）。两级表单各有一套
    /// 字段，按所在层分发
    fn commit_edit(&mut self) {
        let Some(buf) = self.editing.take() else {
            return;
        };
        if self.stage == ConfigStage::McpEdit {
            self.commit_mcp_edit(buf);
            return;
        }
        let field = self.field;
        let Some(p) = self.current_mut() else { return };
        match field {
            FieldRow::Id => p.id = buf,
            FieldRow::Name => p.name = buf,
            FieldRow::BaseUrl => p.base_url = buf,
            FieldRow::ApiKey => p.api_key = buf,
            FieldRow::Model(i) => {
                if let Some(m) = p.models.get_mut(i) {
                    m.id = buf;
                }
            }
            FieldRow::ModelCtx(i) => {
                if let Some(m) = p.models.get_mut(i) {
                    // 空串 = 未声明（用全局默认）；非数字 = 不动（留原值）
                    let trimmed = buf.trim();
                    if trimmed.is_empty() {
                        m.ctx = None;
                    } else if let Ok(n) = trimmed.parse::<u32>() {
                        m.ctx = Some(n);
                    }
                }
            }
            _ => {}
        }
        self.dirty = true;
    }

    /// 确认 MCP 编辑页的编辑缓冲
    fn commit_mcp_edit(&mut self, buf: String) {
        let field = self.mcp_field;
        let Some(server) = self.mcp_form_mut() else {
            return;
        };
        match field {
            McpField::Name => server.name = buf,
            McpField::Command => server.command = buf,
            McpField::Url => server.url = buf,
            McpField::Row(which, i) => {
                let Some(slot) = server.list_mut(which).get_mut(i) else {
                    return;
                };
                // 打码的密钥行只带「键名=」进来（见 masked_row_key）：值没填就是
                // 没改动，旧密钥原样保住；真要清掉整行按 d
                if masked_row_key(slot).is_some_and(|key| buf == format!("{key}=")) {
                    return;
                }
                *slot = buf;
            }
            McpField::Shape | McpField::Add(_) => {}
        }
        self.dirty = true;
    }

    /// Tab：确认后跳下一字段。provider 编辑页与 MCP 编辑页各有一套字段顺序
    fn advance_field(&mut self) {
        if self.stage == ConfigStage::McpEdit {
            self.step_mcp_field(true);
            return;
        }
        let n = self.current().map(|p| p.models.len()).unwrap_or(0);
        self.field = self.field.next(n);
    }

    /// MCP 编辑页的字段步进（↑↓ 与 Tab 共用）。顺序读 mcp_fields，到头不环绕
    fn step_mcp_field(&mut self, forward: bool) {
        let Some(server) = self.mcp_form() else {
            return;
        };
        let fields = mcp_fields(server);
        // 切过形态的老字段可能已不在列表里（如 stdio 的 Row(Env, i)）：落到
        // 第一个字段，用户再往下走
        let pos = fields
            .iter()
            .position(|f| *f == self.mcp_field)
            .unwrap_or(0);
        let next = if forward {
            (pos + 1).min(fields.len() - 1)
        } else {
            pos.saturating_sub(1)
        };
        self.mcp_field = fields[next];
    }

    /// a 作用的列表节：光标停在哪一节的行 / 添加行上就是那一节；停在单值字段
    /// （名字 / 形态 / 命令 / 地址）时按形态落：命令行之后是参数，地址之后是
    /// 请求头——加一行不必先把光标搬到「＋ 添加」行
    fn mcp_active_list(&self) -> McpList {
        match self.mcp_field {
            McpField::Row(which, _) | McpField::Add(which) => which,
            McpField::Name | McpField::Shape | McpField::Command => McpList::Args,
            McpField::Url => McpList::Headers,
        }
    }

    /// 在某节末尾插入一条空行并直接进编辑态（「＋ 添加」行的 Enter 与 a 共用
    /// 这一个动作，两条入口不该各写一遍建行逻辑）
    fn add_mcp_row(&mut self, which: McpList) {
        let Some(server) = self.mcp_form_mut() else {
            return;
        };
        let list = server.list_mut(which);
        list.push(String::new());
        let index = list.len() - 1;
        self.mcp_field = McpField::Row(which, index);
        self.editing = Some(String::new());
        self.dirty = true;
    }

    fn current_mut(&mut self) -> Option<&mut ProviderForm> {
        match self.list_row {
            ListRow::Provider(i) => self.providers.get_mut(i),
            ListRow::DefaultModel | ListRow::Mcp(_) | ListRow::AddMcp => None,
        }
    }

    /// MCP 编辑页正在改的 server（编辑页必然停在某个 MCP 行上）
    fn mcp_form(&self) -> Option<&McpServerForm> {
        match self.list_row {
            ListRow::Mcp(i) => self.mcp_servers.get(i),
            ListRow::DefaultModel | ListRow::Provider(_) | ListRow::AddMcp => None,
        }
    }

    fn mcp_form_mut(&mut self) -> Option<&mut McpServerForm> {
        match self.list_row {
            ListRow::Mcp(i) => self.mcp_servers.get_mut(i),
            ListRow::DefaultModel | ListRow::Provider(_) | ListRow::AddMcp => None,
        }
    }
}

impl Default for ConfigFormState {
    fn default() -> Self {
        Self::new()
    }
}

// ─── JSON ↔ 表单转换 ──────────────────────────────────────────

/// agent.config.read 的 JSON（api_key 打码）→ 表单
pub fn from_json(agent: &Value) -> ConfigFormState {
    let mut form = ConfigFormState::new();
    form.default_model = agent
        .get("default_model")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if let Some(arr) = agent.get("providers").and_then(|v| v.as_array()) {
        for p in arr {
            let models = p
                .get("models")
                .and_then(|v| v.as_array())
                .map(|ms| {
                    ms.iter()
                        .map(|m| match m {
                            Value::String(s) => ModelForm {
                                id: s.clone(),
                                vision: false,
                                ctx: None,
                            },
                            obj => ModelForm {
                                id: obj
                                    .get("id")
                                    .and_then(|i| i.as_str())
                                    .unwrap_or_default()
                                    .to_string(),
                                vision: obj
                                    .get("vision")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false),
                                ctx: obj.get("ctx").and_then(|v| v.as_u64()).map(|n| n as u32),
                            },
                        })
                        .collect()
                })
                .unwrap_or_default();
            form.providers.push(ProviderForm {
                id: p
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                name: p
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                wire: p
                    .get("wire")
                    .and_then(|v| v.as_str())
                    .unwrap_or("chat")
                    .to_string(),
                base_url: p
                    .get("base_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                api_key: p
                    .get("api_key")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                env_key: p
                    .get("env_key")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                models,
                id_locked: true,
                raw: p.clone(),
            });
        }
    }
    if let Some(arr) = agent.get("mcp_servers").and_then(|v| v.as_array()) {
        form.mcp_servers = arr.iter().map(McpServerForm::from_json).collect();
    }
    form
}

/// 表单 → agent.config.write 的 JSON（只带表单管的这几节；key 的 ***打码值
/// 原样传回，daemon 端还原成旧值）。
///
/// 会退回的只有表达不出来的输入（MCP 的 KEY=VALUE 行）：静默丢内容比报错更
/// 难查，也丢不起
pub fn to_json(form: &ConfigFormState) -> Result<Value, String> {
    let providers: Vec<Value> = form
        .providers
        .iter()
        .map(|p| {
            let models: Vec<Value> = p
                .models
                .iter()
                .map(|m| {
                    // 无能力声明 = 纯字符串；有任一能力才用对象形态，且只写非默认
                    // 字段（vision=false / ctx=None 不落盘，避免 wem.json 噪音）
                    match (m.vision, m.ctx) {
                        (false, None) => json!(m.id),
                        (vision, ctx) => {
                            let mut obj = serde_json::Map::new();
                            obj.insert("id".into(), json!(m.id));
                            if vision {
                                obj.insert("vision".into(), json!(true));
                            }
                            if let Some(c) = ctx {
                                obj.insert("ctx".into(), json!(c));
                            }
                            Value::Object(obj)
                        }
                    }
                })
                .collect();
            // 从原始对象出发，只覆盖表单管的字段：未展示的字段原样保留
            //（此前直接 json!({...}) 重建，等于把没展示的字段全删了）
            let mut obj = match &p.raw {
                Value::Object(m) => m.clone(),
                _ => serde_json::Map::new(),
            };
            obj.insert("id".into(), json!(p.id));
            obj.insert("name".into(), json!(p.name));
            obj.insert("wire".into(), json!(p.wire));
            obj.insert("base_url".into(), json!(p.base_url));
            obj.insert("api_key".into(), json!(p.api_key));
            obj.insert("env_key".into(), json!(p.env_key));
            obj.insert("models".into(), json!(models));
            Value::Object(obj)
        })
        .collect();
    let mcp_servers = form
        .mcp_servers
        .iter()
        .map(McpServerForm::to_json)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({
        "default_model": form.default_model,
        "providers": providers,
        "mcp_servers": mcp_servers,
    }))
}

// ─── 按键处理（impl App；纯状态操作，渲染与 IO 在别处）────────

impl App {
    /// /config 浮层按键总入口
    pub(crate) fn handle_config_key(&mut self, key: crossterm::event::KeyEvent) {
        use crossterm::event::{KeyCode, KeyModifiers};

        // 编辑态优先：Esc 取消、Enter 确认（都不借缓冲），其余进缓冲编辑
        if self.config_form.editing.is_some() {
            match key.code {
                KeyCode::Esc => self.config_form.editing = None,
                // 确认（api_key 空缓冲 = 取消，见 commit_or_cancel_edit）
                KeyCode::Enter => self.config_form.commit_or_cancel_edit(),
                // Tab：确认并跳下一字段（表单流转惯例，整张表单一路 Tab 填完）
                KeyCode::Tab => {
                    self.config_form.commit_or_cancel_edit();
                    self.config_form.advance_field();
                }
                // Ctrl+K：api_key 专用「清除」（置空确认）——空缓冲 Enter 是
                // 取消，真想清掉 key 走这里
                KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if self.config_form.stage == ConfigStage::Edit
                        && self.config_form.field == FieldRow::ApiKey
                    {
                        self.config_form.editing = Some(String::new());
                        self.config_form.commit_edit();
                    }
                }
                // Ctrl+S：先把眼前这格确认，再存——存的是屏幕上看到的内容。
                // 裸 s 在编辑态是普通字符（用户正在打字），所以这条只在带
                // 修饰键时成立
                KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.config_form.commit_or_cancel_edit();
                    self.request_config_save();
                }
                _ => {
                    let Some(buf) = self.config_form.editing.as_mut() else {
                        return;
                    };
                    match key.code {
                        KeyCode::Backspace => {
                            buf.pop();
                        }
                        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            buf.clear();
                        }
                        KeyCode::Char(c) => buf.push(c),
                        _ => {}
                    }
                }
            }
            return;
        }

        match self.config_form.stage {
            ConfigStage::List => self.handle_config_list_key(key),
            ConfigStage::Edit => self.handle_config_edit_key(key),
            ConfigStage::McpEdit => self.handle_config_mcp_key(key),
            ConfigStage::PickModel | ConfigStage::PickMcpShape | ConfigStage::PickDefault => {
                self.handle_config_pick_key(key)
            }
        }
    }

    /// 列表页：↑↓ 导航（默认模型行 → providers → MCP server 一路走）、Enter
    /// 按行分发、a 新增（按所在节）、d 删整段（两段式确认）、s / Ctrl+S 保存
    fn handle_config_list_key(&mut self, key: crossterm::event::KeyEvent) {
        use crossterm::event::KeyCode;
        // 除 Esc 外的任何操作都重置退出确认（解锁后又改了东西，重新确认）
        let armed = self.config_form.exit_armed;
        self.config_form.exit_armed = false;
        // 删除确认同理：任何按键（尤其是移动光标）都让上一次 d 作废，下面的
        // d 分支自己重新武装
        let delete_armed = self.config_form.delete_confirm_live();
        self.config_form.delete_armed_at = None;
        let n = self.config_form.providers.len();
        let m = self.config_form.mcp_servers.len();
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.config_form.list_row = self.config_form.list_row.prev(n, m);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.config_form.list_row = self.config_form.list_row.next(n, m);
            }
            KeyCode::Enter => match self.config_form.list_row {
                // 默认模型行 → 选模型层（选模型是一等动作，不藏在循环切换里）
                ListRow::DefaultModel => {
                    let models = self.config_form.all_models();
                    if models.is_empty() {
                        self.config_form.message =
                            Some("还没有可选的模型（先在 provider 里添加）".into());
                    } else {
                        self.config_form.pick_selected = models
                            .iter()
                            .position(|m| *m == self.config_form.default_model)
                            .unwrap_or(0);
                        self.config_form.pick_items = models;
                        self.config_form.pick_filter.clear();
                        self.config_form.stage = ConfigStage::PickDefault;
                    }
                }
                ListRow::Provider(i) => {
                    if self.config_form.providers.get(i).is_some() {
                        self.config_form.stage = ConfigStage::Edit;
                        self.config_form.field = FieldRow::Id;
                        self.config_form.message = None;
                    }
                }
                // MCP server 行 → 它自己的字段编辑页
                ListRow::Mcp(i) => {
                    if self.config_form.mcp_servers.get(i).is_some() {
                        self.config_form.stage = ConfigStage::McpEdit;
                        self.config_form.mcp_field = McpField::Name;
                        self.config_form.message = None;
                    }
                }
                // 「＋ 新增 MCP server」行：先选形态，再填字段
                ListRow::AddMcp => self.begin_new_mcp_server(),
            },
            // a 新增（按光标所在节）：provider 节加 provider（id 待填，唯一可
            // 编辑 id 的时机），MCP 节加 server（先选形态）
            KeyCode::Char('a') => match self.config_form.list_row {
                ListRow::Mcp(_) | ListRow::AddMcp => self.begin_new_mcp_server(),
                ListRow::DefaultModel | ListRow::Provider(_) => {
                    self.config_form.providers.push(ProviderForm {
                        id: String::new(),
                        name: String::new(),
                        wire: "chat".into(),
                        base_url: String::new(),
                        api_key: String::new(),
                        env_key: String::new(),
                        models: vec![],
                        id_locked: false,
                        // 新建的 provider 没有原始 JSON：从空对象起步
                        raw: Value::Object(serde_json::Map::new()),
                    });
                    self.config_form.list_row =
                        ListRow::Provider(self.config_form.providers.len() - 1);
                    self.config_form.stage = ConfigStage::Edit;
                    self.config_form.field = FieldRow::Id;
                    self.config_form.editing = Some(String::new());
                    self.config_form.dirty = true;
                }
            },
            // d：删整段（provider / MCP server）。整段删除不可撤销——带 key、
            // 带模型、带命令行，误触一下全没了，所以按两下才真删：第一下把这
            // 一行变成「再按 d 确认删除」，移动光标或超过窗口就作废
            KeyCode::Char('d') => {
                if matches!(
                    self.config_form.list_row,
                    ListRow::Provider(_) | ListRow::Mcp(_)
                ) {
                    if delete_armed {
                        self.delete_list_row();
                    } else {
                        self.config_form.delete_armed_at = Some(Instant::now());
                    }
                }
            }
            // r 重新拉 MCP 失败原因：连上还是连不上是 daemon 那边的事，本地猜不
            // 出来。编辑到一半也按得动——不必关掉表单（那会丢掉没保存的改动）
            KeyCode::Char('r') => {
                self.request_mcp_status();
                self.config_form.message = Some("正在刷新 MCP 状态…".into());
            }
            KeyCode::Char('s') => {
                self.request_config_save();
            }
            // 有未保存改动时二次确认（第二次 Esc 才真退出）
            KeyCode::Esc => {
                if self.config_form.dirty {
                    if armed {
                        self.picker.close();
                    } else {
                        self.config_form.exit_armed = true;
                        self.config_form.message =
                            Some("有未保存改动：再按 Esc 放弃，s 保存".into());
                    }
                } else {
                    self.picker.close();
                }
            }
            _ => {}
        }
    }

    /// 列表页删掉光标所在的整段（provider / MCP server）。调用方已过两段式
    /// 确认，这里只管删和光标落点
    fn delete_list_row(&mut self) {
        match self.config_form.list_row {
            ListRow::Provider(i) => {
                // provider 至少要留一个（保存校验也要求非空）
                if self.config_form.providers.len() > 1 {
                    self.config_form.providers.remove(i);
                    let n = self.config_form.providers.len();
                    self.config_form.list_row = ListRow::Provider(i.min(n - 1));
                    self.config_form.dirty = true;
                    self.config_form.message = Some("已删除（s 保存生效，退出则放弃）".into());
                } else {
                    self.config_form.message = Some("至少保留一个 provider".into());
                }
            }
            // MCP 节删空是合法的：没有 MCP server 就是没有这一能力
            ListRow::Mcp(i) => {
                self.config_form.mcp_servers.remove(i);
                let m = self.config_form.mcp_servers.len();
                self.config_form.list_row = if m == 0 {
                    ListRow::AddMcp
                } else {
                    ListRow::Mcp(i.min(m - 1))
                };
                self.config_form.dirty = true;
                self.config_form.message = Some("已删除（s 保存生效，退出则放弃）".into());
            }
            ListRow::DefaultModel | ListRow::AddMcp => {}
        }
    }

    /// 新增 MCP server 的第一步：选形态。形态决定后面填哪些字段（stdio 是
    /// 命令 / 参数 / 环境变量，HTTP 是地址 / 请求头），所以先问再建
    fn begin_new_mcp_server(&mut self) {
        self.config_form.pick_items = McpShape::ALL
            .iter()
            .map(|shape| shape.label().to_string())
            .collect();
        self.config_form.pick_selected = 0;
        self.config_form.pick_filter.clear();
        self.config_form.stage = ConfigStage::PickMcpShape;
        self.config_form.message = None;
    }

    /// 编辑页：↑↓ 字段导航、Enter 编辑/新增模型、←→ 切协议、空格切视觉、
    /// d 删模型、r 拉取模型列表、s 保存
    fn handle_config_edit_key(&mut self, key: crossterm::event::KeyEvent) {
        use crossterm::event::KeyCode;
        // 编辑页必然停在某个 provider 行上
        let pi = match self.config_form.list_row {
            ListRow::Provider(i) => i,
            ListRow::DefaultModel | ListRow::Mcp(_) | ListRow::AddMcp => return,
        };
        let models_len = self
            .config_form
            .providers
            .get(pi)
            .map(|p| p.models.len())
            .unwrap_or(0);
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                // prev 与 next 同签名：AddModel 的上一行依赖模型数在内部处理
                self.config_form.field = self.config_form.field.prev(models_len);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.config_form.field = self.config_form.field.next(models_len);
            }
            KeyCode::Left | KeyCode::Right
                // 协议循环切换（只在协议字段上生效）
                if self.config_form.field == FieldRow::Wire =>
            {
                let step = if key.code == KeyCode::Left { wires().len() - 1 } else { 1 };
                if let Some(p) = self.config_form.providers.get_mut(pi) {
                    let idx = wires()
                        .iter()
                        .position(|w| *w == p.wire)
                        .map(|i| (i + step) % wires().len())
                        .unwrap_or(0);
                    p.wire = wires()[idx].to_string();
                    self.config_form.dirty = true;
                    // 切换即反馈（协议选错是 404 的头号来源，让用户看见切成了什么）
                    self.config_form.message = Some(format!("协议 → {}", p.wire));
                }
            }
            KeyCode::Enter => match self.config_form.field {
                // id 锁定的字段不给编辑（旧 key 还原按 id 匹配）
                FieldRow::Id if self
                    .config_form
                    .providers
                    .get(pi)
                    .is_some_and(|p| p.id_locked) => {}
                FieldRow::Wire | FieldRow::AddModel => {
                    // 协议不用文本编辑（←→ 切）；添加模型：新增空行并直接进编辑
                    if self.config_form.field == FieldRow::AddModel
                        && let Some(p) = self.config_form.providers.get_mut(pi) {
                        p.models.push(ModelForm { id: String::new(), vision: false, ctx: None });
                        self.config_form.field = FieldRow::Model(p.models.len() - 1);
                        self.config_form.editing = Some(String::new());
                        self.config_form.dirty = true;
                    }
                }
                _ => {
                    // api_key 从空开始输：打码值不可编辑（*** 开头保存时会被
                    // daemon 还原成旧值，追加在打码值上的新输入会整个丢掉）
                    let initial = if self.config_form.field == FieldRow::ApiKey {
                        String::new()
                    } else {
                        self.config_form.field_value()
                    };
                    if self.config_form.field == FieldRow::ApiKey {
                        self.config_form.message =
                            Some("留空 Enter=不改 · Ctrl+K=清除".into());
                    }
                    self.config_form.editing = Some(initial);
                }
            },
            // 空格：模型行切换视觉开关
            KeyCode::Char(' ') => {
                if let FieldRow::Model(i) = self.config_form.field
                    && let Some(p) = self.config_form.providers.get_mut(pi)
                    && let Some(m) = p.models.get_mut(i) {
                    m.vision = !m.vision;
                    self.config_form.dirty = true;
                }
            }
            // d：删除模型行（id 行或上下文行都算「当前模型」，一并删除）
            KeyCode::Char('d')
                if matches!(self.config_form.field, FieldRow::Model(_) | FieldRow::ModelCtx(_)) => {
                let i = match self.config_form.field {
                    FieldRow::Model(i) | FieldRow::ModelCtx(i) => i,
                    _ => unreachable!(),
                };
                if let Some(p) = self.config_form.providers.get_mut(pi) {
                    p.models.remove(i);
                    let n = p.models.len();
                    self.config_form.field = if n == 0 {
                        FieldRow::ApiKey
                    } else {
                        FieldRow::Model(i.min(n - 1))
                    };
                    self.config_form.dirty = true;
                }
            }
            // r：从服务商拉取模型列表（参数齐了才拉；结果进 PickModel 层）
            KeyCode::Char('r') => {
                let ready = self
                    .config_form
                    .providers
                    .get(pi)
                    .is_some_and(|p| !p.id.trim().is_empty() && !p.base_url.trim().is_empty());
                if ready {
                    self.request_provider_models();
                    self.config_form.message = Some("正在从服务商拉取模型列表…".into());
                } else {
                    self.config_form.message = Some("先填好标识和接口地址再拉取".into());
                }
            }
            // s：保存（与列表页同一动作；编辑态下 s 是普通字符，走不到这里）
            KeyCode::Char('s') => {
                self.request_config_save();
            }
            KeyCode::Esc => {
                self.config_form.stage = ConfigStage::List;
            }
            _ => {}
        }
    }

    /// MCP server 编辑页：↑↓ 字段导航、Enter 编辑 / 新增一行、←→ 切形态、
    /// a 在当前列表尾部加一行、d 删当前行、s / Ctrl+S 保存。字段顺序读
    /// mcp_fields（按形态展开）
    fn handle_config_mcp_key(&mut self, key: crossterm::event::KeyEvent) {
        use crossterm::event::KeyCode;
        // 编辑页必然停在某个 server 行上；对不上就退回列表（不留死态）
        let mi = match self.config_form.list_row {
            ListRow::Mcp(i) if self.config_form.mcp_servers.get(i).is_some() => i,
            _ => {
                self.config_form.stage = ConfigStage::List;
                return;
            }
        };
        let shape = self.config_form.mcp_servers[mi].shape;
        let field = self.config_form.mcp_field;
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.config_form.step_mcp_field(false),
            KeyCode::Down | KeyCode::Char('j') => self.config_form.step_mcp_field(true),
            // ←→：形态切换。切完光标停在形态行——它是两种形态都有的一行，
            // 原来的列表行（如 env 第 0 行）可能已经不存在
            KeyCode::Left | KeyCode::Right if field == McpField::Shape => {
                self.config_form.mcp_servers[mi].shape = shape.toggled();
                self.config_form.dirty = true;
                self.config_form.message = Some(format!("形态 → {}", shape.toggled().label()));
            }
            KeyCode::Enter => match field {
                McpField::Name | McpField::Command | McpField::Url | McpField::Row(..) => {
                    self.config_form.editing = Some(self.config_form.mcp_edit_seed());
                }
                // ＋ 添加：新增一行并直接进编辑（参数 / 环境变量 / 请求头同一个动作）
                McpField::Add(which) => self.config_form.add_mcp_row(which),
                // 形态不用文本编辑（←→ 切）
                McpField::Shape => {}
            },
            // a：在当前列表尾部直接加一行并进编辑态，等价于把光标搬到「＋
            // 添加」行再回车——加一条参数本来就不该先走几行
            KeyCode::Char('a') => {
                let which = self.config_form.mcp_active_list();
                self.config_form.add_mcp_row(which);
            }
            // d：删当前列表行（名字 / 形态 / 命令 / 地址不是列表行，不删）。
            // 删完光标落到同节的「＋ 添加」行（删到空时它是这一节唯一的落点）
            KeyCode::Char('d') => {
                // 只对真的存在的那一行生效：切过形态留下的旧光标可能指向已经
                // 不存在的行，按 d 什么都不该发生（更不能因此标成有改动）
                if let McpField::Row(which, i) = field
                    && i < self.config_form.mcp_servers[mi].list(which).len()
                {
                    let list = self.config_form.mcp_servers[mi].list_mut(which);
                    list.remove(i);
                    self.config_form.mcp_field = McpField::Add(which);
                    self.config_form.dirty = true;
                }
            }
            // s / Ctrl+S 同一动作（终端里 Ctrl+S 常被流控吃掉，s 是主路径）
            KeyCode::Char('s') => {
                self.request_config_save();
            }
            KeyCode::Esc => {
                self.config_form.stage = ConfigStage::List;
            }
            _ => {}
        }
    }

    /// 选择层（PickModel / PickMcpShape / PickDefault）：↑↓ 导航、Enter 执行、
    /// Esc 返回。导航 / 过滤 / 退格走公共实现（overlay::list_nav_key）
    fn handle_config_pick_key(&mut self, key: crossterm::event::KeyEvent) {
        use crossterm::event::KeyCode;
        let len = self.config_form.filtered_pick_items().len();
        if super::list_nav_key(
            key,
            &mut self.config_form.pick_selected,
            len,
            Some(&mut self.config_form.pick_filter),
            &[],
        ) {
            return;
        }
        match key.code {
            KeyCode::Enter => match self.config_form.stage {
                // 添加选中模型进当前 provider（去重；可连续加，已添加的标 ✓）
                ConfigStage::PickModel => {
                    let picked = self
                        .config_form
                        .filtered_pick_items()
                        .get(self.config_form.pick_selected)
                        .map(|s| s.to_string());
                    if let ListRow::Provider(pi) = self.config_form.list_row
                        && let Some(id) = picked
                        && let Some(p) = self.config_form.providers.get_mut(pi)
                        && !p.models.iter().any(|m| m.id == id)
                    {
                        p.models.push(ModelForm {
                            id: id.clone(),
                            vision: false,
                            ctx: None,
                        });
                        // 光标挪到刚加的行：回编辑页直接就能改视觉开关
                        self.config_form.field = FieldRow::Model(p.models.len() - 1);
                        self.config_form.dirty = true;
                    }
                }
                // 选定默认模型回列表
                ConfigStage::PickDefault => {
                    let picked = self
                        .config_form
                        .filtered_pick_items()
                        .get(self.config_form.pick_selected)
                        .map(|s| s.to_string());
                    if let Some(m) = picked {
                        self.config_form.default_model = m;
                        self.config_form.stage = ConfigStage::List;
                        self.config_form.dirty = true;
                    }
                }
                // 选定形态：建一个空白 server 并直接进编辑页填名字
                ConfigStage::PickMcpShape => {
                    let picked = self
                        .config_form
                        .filtered_pick_items()
                        .get(self.config_form.pick_selected)
                        .and_then(|label| McpShape::from_label(label));
                    if let Some(shape) = picked {
                        self.config_form.mcp_servers.push(McpServerForm::new(shape));
                        let i = self.config_form.mcp_servers.len() - 1;
                        self.config_form.list_row = ListRow::Mcp(i);
                        self.config_form.mcp_field = McpField::Name;
                        self.config_form.stage = ConfigStage::McpEdit;
                        self.config_form.editing = Some(String::new());
                        self.config_form.dirty = true;
                    }
                }
                _ => {}
            },
            KeyCode::Esc => {
                self.config_form.stage = match self.config_form.stage {
                    ConfigStage::PickModel => ConfigStage::Edit,
                    _ => ConfigStage::List,
                };
            }
            _ => {}
        }
    }
}

// ─── 异步请求（ui 线程只提交，结果由 async_ops 回填）──────────

impl App {
    /// 打开表单：先读配置，再读 MCP 失败原因——两件事互不依赖，各走各的命令
    pub(crate) fn request_open_config_form(&mut self) {
        let _ = self.request_backend(crate::app::async_ops::BackendCommand::ReadAgentConfig);
        self.request_mcp_status();
    }

    /// 拉 MCP 失败原因（agent.mcp.status，只读）。打开表单时与保存成功后各拉
    /// 一次：列表里显示的就是 daemon 眼里此刻的真实状态
    pub(crate) fn request_mcp_status(&mut self) {
        let _ = self.request_backend(crate::app::async_ops::BackendCommand::ReadMcpFailures);
    }

    pub(crate) fn request_config_save(&mut self) {
        if let Some(e) = self.config_form.validate() {
            self.config_form.message = Some(format!("✗ 保存失败：{e}"));
            return;
        }
        // 表达不出来的输入（MCP 的 KEY=VALUE 行）在这里退回：一个字都不丢，
        // 用户改完那一行再存
        let payload = match to_json(&self.config_form) {
            Ok(payload) => payload,
            Err(e) => {
                self.config_form.message = Some(format!("✗ 保存失败：{e}"));
                return;
            }
        };
        let old_default = self.config_form.default_model.clone();
        let session_id = self.agent.session_id.clone();
        let _ = self.request_backend(crate::app::async_ops::BackendCommand::WriteAgentConfig {
            session_id,
            agent: payload,
            old_default,
        });
        // 请求期间若继续编辑，key handler 会把 dirty 重新置 true；保存回填据此
        // 不覆盖用户的新改动。
        self.config_form.dirty = false;
        self.config_form.message = Some("正在保存…".into());
    }

    pub(crate) fn request_provider_models(&mut self) {
        let pi = match self.config_form.list_row {
            ListRow::Provider(i) => i,
            ListRow::DefaultModel | ListRow::Mcp(_) | ListRow::AddMcp => return,
        };
        let Some(p) = self.config_form.providers.get(pi) else {
            return;
        };
        if p.id.trim().is_empty() || p.base_url.trim().is_empty() {
            self.config_form.message = Some("先填好标识和接口地址再拉取".into());
            return;
        }
        let payload = json!({
            "id": p.id,
            "wire": p.wire,
            "base_url": p.base_url,
            "api_key": p.api_key,
        });
        if self.request_backend(crate::app::async_ops::BackendCommand::ProviderModels {
            provider: payload,
        }) {
            self.config_form.message = Some("正在从服务商拉取模型列表…".into());
        }
    }

    pub(crate) fn apply_agent_config(&mut self, result: Result<Value, String>) {
        match result {
            Ok(agent) => {
                // MCP 失败原因是 daemon 的运行时状态，不随配置读回而清空
                //（两个请求并行，谁先到都不该抹掉另一个）
                let failures = std::mem::take(&mut self.config_form.mcp_failures);
                self.config_form = from_json(&agent);
                self.config_form.mcp_failures = failures;
                self.picker.open(crate::app::OverlayKind::Config);
            }
            Err(e) => self.main.chat.push_entry(crate::app::ChatEntry::Error {
                text: format!("读取模型配置失败: {e}"),
            }),
        }
    }

    /// MCP 失败原因回填（agent.mcp.status 只列没连上的 server，连上的从表里消失）
    pub(crate) fn apply_mcp_failures(&mut self, result: Result<HashMap<String, String>, String>) {
        match result {
            Ok(failures) => self.config_form.mcp_failures = failures,
            // 读不到状态只是「不知道为什么不连」，不能当成「都没问题」：说清是
            // 读失败，旧的失败原因也不再当成本次的事实
            Err(e) => {
                self.config_form.mcp_failures.clear();
                self.config_form.message = Some(format!("✗ 读取 MCP 状态失败：{e}"));
            }
        }
    }

    pub(crate) fn apply_saved_config(
        &mut self,
        write: Result<(), String>,
        refreshed: Option<Value>,
        models: Option<Vec<String>>,
        switched: Option<(String, Result<(), String>)>,
    ) {
        if let Err(e) = write {
            self.config_form.dirty = true;
            self.config_form.message = Some(format!("✗ 保存失败：{e}"));
            return;
        }
        // 保存成功 = daemon 已热重载，但 MCP 对齐在后台跑（写路径不等它连上），
        // 这里拉到的是上一轮对齐的结果；对齐跑完按 r 再拉一次
        self.request_mcp_status();
        let edited_after_request = self.config_form.dirty;
        if !edited_after_request {
            self.config_form.dirty = false;
            self.config_form.exit_armed = false;
            self.config_form.message = Some("✓ 已保存 · 热重载正在连（模型下一轮生效）".into());
        }
        if let Some(agent) = refreshed
            && !edited_after_request
        {
            let stage = self.config_form.stage;
            let list_row = self.config_form.list_row;
            let field = self.config_form.field;
            let mcp_field = self.config_form.mcp_field;
            let mcp_failures = std::mem::take(&mut self.config_form.mcp_failures);
            let message = self.config_form.message.clone();
            let dirty = self.config_form.dirty;
            let exit_armed = self.config_form.exit_armed;
            self.config_form = from_json(&agent);
            self.config_form.message = message;
            self.config_form.dirty = dirty;
            self.config_form.exit_armed = exit_armed;
            self.config_form.mcp_failures = mcp_failures;
            self.config_form.stage = stage;
            self.config_form.list_row = match list_row {
                row @ ListRow::DefaultModel => row,
                ListRow::Provider(i) => {
                    ListRow::Provider(i.min(self.config_form.providers.len().saturating_sub(1)))
                }
                // MCP 节删空了就没有行可站：落到「＋ 新增 MCP server」
                ListRow::Mcp(i) => match self.config_form.mcp_servers.len() {
                    0 => ListRow::AddMcp,
                    n => ListRow::Mcp(i.min(n - 1)),
                },
                ListRow::AddMcp => ListRow::AddMcp,
            };
            self.config_form.field = field;
            self.config_form.mcp_field = mcp_field;
        }
        if let Some(models) = models
            && !models.is_empty()
        {
            self.agent.models = models;
        }
        match switched {
            Some((model, Ok(()))) => {
                self.env.model = model.clone();
                self.config_form.message = Some(format!("✓ 已保存，模型已切换 → {model}"));
            }
            Some((_, Err(e))) => {
                self.config_form.message = Some(format!("✓ 已保存（但切换会话模型失败：{e}）"));
            }
            None => {}
        }
        if edited_after_request {
            self.config_form.message = Some("✓ 已保存（之后的表单修改尚未保存）".into());
        }
    }

    pub(crate) fn apply_provider_models(&mut self, result: Result<Vec<String>, String>) {
        if !self.picker.open
            || self.picker.kind != crate::app::OverlayKind::Config
            || self.config_form.stage != ConfigStage::Edit
        {
            return;
        }
        match result {
            Ok(models) => {
                self.config_form.pick_items = models;
                self.config_form.pick_selected = 0;
                self.config_form.pick_filter.clear();
                self.config_form.stage = ConfigStage::PickModel;
                self.config_form.message = None;
            }
            Err(e) => {
                self.config_form.message = Some(format!("✗ 拉取失败：{e}"));
            }
        }
    }
}

// Tests

#[cfg(test)]
mod tests {
    use crossterm::event::KeyCode;

    use super::*;
    use crate::app::OverlayKind;
    use crate::test_support::{key, test_app};

    /// 保存不能抹掉表单没展示的字段：打开一次 /config 按 s，wem.json 里手配的
    /// reasoning_effort / thinking_* / max_tokens / temperature / http_headers
    /// 曾经就这么没了（表单是一张视图，不是数据模型）
    #[test]
    fn save_preserves_fields_the_form_does_not_show() {
        let agent = serde_json::json!({
            "default_model": "m",
            "providers": [{
                "id": "p", "name": "P", "wire": "chat", "base_url": "u",
                "api_key": "***1234", "env_key": "K", "models": ["m"],
                "reasoning_effort": "high",
                "thinking_enabled": true,
                "thinking_budget": 2048,
                "max_tokens": 8192,
                "temperature": 0.3,
                "http_headers": {"X-A": "1"},
                "env_http_headers": {"X-B": "ENV"}
            }]
        });
        let out = to_json(&from_json(&agent)).expect("表单里的输入都能表达");
        let p = &out["providers"][0];
        for key in [
            "reasoning_effort",
            "thinking_enabled",
            "thinking_budget",
            "max_tokens",
            "temperature",
            "http_headers",
            "env_http_headers",
        ] {
            assert_eq!(
                p.get(key),
                agent["providers"][0].get(key),
                "{key} 被表单保存抹掉了"
            );
        }
        // 表单管的字段仍按表单写回
        assert_eq!(p["id"], "p");
        assert_eq!(p["api_key"], "***1234");
        assert_eq!(p["models"], serde_json::json!(["m"]));
    }

    fn sample() -> Value {
        json!({
            "default_model": "m1",
            "providers": [
                {
                    "id": "deepseek", "name": "DeepSeek", "wire": "responses",
                    "base_url": "https://api.deepseek.com", "api_key": "***3456",
                    "env_key": "DEEPSEEK_API_KEY",
                    "models": ["m1", { "id": "mv", "vision": true, "ctx": 128000 }]
                }
            ]
        })
    }

    #[test]
    fn json_roundtrip_preserves_form_fields() {
        let form = from_json(&sample());
        assert_eq!(form.providers.len(), 1);
        let p = &form.providers[0];
        assert_eq!(p.id, "deepseek");
        assert_eq!(p.wire, "responses");
        assert_eq!(p.api_key, "***3456");
        assert_eq!(p.models.len(), 2);
        assert!(p.models[1].vision);
        assert_eq!(p.models[1].ctx, Some(128000));
        assert_eq!(p.models[0].ctx, None);

        // 回转：纯字符串无能力声明；有 vision/ctx 用对象形态；打码 key 原样传回
        let out = to_json(&form).expect("表单里的输入都能表达");
        let ps = out["providers"].as_array().unwrap();
        assert_eq!(ps[0]["api_key"], json!("***3456"));
        let models = ps[0]["models"].as_array().unwrap();
        assert_eq!(models[0], json!("m1"));
        assert_eq!(
            models[1],
            json!({ "id": "mv", "vision": true, "ctx": 128000 })
        );
    }

    #[test]
    fn field_row_navigation_covers_all_rows() {
        // 无模型：ApiKey → AddModel；有模型：ApiKey → Model(0) → ModelCtx(0) → …
        assert_eq!(FieldRow::ApiKey.next(0), FieldRow::AddModel);
        assert_eq!(FieldRow::ApiKey.next(2), FieldRow::Model(0));
        // 每个模型占两个导航位：Model(i) → ModelCtx(i) → Model(i+1)
        assert_eq!(FieldRow::Model(0).next(2), FieldRow::ModelCtx(0));
        assert_eq!(FieldRow::ModelCtx(0).next(2), FieldRow::Model(1));
        assert_eq!(FieldRow::Model(1).next(2), FieldRow::ModelCtx(1));
        assert_eq!(FieldRow::ModelCtx(1).next(2), FieldRow::AddModel);
        assert_eq!(FieldRow::Model(0).prev(2), FieldRow::ApiKey);
        assert_eq!(FieldRow::Model(1).prev(2), FieldRow::ModelCtx(0));
        assert_eq!(FieldRow::ModelCtx(0).prev(2), FieldRow::Model(0));
        // AddModel 的上一行依赖模型数（无模型时回 ApiKey）
        assert_eq!(FieldRow::AddModel.prev(2), FieldRow::ModelCtx(1));
        assert_eq!(FieldRow::AddModel.prev(0), FieldRow::ApiKey);
    }

    #[test]
    fn list_row_navigation_covers_all_sections() {
        // 一路 ↓：默认模型 → providers → MCP server → 「＋ 新增 MCP server」
        assert_eq!(ListRow::DefaultModel.next(2, 2), ListRow::Provider(0));
        assert_eq!(ListRow::Provider(0).next(2, 2), ListRow::Provider(1));
        assert_eq!(ListRow::Provider(1).next(2, 2), ListRow::Mcp(0));
        assert_eq!(ListRow::Mcp(0).next(2, 2), ListRow::Mcp(1));
        assert_eq!(ListRow::Mcp(1).next(2, 2), ListRow::AddMcp);
        assert_eq!(ListRow::AddMcp.next(2, 2), ListRow::AddMcp);
        // ↑ 原路返回
        assert_eq!(ListRow::AddMcp.prev(2, 2), ListRow::Mcp(1));
        assert_eq!(ListRow::Mcp(0).prev(2, 2), ListRow::Provider(1));
        assert_eq!(ListRow::Provider(0).prev(2, 2), ListRow::DefaultModel);
        assert_eq!(ListRow::DefaultModel.prev(2, 2), ListRow::DefaultModel);
        // 空节不占位：没有 MCP server 时 provider 之后直接是新增行
        assert_eq!(ListRow::Provider(1).next(2, 0), ListRow::AddMcp);
        assert_eq!(ListRow::AddMcp.prev(2, 0), ListRow::Provider(1));
        // MCP 是按「有没有」计入的，没有 provider 也能站在它上面
        assert_eq!(ListRow::DefaultModel.next(0, 1), ListRow::Mcp(0));
        assert_eq!(ListRow::Mcp(0).prev(0, 1), ListRow::DefaultModel);
        assert_eq!(ListRow::DefaultModel.next(0, 0), ListRow::AddMcp);
    }

    #[test]
    fn all_models_flattens_across_providers() {
        let form = from_json(&sample());
        assert_eq!(form.all_models(), vec!["m1".to_string(), "mv".to_string()]);
    }

    #[test]
    fn validate_reports_which_provider_is_incomplete() {
        let mut form = from_json(&sample());
        assert!(form.validate().is_none());
        form.providers[0].base_url = "  ".into();
        let err = form.validate().unwrap();
        assert!(err.contains("DeepSeek"), "错误里指名道姓: {err}");
        assert!(err.contains("接口地址"));
    }

    #[test]
    fn api_key_empty_buffer_enter_cancels_instead_of_clearing() {
        let mut form = from_json(&sample());
        form.stage = ConfigStage::Edit;
        form.list_row = ListRow::Provider(0);
        // 空缓冲 Enter = 取消：key 保持打码值，不算有改动
        form.field = FieldRow::ApiKey;
        form.editing = Some(String::new());
        form.commit_or_cancel_edit();
        assert_eq!(form.providers[0].api_key, "***3456");
        assert!(!form.dirty);
        // 有输入 = 正常提交（dirty 置位）
        form.editing = Some("sk-new".into());
        form.commit_or_cancel_edit();
        assert_eq!(form.providers[0].api_key, "sk-new");
        assert!(form.dirty);
    }

    // ─── MCP server ──────────────────────────────────────────

    /// 逐字符打进当前编辑缓冲（编辑态下普通字符直接进缓冲）
    fn type_text(app: &mut App, text: &str) {
        for ch in text.chars() {
            app.handle_key(key(KeyCode::Char(ch)));
        }
    }

    /// 一台 stdio server（只有名字与命令，够过保存校验）
    fn stdio_server(name: &str) -> McpServerForm {
        McpServerForm {
            name: name.into(),
            command: "npx".into(),
            ..McpServerForm::new(McpShape::Stdio)
        }
    }

    /// 已经停在 /config 表单上的 App（provider 用 sample 的那套）
    async fn mcp_app() -> App {
        let mut app = test_app().await;
        app.picker.open(OverlayKind::Config);
        app.config_form = from_json(&sample());
        app
    }

    /// 键位走一遍新增 stdio server：列表 → 选形态 → 编辑页填名字 / 命令 /
    /// 参数 / 环境变量，序列化出的形状只带 stdio 该有的字段
    #[tokio::test]
    async fn mcp_stdio_server_built_by_keys_serializes_command_args_env() {
        let mut app = mcp_app().await;
        app.config_form.list_row = ListRow::AddMcp;

        // 「＋ 新增 MCP server」行 Enter = 先选形态；默认选中第一项 stdio
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.config_form.stage, ConfigStage::PickMcpShape);
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.config_form.stage, ConfigStage::McpEdit);
        assert_eq!(app.config_form.mcp_servers.len(), 1);

        // 名字：新建即进编辑态，打完 Enter 确认
        type_text(&mut app, "github");
        app.handle_key(key(KeyCode::Enter));
        // 名字 → 形态 → 命令
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.config_form.mcp_field, McpField::Command);
        app.handle_key(key(KeyCode::Enter));
        type_text(&mut app, "npx");
        app.handle_key(key(KeyCode::Enter));

        // 命令之后是「＋ 添加参数」：Enter 建一行并直接进编辑
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.config_form.mcp_field, McpField::Add(McpList::Args));
        app.handle_key(key(KeyCode::Enter));
        type_text(&mut app, "-y");
        app.handle_key(key(KeyCode::Enter));
        // 第二行参数：再走一次「＋ 添加参数」
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Enter));
        type_text(&mut app, "@modelcontextprotocol/server-github");
        app.handle_key(key(KeyCode::Enter));

        // 参数之后是环境变量：下移两行（经过「＋ 添加参数」）
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.config_form.mcp_field, McpField::Add(McpList::Env));
        app.handle_key(key(KeyCode::Enter));
        type_text(&mut app, "GITHUB_TOKEN=${GH_TOKEN}");
        app.handle_key(key(KeyCode::Enter));

        let payload = to_json(&app.config_form).expect("KEY=VALUE 行都合法");
        assert_eq!(
            payload["mcp_servers"],
            json!([{
                "name": "github",
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-github"],
                "env": { "GITHUB_TOKEN": "${GH_TOKEN}" },
            }])
        );
    }

    /// HTTP 形态：没有命令 / 参数 / 环境变量，只有地址与请求头
    #[tokio::test]
    async fn mcp_http_server_built_by_keys_serializes_url_and_headers() {
        let mut app = mcp_app().await;
        app.config_form.list_row = ListRow::AddMcp;

        // 选形态层的第二项是 http
        app.handle_key(key(KeyCode::Enter));
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.config_form.stage, ConfigStage::McpEdit);

        type_text(&mut app, "hosted");
        app.handle_key(key(KeyCode::Enter));
        // 名字 → 形态 → 地址
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.config_form.mcp_field, McpField::Url);
        app.handle_key(key(KeyCode::Enter));
        type_text(&mut app, "https://mcp.example.com/mcp");
        app.handle_key(key(KeyCode::Enter));

        // 地址之后是「＋ 添加请求头」
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.config_form.mcp_field, McpField::Add(McpList::Headers));
        app.handle_key(key(KeyCode::Enter));
        type_text(&mut app, "Authorization=Bearer ${MCP_TOKEN}");
        app.handle_key(key(KeyCode::Enter));

        let payload = to_json(&app.config_form).expect("KEY=VALUE 行都合法");
        assert_eq!(
            payload["mcp_servers"],
            json!([{
                "name": "hosted",
                "url": "https://mcp.example.com/mcp",
                "headers": { "Authorization": "Bearer ${MCP_TOKEN}" },
            }])
        );
    }

    /// 删 server（d）与删列表行（d）都要落到能继续操作的位置，序列化里不再有它
    #[tokio::test]
    async fn mcp_delete_removes_server_and_list_row() {
        let mut app = mcp_app().await;
        app.config_form.mcp_servers = vec![
            McpServerForm {
                name: "keep".into(),
                command: "npx".into(),
                args: vec!["-y".into()],
                ..McpServerForm::new(McpShape::Stdio)
            },
            McpServerForm {
                name: "drop".into(),
                command: "uvx".into(),
                ..McpServerForm::new(McpShape::Stdio)
            },
        ];
        app.config_form.list_row = ListRow::Mcp(1);
        // 列表页的整段删除是两段式：第一下只武装，第二下才真删
        app.handle_key(key(KeyCode::Char('d')));
        app.handle_key(key(KeyCode::Char('d')));
        assert_eq!(app.config_form.mcp_servers.len(), 1, "d 删掉选中的 server");
        assert_eq!(app.config_form.list_row, ListRow::Mcp(0), "光标落回剩下的");

        // 编辑页里删掉唯一的参数行：光标落到「＋ 添加参数」，列表里不再有它
        app.handle_key(key(KeyCode::Enter));
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.config_form.mcp_field, McpField::Row(McpList::Args, 0));
        app.handle_key(key(KeyCode::Char('d')));
        assert_eq!(app.config_form.mcp_field, McpField::Add(McpList::Args));
        let payload = to_json(&app.config_form).expect("剩下的内容都能表达");
        assert_eq!(
            payload["mcp_servers"],
            json!([{ "name": "keep", "command": "npx" }]),
            "删掉参数行后 args 不再落盘"
        );
    }

    /// ←→ 切形态：两种形态的字段各存一份，只有落盘时按当前形态挑字段
    #[tokio::test]
    async fn mcp_shape_switches_with_arrows() {
        let mut app = mcp_app().await;
        app.config_form.mcp_servers = vec![McpServerForm {
            name: "srv".into(),
            command: "npx".into(),
            env: vec!["TOKEN=${T}".into()],
            ..McpServerForm::new(McpShape::Stdio)
        }];
        app.config_form.list_row = ListRow::Mcp(0);
        app.handle_key(key(KeyCode::Enter));
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.config_form.mcp_field, McpField::Shape);

        app.handle_key(key(KeyCode::Right));
        assert_eq!(app.config_form.mcp_servers[0].shape, McpShape::Http);
        app.handle_key(key(KeyCode::Left));
        assert_eq!(app.config_form.mcp_servers[0].shape, McpShape::Stdio);
        assert_eq!(
            app.config_form.mcp_servers[0].command, "npx",
            "切形态不该丢掉另一形态的字段"
        );
    }

    /// 编辑页的字段顺序按形态展开：stdio 有命令 / 参数 / 环境变量，HTTP 只有
    /// 地址 / 请求头
    #[test]
    fn mcp_fields_follow_shape() {
        let mut stdio = McpServerForm::new(McpShape::Stdio);
        stdio.args = vec!["-y".into()];
        stdio.env = vec!["K=V".into()];
        assert_eq!(
            mcp_fields(&stdio),
            vec![
                McpField::Name,
                McpField::Shape,
                McpField::Command,
                McpField::Row(McpList::Args, 0),
                McpField::Add(McpList::Args),
                McpField::Row(McpList::Env, 0),
                McpField::Add(McpList::Env),
            ]
        );
        assert_eq!(
            mcp_fields(&McpServerForm::new(McpShape::Http)),
            vec![
                McpField::Name,
                McpField::Shape,
                McpField::Url,
                McpField::Add(McpList::Headers),
            ]
        );
    }

    /// 配进来的 MCP server 原样读进表单、原样写回（顺序与两种形态都对）
    #[test]
    fn mcp_servers_roundtrip_through_the_form() {
        let agent = json!({
            "providers": [],
            "mcp_servers": [
                { "name": "local", "command": "npx", "args": ["-y", "srv"],
                  "env": { "TOKEN": "${T}" } },
                { "name": "hosted", "url": "https://mcp.example.com/mcp",
                  "headers": { "Authorization": "Bearer ${TOKEN}" } }
            ]
        });
        let form = from_json(&agent);
        assert_eq!(form.mcp_servers[0].shape, McpShape::Stdio);
        assert_eq!(form.mcp_servers[0].args, vec!["-y", "srv"]);
        assert_eq!(form.mcp_servers[0].env, vec!["TOKEN=${T}"]);
        assert_eq!(form.mcp_servers[1].shape, McpShape::Http);
        assert_eq!(
            form.mcp_servers[1].headers,
            vec!["Authorization=Bearer ${TOKEN}"]
        );
        assert_eq!(
            to_json(&form).expect("读进来的都能表达")["mcp_servers"],
            agent["mcp_servers"],
            "读进来再写回，两项一个字段都不变"
        );
    }

    /// 打码的密钥行：显示打码值，回车进编辑只带「键名=」——什么都不输入就
    /// 确认等于没改动（旧密钥原样回传），真敲了新值才替换
    #[tokio::test]
    async fn masked_secret_row_keeps_the_key_until_a_new_value_is_typed() {
        let mut app = mcp_app().await;
        app.config_form.mcp_servers = vec![McpServerForm {
            name: "hosted".into(),
            url: "https://mcp.example.com/mcp".into(),
            headers: vec!["Authorization=***-key".into()],
            ..McpServerForm::new(McpShape::Http)
        }];
        app.config_form.stage = ConfigStage::McpEdit;
        app.config_form.list_row = ListRow::Mcp(0);
        app.config_form.mcp_field = McpField::Row(McpList::Headers, 0);
        app.config_form.dirty = false;

        // 导航态显示的就是打码值；进编辑态缓冲只带键名
        assert_eq!(app.config_form.mcp_value(), "Authorization=***-key");
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.config_form.mcp_value(), "Authorization=");

        // 什么都不输入就确认：密钥行原样不动，也不算有改动
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(
            to_json(&app.config_form).expect("打码值能表达")["mcp_servers"],
            json!([{
                "name": "hosted",
                "url": "https://mcp.example.com/mcp",
                "headers": { "Authorization": "***-key" },
            }])
        );
        assert!(!app.config_form.dirty, "没改动就不该置位未保存");

        // 真输入新值才替换
        app.handle_key(key(KeyCode::Enter));
        type_text(&mut app, "Bearer sk-new");
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(
            to_json(&app.config_form).expect("新值能表达")["mcp_servers"][0]["headers"],
            json!({ "Authorization": "Bearer sk-new" })
        );
        assert!(app.config_form.dirty);
    }

    /// 表达不出来的输入退回并说清怎么改，绝不静默丢掉那一行
    #[test]
    fn mcp_pair_line_without_equals_is_refused_not_dropped() {
        let mut form = from_json(&sample());
        form.mcp_servers = vec![McpServerForm {
            name: "github".into(),
            command: "npx".into(),
            env: vec!["GITHUB_TOKEN".into()],
            ..McpServerForm::new(McpShape::Stdio)
        }];
        let error = to_json(&form).expect_err("缺 = 的行表达不出来，必须退回");
        assert!(error.contains("KEY=VALUE"), "错误要说清怎么写: {error}");
        assert!(error.contains("github"), "错误要点名哪个 server: {error}");
        assert_eq!(
            form.mcp_servers[0].env,
            vec!["GITHUB_TOKEN".to_string()],
            "退回时用户填的那行还在表单里"
        );
    }

    /// daemon 的校验失败原样显示，且不丢用户已填内容（表单是唯一的输入现场）
    #[tokio::test]
    async fn daemon_rejection_is_shown_and_typed_content_survives() {
        let mut app = mcp_app().await;
        app.config_form.mcp_servers = vec![McpServerForm {
            name: "gh".into(),
            command: "npx".into(),
            env: vec!["TOKEN=${GH}".into()],
            ..McpServerForm::new(McpShape::Stdio)
        }];
        let typed = to_json(&app.config_form).expect("表单内容能表达");

        let reason = "MCP server 'gh' 既没有 url（HTTP 形态）也没有 command（stdio 形态）";
        app.apply_saved_config(Err(reason.to_string()), None, None, None);

        assert_eq!(
            app.config_form.message.as_deref(),
            Some(format!("✗ 保存失败：{reason}").as_str()),
            "daemon 给的原因要原样露出来"
        );
        assert_eq!(
            to_json(&app.config_form).expect("内容还在"),
            typed,
            "失败不动用户已填的内容"
        );
        assert!(app.config_form.dirty, "失败后仍算未保存");
    }

    /// 保存成功：提示热重载自己连上，并重新拉一次失败原因
    #[tokio::test]
    async fn save_success_refetches_mcp_failures() {
        use crate::app::async_ops::BackendCommand;

        let mut app = mcp_app().await;
        app.config_form.dirty = false;
        app.drain_backend_commands();
        app.apply_saved_config(Ok(()), None, None, None);

        assert_eq!(
            app.config_form.message.as_deref(),
            Some("✓ 已保存 · 热重载正在连（模型下一轮生效）")
        );
        let commands = app.drain_backend_commands();
        assert!(
            commands
                .iter()
                .any(|envelope| matches!(envelope.command, BackendCommand::ReadMcpFailures)),
            "保存成功后要重新拉 agent.mcp.status"
        );
    }

    /// 失败原因回填后，列表只按名字显示仍然失败的那些
    #[tokio::test]
    async fn mcp_failures_land_in_the_form_and_clear_on_read_error() {
        let mut app = mcp_app().await;
        app.apply_mcp_failures(Ok([("github".to_string(), "spawn 失败".to_string())].into()));
        assert_eq!(
            app.config_form
                .mcp_failures
                .get("github")
                .map(String::as_str),
            Some("spawn 失败")
        );

        // 读不到状态不能说成「都没问题」：清空并明说读失败
        app.apply_mcp_failures(Err("连接不可用".into()));
        assert!(app.config_form.mcp_failures.is_empty());
        assert_eq!(
            app.config_form.message.as_deref(),
            Some("✗ 读取 MCP 状态失败：连接不可用")
        );
    }

    /// 列表页 r：重新拉一次失败原因（编辑到一半也能按，不必关表单丢改动）
    #[tokio::test]
    async fn list_refresh_key_refetches_mcp_failures() {
        use crate::app::async_ops::BackendCommand;

        let mut app = mcp_app().await;
        app.drain_backend_commands();
        app.handle_key(key(KeyCode::Char('r')));

        let commands = app.drain_backend_commands();
        assert!(
            matches!(commands[0].command, BackendCommand::ReadMcpFailures),
            "r 要重新拉 agent.mcp.status"
        );
    }

    /// 列表页删整段要按两下：第一下只把这一行变成「再按 d 确认删除」，移动
    /// 光标或超过窗口就作废——整段（带 key、带模型、带命令行）删错了没有
    /// 撤销途径，一次误触不该丢掉它
    #[tokio::test]
    async fn list_delete_needs_a_second_press_within_the_window() {
        let mut app = mcp_app().await;
        app.config_form.mcp_servers = vec![stdio_server("a"), stdio_server("b")];
        app.config_form.list_row = ListRow::Mcp(1);

        // 第一击：只武装，server 还在
        app.handle_key(key(KeyCode::Char('d')));
        assert_eq!(app.config_form.mcp_servers.len(), 2, "第一击不删");
        assert!(app.config_form.delete_confirm_live(), "进入删除确认");

        // 第二击：真删，删完不再武装
        app.handle_key(key(KeyCode::Char('d')));
        assert_eq!(app.config_form.mcp_servers.len(), 1);
        assert_eq!(app.config_form.mcp_servers[0].name, "a");
        assert!(!app.config_form.delete_confirm_live());

        // 移动光标让上一次 d 作废：再按 d 只是重新武装
        app.config_form.mcp_servers.push(stdio_server("c"));
        app.config_form.list_row = ListRow::Mcp(0);
        app.handle_key(key(KeyCode::Char('d')));
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Char('d')));
        assert_eq!(app.config_form.mcp_servers.len(), 2, "移动光标后要重新确认");

        // 窗口过期同理（用过期时刻代替真等 3 秒）
        app.config_form.delete_armed_at = Some(
            std::time::Instant::now() - DELETE_ARM_WINDOW - std::time::Duration::from_millis(1),
        );
        app.handle_key(key(KeyCode::Char('d')));
        assert_eq!(app.config_form.mcp_servers.len(), 2, "窗口过了要重新确认");

        // 上一次 d 刚把确认重新装上；随便一个键（这里是一次光标移动）让它作废
        app.handle_key(key(KeyCode::Up));

        // provider 也是整段（带 key 与模型）：同一套两段式
        let extra = app.config_form.providers[0].clone();
        app.config_form.providers.push(extra);
        app.config_form.list_row = ListRow::Provider(1);
        app.handle_key(key(KeyCode::Char('d')));
        assert_eq!(app.config_form.providers.len(), 2, "第一击不删 provider");
        app.handle_key(key(KeyCode::Char('d')));
        assert_eq!(app.config_form.providers.len(), 1);
    }

    /// 编辑页的 d 只对「已存在的行」生效：切过形态留下的旧光标可能指向不存在
    /// 的行，按 d 什么都不该发生（更不能因此把表单标成有改动）
    #[tokio::test]
    async fn mcp_row_delete_only_touches_existing_rows() {
        let mut app = mcp_app().await;
        app.config_form.mcp_servers = vec![stdio_server("s")];
        app.config_form.stage = ConfigStage::McpEdit;
        app.config_form.list_row = ListRow::Mcp(0);
        app.config_form.mcp_field = McpField::Row(McpList::Env, 3);
        app.config_form.dirty = false;

        app.handle_key(key(KeyCode::Char('d')));
        assert!(app.config_form.mcp_servers[0].env.is_empty());
        assert!(!app.config_form.dirty, "没有行可删就不算改动");
        assert_eq!(
            app.config_form.mcp_field,
            McpField::Row(McpList::Env, 3),
            "光标也不该被挪走"
        );
    }

    /// a 在当前列表尾部直接加一行并进编辑态（不必先把光标搬到「＋ 添加」行）；
    /// 「＋ 添加」行仍照旧可用，两条入口落到同一个建行动作
    #[tokio::test]
    async fn a_appends_a_row_to_the_list_under_the_cursor() {
        let mut app = mcp_app().await;
        app.config_form.mcp_servers = vec![McpServerForm {
            name: "s".into(),
            command: "npx".into(),
            env: vec!["A=1".into()],
            ..McpServerForm::new(McpShape::Stdio)
        }];
        app.config_form.stage = ConfigStage::McpEdit;
        app.config_form.list_row = ListRow::Mcp(0);

        // 光标在命令行：a 加的是参数（stdio 的第一节）
        app.config_form.mcp_field = McpField::Command;
        app.handle_key(key(KeyCode::Char('a')));
        assert_eq!(app.config_form.mcp_field, McpField::Row(McpList::Args, 0));
        assert_eq!(app.config_form.editing.as_deref(), Some(""));
        type_text(&mut app, "-y");
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.config_form.mcp_servers[0].args, vec!["-y"]);

        // 光标在环境变量行：a 追加到同一节的末尾
        app.config_form.mcp_field = McpField::Row(McpList::Env, 0);
        app.handle_key(key(KeyCode::Char('a')));
        assert_eq!(app.config_form.mcp_field, McpField::Row(McpList::Env, 1));
        type_text(&mut app, "B=2");
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.config_form.mcp_servers[0].env, vec!["A=1", "B=2"]);

        // 「＋ 添加」行仍是同一条路
        app.config_form.mcp_field = McpField::Add(McpList::Env);
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.config_form.mcp_field, McpField::Row(McpList::Env, 2));
        assert_eq!(app.config_form.mcp_servers[0].env.len(), 3);
    }

    /// Ctrl+S 与 s 等效：编辑态里也存得掉（先把眼前这格确认，再存）——
    /// 终端里 Ctrl+S 常被流控吃掉，所以 s 是主路径，两条都得通
    #[tokio::test]
    async fn ctrl_s_saves_from_the_edit_page_and_commits_the_buffer() {
        use crate::app::async_ops::BackendCommand;
        use crate::test_support::ctrl;

        let mut app = mcp_app().await;
        app.config_form.mcp_servers = vec![stdio_server("s")];
        app.config_form.stage = ConfigStage::McpEdit;
        app.config_form.list_row = ListRow::Mcp(0);
        app.config_form.mcp_field = McpField::Name;
        app.drain_backend_commands();

        // 正在改名时按 Ctrl+S：眼前的输入先落进表单，再发保存请求
        app.handle_key(key(KeyCode::Enter));
        app.handle_key(ctrl('u'));
        type_text(&mut app, "gh");
        app.handle_key(ctrl('s'));
        assert_eq!(app.config_form.mcp_servers[0].name, "gh");
        assert_eq!(app.config_form.message.as_deref(), Some("正在保存…"));
        let commands = app.drain_backend_commands();
        assert!(
            commands.iter().any(|envelope| matches!(
                envelope.command,
                BackendCommand::WriteAgentConfig { .. }
            )),
            "Ctrl+S 要真的发保存请求"
        );

        // 导航态的裸 s 是同一个动作
        app.handle_key(key(KeyCode::Char('s')));
        let commands = app.drain_backend_commands();
        assert!(
            commands.iter().any(|envelope| matches!(
                envelope.command,
                BackendCommand::WriteAgentConfig { .. }
            )),
            "s 也要发保存请求"
        );
    }
}
