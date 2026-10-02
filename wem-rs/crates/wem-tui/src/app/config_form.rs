//! ConfigForm — /config 模型配置表单状态（四层：列表 → 编辑 / 模型选择）
//!
//! 对齐 Cherry Studio 的配置流：先配 provider（连接），再从服务商拉取模型
//! 列表（拉取成功 = 地址和 key 都对，兼作连接测试），最后选定默认模型。
//!
//! 交互模型（对标 Claude Code 的终端表单习惯）：
//! - 列表页：默认模型行 + provider 列表一路 ↑↓ 导航；Enter 按行类型分发
//!   （默认模型行 → 选模型层，provider 行 → 编辑页）；a 新增、d 删除、s 保存
//! - 编辑页：↑↓ 选字段；文本字段 Enter 进编辑态（字符输入 / Backspace /
//!   Enter 确认 / Esc 取消）；协议用 ←→ 切换；模型行 Enter 改名、空格切
//!   视觉开关、d 删除；r 从服务商拉取模型（进拉取结果层）；Esc 回列表
//! - 拉取结果层（PickModel）：远端模型列表，Enter 添加进表单（可连续加），
//!   Esc 回编辑页
//! - 默认模型层（PickDefault）：全部已配模型中选一个，Enter 选定回列表

use serde_json::{Value, json};

use crate::app::App;

/// 协议选项（与后端 WireApi 一一对应，循环切换用）
/// 协议选项（←→ 切换）：名字从协议层的 WireApi 派生——手抄一份的下场是
/// 加了新协议没人提醒，表单里永远切不到
pub fn wires() -> [&'static str; 3] {
    let mut out = [""; 3];
    for (i, w) in wem_protocol::provider::WireApi::ALL.into_iter().enumerate() {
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
    /// 读进来的原始 JSON（表单没展示的字段原样带回去）。表单是一张**视图**，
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
}

impl ListRow {
    fn next(self, provider_count: usize) -> Self {
        match self {
            Self::DefaultModel if provider_count > 0 => Self::Provider(0),
            Self::Provider(i) if i + 1 < provider_count => Self::Provider(i + 1),
            row => row,
        }
    }

    fn prev(self) -> Self {
        match self {
            Self::DefaultModel => Self::DefaultModel,
            Self::Provider(0) => Self::DefaultModel,
            Self::Provider(i) => Self::Provider(i - 1),
        }
    }
}

// ─── 状态 ─────────────────────────────────────────────────────

/// 表单所在层
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigStage {
    /// provider 列表（含顶部默认模型行）
    List,
    /// 单个 provider 的字段编辑
    Edit,
    /// 远端模型列表（编辑页 r 拉取的结果；Enter 添加进表单）
    PickModel,
    /// 默认模型选择（全部已配模型中选一个）
    PickDefault,
}

pub struct ConfigFormState {
    pub stage: ConfigStage,
    pub providers: Vec<ProviderForm>,
    pub default_model: String,
    /// 列表页选中行
    pub list_row: ListRow,
    /// 编辑页当前字段
    pub field: FieldRow,
    /// 行内编辑缓冲（Some = 编辑态；None = 字段导航态）
    pub editing: Option<String>,
    /// 选择层（PickModel/PickDefault）的候选与选中索引
    pub pick_items: Vec<String>,
    pub pick_selected: usize,
    /// 选择层的过滤词（字符输入过滤候选，同 Session 浮层；空 = 全部）
    pub pick_filter: String,
    /// 保存反馈（成功/失败消息，下一次操作清除）
    pub message: Option<String>,
    /// 有未保存改动（编辑/增删后置位，保存成功清零；据此做退出二次确认）
    pub dirty: bool,
    /// 退出确认已解锁（有未保存改动时第二次 Esc 才真退出）
    exit_armed: bool,
    /// 保存动作的 pending 标记（tick 异步执行 RPC）
    pub pending_save: bool,
    /// 打开表单的懒加载标记（tick 异步拉配置）
    pub pending_open: bool,
    /// 拉取模型列表的 pending 标记（tick 异步执行 RPC）
    pub pending_fetch: bool,
}

impl ConfigFormState {
    pub fn new() -> Self {
        Self {
            stage: ConfigStage::List,
            providers: Vec::new(),
            default_model: String::new(),
            list_row: ListRow::DefaultModel,
            field: FieldRow::Id,
            editing: None,
            pick_items: Vec::new(),
            pick_selected: 0,
            pick_filter: String::new(),
            message: None,
            dirty: false,
            exit_armed: false,
            pending_save: false,
            pending_open: false,
            pending_fetch: false,
        }
    }

    /// 全部模型候选（默认模型选择层的范围）
    pub fn all_models(&self) -> Vec<String> {
        self.providers
            .iter()
            .flat_map(|p| p.models.iter().map(|m| m.id.clone()))
            .collect()
    }

    /// 选择层过滤后的候选（子串匹配，大小写不敏感；filter 空 = 全部）
    pub fn filtered_pick_items(&self) -> Vec<&str> {
        let needle = self.pick_filter.to_lowercase();
        self.pick_items
            .iter()
            .filter(|m| super::overlay::fuzzy_contains(m, &needle))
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
            ListRow::DefaultModel => None,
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

    /// 确认编辑（Enter）。api_key 例外：空缓冲 = 取消——没输入就是没改动，
    /// 不让「看一眼」变成「清掉 key」（真要清除用编辑态 Ctrl+K）
    fn commit_or_cancel_edit(&mut self) {
        if self.field == FieldRow::ApiKey && self.editing.as_deref().is_some_and(str::is_empty) {
            self.editing = None;
            return;
        }
        self.commit_edit();
    }

    /// 确认编辑：把缓冲写回字段（写入即视为有未保存改动）
    fn commit_edit(&mut self) {
        let Some(buf) = self.editing.take() else {
            return;
        };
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

    fn current_mut(&mut self) -> Option<&mut ProviderForm> {
        match self.list_row {
            ListRow::Provider(i) => self.providers.get_mut(i),
            ListRow::DefaultModel => None,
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
    form
}

/// 表单 → agent.config.write 的 JSON（只带表单管的三个字段；key 的
/// ***打码值原样传回，daemon 端还原成旧值）
pub fn to_json(form: &ConfigFormState) -> Value {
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
    json!({
        "default_model": form.default_model,
        "providers": providers,
    })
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
                    let n = self
                        .config_form
                        .current()
                        .map(|p| p.models.len())
                        .unwrap_or(0);
                    self.config_form.field = self.config_form.field.next(n);
                }
                // Ctrl+K：api_key 专用「清除」（置空确认）——空缓冲 Enter 是
                // 取消，真想清掉 key 走这里
                KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if self.config_form.field == FieldRow::ApiKey {
                        self.config_form.editing = Some(String::new());
                        self.config_form.commit_edit();
                    }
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
            ConfigStage::PickModel | ConfigStage::PickDefault => self.handle_config_pick_key(key),
        }
    }

    /// 列表页：↑↓ 导航（默认模型行 + providers 一路走）、Enter 按行分发、
    /// a 新增、d 删除、s 保存
    fn handle_config_list_key(&mut self, key: crossterm::event::KeyEvent) {
        use crossterm::event::KeyCode;
        // 除 Esc 外的任何操作都重置退出确认（解锁后又改了东西，重新确认）
        let armed = self.config_form.exit_armed;
        self.config_form.exit_armed = false;
        let n = self.config_form.providers.len();
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.config_form.list_row = self.config_form.list_row.prev();
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.config_form.list_row = self.config_form.list_row.next(n);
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
            },
            // a 新增 provider（id 待填，唯一可编辑 id 的时机）
            KeyCode::Char('a') => {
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
                self.config_form.list_row = ListRow::Provider(self.config_form.providers.len() - 1);
                self.config_form.stage = ConfigStage::Edit;
                self.config_form.field = FieldRow::Id;
                self.config_form.editing = Some(String::new());
                self.config_form.dirty = true;
            }
            // d 删除选中 provider（至少留一个，保存校验也要求非空）
            KeyCode::Char('d') => {
                if let ListRow::Provider(i) = self.config_form.list_row {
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
            }
            KeyCode::Char('s') => {
                self.config_form.pending_save = true;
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

    /// 编辑页：↑↓ 字段导航、Enter 编辑/新增模型、←→ 切协议、空格切视觉、
    /// d 删模型、r 拉取模型列表、s 保存
    fn handle_config_edit_key(&mut self, key: crossterm::event::KeyEvent) {
        use crossterm::event::KeyCode;
        // 编辑页必然停在某个 provider 行上
        let pi = match self.config_form.list_row {
            ListRow::Provider(i) => i,
            ListRow::DefaultModel => return,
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
                    self.config_form.pending_fetch = true;
                    self.config_form.message = Some("正在从服务商拉取模型列表…".into());
                } else {
                    self.config_form.message = Some("先填好标识和接口地址再拉取".into());
                }
            }
            // s：保存（与列表页同一动作；编辑态下 s 是普通字符，走不到这里）
            KeyCode::Char('s') => {
                self.config_form.pending_save = true;
            }
            KeyCode::Esc => {
                self.config_form.stage = ConfigStage::List;
            }
            _ => {}
        }
    }

    /// 选择层（PickModel / PickDefault）：↑↓ 导航、Enter 执行、Esc 返回
    fn handle_config_pick_key(&mut self, key: crossterm::event::KeyEvent) {
        use crossterm::event::KeyCode;
        // 过滤输入中（有过滤词）→ j/k 让位为普通字符（对齐 Session 浮层：
        // 否则含 j/k 的模型名永远无法输入）
        let visible = self.config_form.filtered_pick_items();
        let typing = !self.config_form.pick_filter.is_empty();
        match key.code {
            // 方向键恒导航；j/k 在过滤输入中让位给字符（与 Session /
            // History 浮层同一条约定——此前三处行为不一致，过滤后方向键失效）
            KeyCode::Up => {
                self.config_form.pick_selected = self.config_form.pick_selected.saturating_sub(1);
            }
            KeyCode::Down => {
                if self.config_form.pick_selected + 1 < visible.len() {
                    self.config_form.pick_selected += 1;
                }
            }
            KeyCode::Char('k') if !typing => {
                self.config_form.pick_selected = self.config_form.pick_selected.saturating_sub(1);
            }
            KeyCode::Char('j') if !typing => {
                if self.config_form.pick_selected + 1 < visible.len() {
                    self.config_form.pick_selected += 1;
                }
            }
            KeyCode::Enter => match self.config_form.stage {
                // 添加选中模型进当前 provider（去重；可连续加，已添加的标 ✓）
                ConfigStage::PickModel => {
                    if let ListRow::Provider(pi) = self.config_form.list_row
                        && let Some(id) = visible
                            .get(self.config_form.pick_selected)
                            .map(|s| s.to_string())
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
                    if let Some(m) = visible.get(self.config_form.pick_selected) {
                        self.config_form.default_model = m.to_string();
                        self.config_form.stage = ConfigStage::List;
                        self.config_form.dirty = true;
                    }
                }
                _ => {}
            },
            // 过滤输入（同 Session 浮层：字符进 filter，Backspace 删）
            KeyCode::Backspace => {
                self.config_form.pick_filter.pop();
                self.config_form.pick_selected = 0;
            }
            KeyCode::Char(c) => {
                self.config_form.pick_filter.push(c);
                self.config_form.pick_selected = 0;
            }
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

// ─── 异步管线（impl App；tick 消费 pending 标记）──────────────

impl App {
    /// /config 打开（tick 消费）：拉配置填表单，进浮层
    pub(crate) async fn open_config_form(&mut self) {
        match self.agent.client.read_agent_settings().await {
            Ok(agent) => {
                self.config_form = from_json(&agent);
                self.picker.open(crate::app::OverlayKind::Config);
            }
            Err(e) => {
                self.main.chat.push_entry(crate::app::ChatEntry::Error {
                    text: format!("读取模型配置失败: {e}"),
                });
            }
        }
    }

    /// 保存（tick 消费）：先本地校验，再表单 → 服务端；成功后重拉（刷新
    /// 打码 key）并清未保存标记，失败把错误显示在表单里
    pub(crate) async fn save_config_form(&mut self) {
        if let Some(e) = self.config_form.validate() {
            self.config_form.message = Some(format!("✗ 保存失败：{e}"));
            return;
        }
        let payload = to_json(&self.config_form);
        // 保存前记录旧默认模型——default_model 变了才自动切换当前会话
        // （用户改了默认模型通常是想立即用上；其他字段变更不误切）
        let old_default = self.config_form.default_model.clone();
        match self.agent.client.write_agent_settings(&payload).await {
            Ok(()) => {
                self.config_form.dirty = false;
                self.config_form.exit_armed = false;
                self.config_form.message = Some("✓ 已保存，下一轮对话生效".into());
                if let Ok(agent) = self.agent.client.read_agent_settings().await {
                    let stage = self.config_form.stage;
                    let list_row = self.config_form.list_row;
                    let field = self.config_form.field;
                    // 重拉数据换掉 providers/default_model 即可——状态字段
                    // （message/dirty/exit_armed）保留，否则「已保存」回显
                    // 被 from_json 的清空覆盖，用户看不到任何成功提示
                    let message = self.config_form.message.clone();
                    let dirty = self.config_form.dirty;
                    let exit_armed = self.config_form.exit_armed;
                    self.config_form = from_json(&agent);
                    self.config_form.message = message;
                    self.config_form.dirty = dirty;
                    self.config_form.exit_armed = exit_armed;
                    self.config_form.stage = stage;
                    // 行位置恢复（providers 数量未变，钳位只是防御）
                    self.config_form.list_row = match list_row {
                        row @ ListRow::DefaultModel => row,
                        ListRow::Provider(i) => ListRow::Provider(
                            i.min(self.config_form.providers.len().saturating_sub(1)),
                        ),
                    };
                    self.config_form.field = field;
                }
                // 重拉模型列表（provider 可能新增/删减；/model 列表与
                // 自动切换都依赖它是最新的）
                if let Ok(models) = self.agent.client.list_models().await
                    && !models.is_empty()
                {
                    self.agent.models = models;
                }
                // default_model 变了且新默认可用 → 自动切换当前会话模型，
                // 右上角（env.model）立即更新，不必等新会话
                let new_default = self.config_form.default_model.clone();
                if old_default != new_default
                    && !new_default.is_empty()
                    && self.agent.models.contains(&new_default)
                {
                    match self
                        .agent
                        .client
                        .set_session_model(&self.agent.session_id, &new_default)
                        .await
                    {
                        Ok(()) => {
                            self.env.model = new_default.clone();
                            self.config_form.message =
                                Some(format!("✓ 已保存，模型已切换 → {new_default}"));
                        }
                        Err(e) => {
                            self.config_form.message =
                                Some(format!("✓ 已保存（但切换会话模型失败：{e}）"));
                        }
                    }
                }
            }
            Err(e) => {
                self.config_form.message = Some(format!("✗ 保存失败：{e}"));
            }
        }
    }

    /// 拉取模型列表（tick 消费）：表单当前 provider 的地址/协议/打码 key →
    /// 服务端探测（key 还原成真值，不出 daemon）。成功进拉取结果层，
    /// 失败把人话错误显示在表单里
    pub(crate) async fn fetch_provider_models(&mut self) {
        let pi = match self.config_form.list_row {
            ListRow::Provider(i) => i,
            ListRow::DefaultModel => return,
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
        match self.agent.client.list_provider_models(&payload).await {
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
    use super::*;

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
        let out = to_json(&from_json(&agent));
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
        let out = to_json(&form);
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
    fn list_row_navigation_covers_default_model_and_providers() {
        // 默认模型行是列表第一项：↓ 进 providers，Provider(0) ↑ 回默认模型行
        assert_eq!(ListRow::DefaultModel.next(2), ListRow::Provider(0));
        assert_eq!(ListRow::Provider(0).next(2), ListRow::Provider(1));
        assert_eq!(ListRow::Provider(1).next(2), ListRow::Provider(1));
        assert_eq!(ListRow::Provider(0).prev(), ListRow::DefaultModel);
        assert_eq!(ListRow::Provider(1).prev(), ListRow::Provider(0));
        assert_eq!(ListRow::DefaultModel.prev(), ListRow::DefaultModel);
        // 没有 provider 时默认模型行不动
        assert_eq!(ListRow::DefaultModel.next(0), ListRow::DefaultModel);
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
}
