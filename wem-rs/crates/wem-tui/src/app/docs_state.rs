//! 文档视图：状态 + 交互 + 数据操作
//!
//! 从 app.rs 拆出，保持 App 核心（对话循环/权限/渲染）与文档浏览解耦。
//! 独立模块便于维护与复用：所有文档树/块树的组织、按键分派、块编辑
//! 都在这里，App 仅通过 handle_key 委托 + DocsAction 收动作。
//!
//! 数据通过 DaemonApi（WS 连 daemon）操作，不走本地 SQLite。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use wem_protocol::knowledge::{Block, Document};

// ─── 模式与动作 ─────────────────────────────────────────────

/// 文档视图模式：浏览态（文档列表 + 快捷键）/ 编辑态（全屏编辑）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocsMode {
    /// 浏览态（默认）：当前目录文档列表，↑↓ 选择、Enter 打开、n 新建、d 删除
    Browse,
    /// 编辑态（全屏）：内容区就是文本编辑器，光标直接编辑
    Edit,
}

/// 浏览态帮助（? 显示）
const HELP: &str = concat!(
    "浏览态（文档列表）:\n",
    "  ↑↓ / j k       选择文档\n",
    "  Enter           打开文档编辑\n",
    "  → / l           进入子目录 · ← / h 上级 · g 回根\n",
    "  n               新建文档\n",
    "  d               删除选中（再按 d 确认）\n",
    "  ?               本帮助 · Esc/Tab 退出视图\n",
    "编辑态（全屏）:\n",
    "  ↑↓ 移动光标 · 打字输入 · Enter 换行\n",
    "  Backspace 删除/合并 · Esc 保存返回",
);

/// 文档视图向 App 报告的动作（App 据此决定是否切换回对话视图）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocsAction {
    /// 无特殊动作，停留在文档视图
    None,
    /// 用户请求退出文档视图（Tab）
    ExitView,
}

// ─── 状态 ───────────────────────────────────────────────────

/// 文档浏览视图状态（浏览态 + 全屏编辑态）
pub struct DocsState {
    /// 全部文档
    pub docs: Vec<Document>,
    /// 列表选中行索引（浏览态选择文档）
    pub selected: usize,
    /// 当前目录（树导航）：指向一个文档节点作为"目录"，None = 根
    pub cwd: Option<String>,
    /// 当前打开的文档 ID
    pub open_doc: Option<String>,
    /// 打开文档的块（按 sort 线性序）
    pub blocks: Vec<Block>,
    /// 内容区滚动偏移（文档内容过长时）
    pub block_scroll: usize,
    /// 当前模式（浏览态 / 编辑态）
    pub mode: DocsMode,
    /// 提示区（帮助 / 删除确认 / 已删除 / 错误），非空时覆盖列表显示
    pub status: String,
    /// 列表滚动偏移（渲染时按选中项保持可见）
    pub list_scroll: usize,
    /// 命令结果 / 帮助面板的独立滚动偏移（复用 list_scroll 会与列表
    /// 互相干扰：列表滚过后打开帮助，标题被裁掉）
    pub status_scroll: usize,
    /// 打开时的 Markdown 快照：保存前比对，未改动不写库
    pub edit_snapshot: String,
    /// 编辑文本版本（每次改动 +1）：编辑视口的行索引缓存据此失效
    pub edit_version: u64,
    /// 编辑视口行索引缓存（edit_version, 文本长度, 块序号, 代码行标记）——
    /// 渲染每帧全量重扫是 O(n)，未编辑帧应零成本
    pub edit_render_cache: Option<(u64, usize, Vec<u32>, Vec<bool>)>,
    /// 新建标题输入态：n 触发，底部显示标题输入行
    pub new_title_active: bool,
    /// 标题输入缓冲（Enter 创建，Esc 取消）
    pub new_title: String,
    /// 删除确认态：d 触发，再按 d 确认删除，其他键取消
    pub confirm_delete: bool,
    /// 编辑态：整个文档的 Markdown 文本缓冲（所见即 markdown 语法）
    pub edit_text: String,
    /// 编辑态光标所在行
    pub edit_line: usize,
    /// 编辑态光标所在列（字符偏移）
    pub edit_col: usize,
    /// 编辑态可视行数（render 每帧写入；光标移动时据此滚动保持可见）
    pub edit_view_h: usize,
}

impl DocsState {
    /// 设置命令结果 / 帮助信息（同时复位面板滚动——每次打开从顶部看）
    pub fn set_status(&mut self, text: String) {
        self.status = text;
        self.status_scroll = 0;
    }

    pub fn new(docs: Vec<Document>) -> Self {
        Self {
            docs,
            selected: 0,
            cwd: None,
            open_doc: None,
            blocks: Vec::new(),
            block_scroll: 0,
            mode: DocsMode::Browse,
            status: String::new(),
            list_scroll: 0,
            status_scroll: 0,
            edit_snapshot: String::new(),
            edit_version: 0,
            edit_render_cache: None,
            new_title_active: false,
            new_title: String::new(),
            confirm_delete: false,
            edit_text: String::new(),
            edit_line: 0,
            edit_col: 0,
            edit_view_h: 0,
        }
    }

    /// 文档视图按键入口
    pub async fn handle_key(
        &mut self,
        key: KeyEvent,
        client: &dyn crate::daemon_api::DaemonApi,
    ) -> DocsAction {
        match self.mode {
            DocsMode::Edit => self.handle_edit(key, client).await,
            DocsMode::Browse => self.handle_browse(key, client).await,
        }
    }

    // ─── 浏览态：文档列表 + 快捷键（无命令栏）────────────

    async fn handle_browse(
        &mut self,
        key: KeyEvent,
        client: &dyn crate::daemon_api::DaemonApi,
    ) -> DocsAction {
        // 新建标题输入态：优先接管所有键
        if self.new_title_active {
            return self.handle_new_title(key, client).await;
        }
        // 删除确认态：再按 d 确认删除，其他键取消
        if self.confirm_delete {
            self.confirm_delete = false;
            self.status.clear();
            if key.code == KeyCode::Char('d') {
                self.do_delete(client).await;
            }
            return DocsAction::None;
        }
        match key.code {
            // Esc：有提示先清提示回列表；无提示退出文档视图
            KeyCode::Esc => {
                if !self.status.is_empty() {
                    self.status.clear();
                } else {
                    return DocsAction::ExitView;
                }
            }
            KeyCode::Tab => return DocsAction::ExitView,
            KeyCode::Up | KeyCode::Char('k') => {
                if self.selected > 0 {
                    self.selected -= 1;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let n = self.children_docs().len();
                if n > 0 && self.selected + 1 < n {
                    self.selected += 1;
                }
            }
            // Enter：有提示先清除；否则打开选中文档
            KeyCode::Enter => {
                if !self.status.is_empty() {
                    self.status.clear();
                } else {
                    self.open_selected_doc(client).await;
                }
            }
            // 目录导航（替代 /cd 命令）：→ 进入子目录，← 上级，g 回根
            KeyCode::Right | KeyCode::Char('l') => self.enter_selected_dir(),
            KeyCode::Left | KeyCode::Char('h') => self.go_up(),
            KeyCode::Char('g') => {
                self.cwd = None;
                self.selected = 0;
                self.status.clear();
            }
            // 新建（替代 /new）：进入标题输入态
            KeyCode::Char('n') => {
                self.new_title_active = true;
                self.new_title.clear();
                self.status.clear();
            }
            // 删除（替代 /rm）：进入确认态
            KeyCode::Char('d') => {
                // 先取标题（避免借用 self 与后续赋值冲突）
                let title = self
                    .children_docs()
                    .get(self.selected)
                    .map(|d| d.title.clone());
                if let Some(title) = title {
                    self.confirm_delete = true;
                    self.set_status(format!("删除 [{title}]？再按 d 确认 · 其他键取消"));
                }
            }
            KeyCode::Char('?') => {
                self.set_status(HELP.to_string());
            }
            // 提示显示时其他键先清除提示（避免列表不可见时按键效果无法感知）
            _ => {
                if !self.status.is_empty() {
                    self.status.clear();
                }
            }
        }
        DocsAction::None
    }

    /// 新建标题输入：Enter 创建并进入编辑，Esc 取消，其余字符输入标题
    async fn handle_new_title(
        &mut self,
        key: KeyEvent,
        client: &dyn crate::daemon_api::DaemonApi,
    ) -> DocsAction {
        match key.code {
            KeyCode::Enter => {
                let title = self.new_title.trim().to_string();
                self.new_title_active = false;
                if !title.is_empty() {
                    self.create_doc(&title, client).await;
                }
            }
            KeyCode::Esc => self.new_title_active = false,
            KeyCode::Char(c) => self.new_title.push(c),
            KeyCode::Backspace => {
                self.new_title.pop();
            }
            _ => {}
        }
        DocsAction::None
    }

    /// 进入选中子文档的目录（替代 /cd 名称）
    fn enter_selected_dir(&mut self) {
        if let Some(d) = self.children_docs().get(self.selected) {
            self.cwd = Some(d.doc_id.clone());
            self.selected = 0;
            self.status.clear();
        }
    }

    /// 返回上级目录（替代 cd ..）
    fn go_up(&mut self) {
        self.cwd = self
            .cwd
            .clone()
            .and_then(|id| self.docs.iter().find(|d| d.doc_id == id))
            .and_then(|d| d.parent_doc_id.clone());
        self.selected = 0;
        self.status.clear();
    }

    /// 删除选中文档（已在确认态再按 d 触发）
    async fn do_delete(&mut self, client: &dyn crate::daemon_api::DaemonApi) {
        let Some((id, title)) = self
            .children_docs()
            .get(self.selected)
            .map(|d| (d.doc_id.clone(), d.title.clone()))
        else {
            return;
        };
        if let Err(e) = client.delete_document(&id).await {
            // 失败要停在这里：下面还有一条无条件的「已删除」回执，会把失败
            // 提示盖掉，用户以为删掉了（文档其实还在）
            self.set_status(format!("删除文档失败：{e}（文档保留）"));
            self.refresh(client).await;
            return;
        }
        self.refresh(client).await;
        if self.open_doc.as_deref() == Some(id.as_str()) {
            self.open_doc = None;
            self.blocks.clear();
        }
        if self.selected >= self.children_docs().len() && self.selected > 0 {
            self.selected -= 1;
        }
        self.set_status(format!("已删除 [{}]", title));
    }

    async fn create_doc(&mut self, title: &str, client: &dyn crate::daemon_api::DaemonApi) {
        let doc_id = uuid::Uuid::now_v7().to_string();
        // 时间戳统一 epoch-millis（与 ws.rs / LoroBackend 一致，保证跨来源 modified 排序正确）
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
            .to_string();
        let doc = Document {
            doc_id: doc_id.clone(),
            title: title.to_string(),
            icon: None,
            file_ids: Vec::new(),
            tags: Vec::new(),
            // 挂到当前目录（cwd）下，实现 cd 导航里的"在当前目录新建"
            parent_doc_id: self.cwd.clone(),
            created: now.clone(),
            modified: now,
            author: "user:cli".to_string(),
            permission: None,
        };
        if let Err(e) = client.create_document(&doc).await {
            self.set_status(format!("创建文档失败：{e}"));
            return;
        }
        self.refresh(client).await;
        self.open_doc = Some(doc_id);
        self.blocks.clear();
        self.block_scroll = 0;
        self.edit_text = String::new();
        self.edit_version += 1;
        self.edit_line = 0;
        self.edit_col = 0;
        self.status.clear();
        self.mode = DocsMode::Edit;
    }

    /// 重新加载文档列表（进入文档视图 / 新建删除后刷新）
    pub async fn refresh(&mut self, client: &dyn crate::daemon_api::DaemonApi) {
        if let Ok(docs) = client.list_documents().await {
            self.docs = docs;
        }
    }

    // ─── 编辑态：Markdown 文本编辑（所见即 markdown 语法）──

    async fn handle_edit(
        &mut self,
        key: KeyEvent,
        client: &dyn crate::daemon_api::DaemonApi,
    ) -> DocsAction {
        match key.code {
            KeyCode::Tab => {
                self.save_edit(client).await;
                return DocsAction::ExitView;
            }
            // Esc：保存（解析 Markdown → 块）并回浏览态
            KeyCode::Esc => {
                self.save_edit(client).await;
                return DocsAction::None;
            }
            // 编辑态只有方向键：j/k/h/l 是正文字符（vim 键位只在浏览态生效）
            KeyCode::Up => self.move_line(-1),
            KeyCode::Down => self.move_line(1),
            KeyCode::Left => self.move_col(-1),
            KeyCode::Right => self.move_col(1),
            KeyCode::Home => self.edit_col = 0,
            KeyCode::End => self.edit_col = self.current_line_len(),
            KeyCode::Enter => self.split_line(),
            KeyCode::Backspace => self.delete_backspace(),
            KeyCode::Delete => self.delete_forward(),
            // 未绑定的 Ctrl 组合不插入字符（Ctrl+Z/A/S/D… 是编辑器的常用
            // 误按，此前会静默把字母写进正文并随 Esc 落库）；AltGr 报
            // Ctrl+Alt，放行——与主输入框同一套守卫
            KeyCode::Char(_)
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) => {}
            KeyCode::Char(c) => self.insert_char(c),
            _ => {}
        }
        DocsAction::None
    }

    /// 保存：Markdown 文本 → 解析块 → 匹配保留 ID → 写库，回浏览态
    async fn save_edit(&mut self, client: &dyn crate::daemon_api::DaemonApi) {
        let Some(doc_id) = self.open_doc.clone() else {
            self.mode = DocsMode::Browse;
            return;
        };
        // 未改动不写库：此前 Esc/Tab 无条件全量替换（reconcile 还会重置
        // 各块时间，CRDT 后端每次保存产生全量新操作）
        if self.edit_text == self.edit_snapshot {
            self.mode = DocsMode::Browse;
            self.status.clear();
            return;
        }
        use crate::markdown_blocks::{markdown_to_blocks, reconcile_ids};
        let new = markdown_to_blocks(&self.edit_text);
        let old = self.blocks.clone();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
            .to_string();
        let reconciled = reconcile_ids(&old, &new, &doc_id, "user:cli", &now);
        // 原子替换：单事务删旧块 + 写新块 + 一次索引重建（失败自动回滚，不丢块）
        if let Err(e) = client.replace_doc_blocks(&doc_id, &reconciled).await {
            // 保存失败：留在编辑态、提示原因（编辑内容不丢，可重试/拷贝）
            self.set_status(format!("保存失败：{e}"));
            return;
        }
        self.edit_snapshot = self.edit_text.clone();
        self.blocks = client.list_blocks(&doc_id).await.unwrap_or_default();
        self.mode = DocsMode::Browse;
        self.status.clear();
    }

    // ─── 文本编辑辅助 ─────────────────────────────────────

    fn line_count(&self) -> usize {
        if self.edit_text.is_empty() {
            1
        } else {
            self.edit_text.lines().count()
        }
    }

    fn current_line(&self) -> &str {
        self.edit_text.lines().nth(self.edit_line).unwrap_or("")
    }

    fn current_line_len(&self) -> usize {
        self.current_line().chars().count()
    }

    fn line_col_byte(line: &str, col: usize) -> usize {
        line.char_indices()
            .nth(col)
            .map(|(i, _)| i)
            .unwrap_or(line.len())
    }

    /// 光标在 edit_text 中的字节位置
    fn edit_pos(&self) -> usize {
        let mut pos = 0usize;
        for (i, line) in self.edit_text.split_inclusive('\n').enumerate() {
            if i == self.edit_line {
                let l = line.trim_end_matches('\n');
                return pos + Self::line_col_byte(l, self.edit_col);
            }
            pos += line.len();
        }
        self.edit_text.len()
    }

    fn move_line(&mut self, delta: isize) {
        let new_line = (self.edit_line as isize + delta)
            .clamp(0, self.line_count().saturating_sub(1) as isize) as usize;
        self.edit_line = new_line;
        let len = self.current_line_len();
        if self.edit_col > len {
            self.edit_col = len;
        }
        self.clamp_scroll_to_cursor();
    }

    fn move_col(&mut self, delta: isize) {
        let len = self.current_line_len();
        let new = (self.edit_col as isize + delta).clamp(0, len as isize) as usize;
        self.edit_col = new;
    }

    fn insert_char(&mut self, c: char) {
        let pos = self.edit_pos();
        self.edit_text.insert(pos, c);
        self.edit_version += 1;
        if c == '\n' {
            self.edit_line += 1;
            self.edit_col = 0;
            self.clamp_scroll_to_cursor();
        } else {
            self.edit_col += 1;
        }
    }

    /// 在光标处插入一段文本（粘贴用）：换行归一后一次插入，光标落到末尾。
    /// 与逐字符的 insert_char 结果一致，但长文本不必每字符重扫一遍全文
    pub fn insert_text(&mut self, text: &str) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        if normalized.is_empty() {
            return;
        }
        let pos = self.edit_pos();
        self.edit_text.insert_str(pos, &normalized);
        self.edit_version += 1;
        let newlines = normalized.matches('\n').count();
        if newlines > 0 {
            self.edit_line += newlines;
            let tail = normalized.rsplit('\n').next().unwrap_or("");
            self.edit_col = tail.chars().count();
        } else {
            self.edit_col += normalized.chars().count();
        }
        self.clamp_scroll_to_cursor();
    }

    /// Enter：在光标处拆行
    fn split_line(&mut self) {
        self.insert_char('\n');
    }

    fn delete_backspace(&mut self) {
        let pos = self.edit_pos();
        if pos == 0 {
            return;
        }
        // 是否在行首且上方有行（合并行）：记录原上一行长度，合并后光标落在此处
        let prev_len = if self.edit_col == 0 && self.edit_line > 0 {
            self.edit_text
                .lines()
                .nth(self.edit_line - 1)
                .map(|l| l.chars().count())
                .unwrap_or(0)
        } else {
            0
        };
        // 前一个字符的字节宽（中文等多字节）
        let prev_ch = self.edit_text[..pos]
            .chars()
            .last()
            .map(|c| c.len_utf8())
            .unwrap_or(1);
        self.edit_text.remove(pos - prev_ch);
        self.edit_version += 1;
        if self.edit_col > 0 {
            self.edit_col -= 1;
        } else if self.edit_line > 0 {
            // 行首合并：光标到原上一行末尾
            self.edit_line -= 1;
            self.edit_col = prev_len;
            self.clamp_scroll_to_cursor();
        }
    }

    fn delete_forward(&mut self) {
        let pos = self.edit_pos();
        if pos >= self.edit_text.len() {
            return;
        }
        let ch = self.edit_text[pos..]
            .chars()
            .next()
            .map(|c| c.len_utf8())
            .unwrap_or(1);
        self.edit_text.remove(pos);
        if ch == 1 && self.edit_text.as_bytes().get(pos).copied() == Some(b'\n') {
            // 删的是换行 → 下一行上移，光标保持当前行
        }
    }

    /// 光标所在行变动后，把滚动偏移夹到"光标可见"区间（上下各留 2 行边距）。
    /// 光标是编辑锚点：无论从底部继续编辑，还是滚轮平移视口后回来，都能回到可编辑视野。
    fn clamp_scroll_to_cursor(&mut self) {
        if self.edit_view_h == 0 {
            return; // 尚未渲染（无视口高度），跳过
        }
        let margin = 2usize; // 视口上下边距（保持上下文可见）
        let vh = self.edit_view_h;
        let cur = self.edit_line + 2; // 内容行在列表中的索引（标题行 + 空行 + 内容）
        // 可行滚动区间：
        //   hi = cur - margin        → 光标距顶边 ≥ margin
        //   lo = cur - (vh-1-margin) → 光标距底边 ≥ margin（视口不足以留边时自然下限）
        let lo = cur.saturating_sub(vh.saturating_sub(1).saturating_sub(margin));
        let hi = cur.saturating_sub(margin);
        self.block_scroll = if lo > hi {
            0 // 极端小视口：回顶
        } else {
            self.block_scroll.clamp(lo, hi)
        };
    }

    // ─── 树组织（纯逻辑，供 UI 与导航复用）──────────────────

    /// 文档可视行：按 parent 组织成缩进树（/ls 列表 + 文档浏览共用）
    /// 当前目录（cwd）的直接子文档（cd 导航用）
    pub fn children_docs(&self) -> Vec<&Document> {
        let cwd = self.cwd.as_deref();
        self.docs
            .iter()
            .filter(|d| d.parent_doc_id.as_deref() == cwd)
            .collect()
    }

    /// 当前路径（如 /工作/子项目），根为 "/"
    pub fn cwd_path(&self) -> String {
        let mut path = Vec::new();
        let mut cur = self.cwd.clone();
        while let Some(id) = cur {
            match self.docs.iter().find(|d| d.doc_id == id) {
                Some(d) => {
                    path.push(d.title.clone());
                    cur = d.parent_doc_id.clone();
                }
                None => break,
            }
        }
        path.reverse();
        if path.is_empty() {
            "/".to_string()
        } else {
            format!("/{}", path.join("/"))
        }
    }

    /// 块可视行：(block_id, depth)。
    ///
    /// 打开当前选中文档（Enter），加载块并进入编辑态
    async fn open_selected_doc(&mut self, client: &dyn crate::daemon_api::DaemonApi) {
        let doc_id = match self.children_docs().get(self.selected) {
            Some(d) => d.doc_id.clone(),
            None => return,
        };
        {
            // 读取失败保持原状（此前 unwrap_or_default 会用空列表静默覆盖）
            let blocks = match client.list_blocks(&doc_id).await {
                Ok(b) => b,
                Err(e) => {
                    self.set_status(format!("读取文档失败：{e}"));
                    return;
                }
            };
            self.blocks = blocks;
            self.open_doc = Some(doc_id);
            self.block_scroll = 0;
            // 打开 → 序列化为 Markdown 文本缓冲（所见即 markdown）
            self.edit_text = crate::markdown_blocks::blocks_to_markdown(&self.blocks);
            self.edit_version += 1;
            self.edit_snapshot = self.edit_text.clone();
            self.edit_line = 0;
            self.edit_col = 0;
            self.status.clear();
            // 含无法无损表达的富块：Markdown 缓冲里只有纯文本，保存会降级——
            // 打开时就显式提示（此前保存静默把表格/图片坍塌成纯文本段落）
            use wem_protocol::knowledge::BlockType;
            if self.blocks.iter().any(|b| {
                matches!(
                    b.block_type,
                    BlockType::Table
                        | BlockType::Image
                        | BlockType::Audio
                        | BlockType::Video
                        | BlockType::Iframe
                        | BlockType::Embed
                        | BlockType::File
                        | BlockType::DocumentRef
                        | BlockType::DatabaseRef
                        | BlockType::MathBlock
                )
            }) {
                self.set_status("⚠ 含富块（表格/图片/引用等）——保存会降级为纯文本段落".to_string());
            }
            self.mode = DocsMode::Edit;
        }
    }
}

// ─── 单元测试：平铺逻辑 + 光标编辑 ──────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_move_scrolls_viewport_to_keep_visible() {
        let mut st = DocsState::new(vec![]);
        st.edit_view_h = 10; // 模拟视口 10 行（上下各留 2 行边距）
        st.edit_text = (0..40)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        st.edit_line = 0;
        st.edit_col = 0;

        // 光标下移 15 行：视口应跟随，光标保持在视口内
        st.move_line(15);
        assert_eq!(st.edit_line, 15);
        let vis = st.edit_line as isize - st.block_scroll as isize;
        assert!(
            (2..=7).contains(&vis),
            "光标应保持在边距内: vis={vis} scroll={}",
            st.block_scroll
        );

        // 光标回顶部：视口收缩回 0
        st.move_line(-15);
        assert_eq!(st.edit_line, 0);
        assert_eq!(st.block_scroll, 0);

        // 行内 Enter 换行同样带动视口
        st.edit_line = 20;
        st.edit_col = 0;
        st.split_line();
        assert_eq!(st.edit_line, 21);
        let vis = st.edit_line as isize - st.block_scroll as isize;
        assert!((2..=7).contains(&vis), "换行后光标应保持可见: vis={vis}");
    }

    #[test]
    fn text_insert_and_delete() {
        let mut st = DocsState::new(vec![]);
        st.edit_text = "你好世界".into();
        st.edit_line = 0;
        st.edit_col = 2;
        st.insert_char('X');
        assert_eq!(st.edit_text, "你好X世界");
        assert_eq!(st.edit_col, 3);
        st.delete_backspace();
        assert_eq!(st.edit_text, "你好世界");
        assert_eq!(st.edit_col, 2);
    }

    #[test]
    fn text_enter_splits_line() {
        let mut st = DocsState::new(vec![]);
        st.edit_text = "第一行第二行".into();
        st.edit_line = 0;
        st.edit_col = 3;
        st.split_line();
        assert_eq!(st.edit_text, "第一行\n第二行");
        assert_eq!(st.edit_line, 1);
        assert_eq!(st.edit_col, 0);
    }

    #[test]
    fn text_backspace_joins_lines() {
        let mut st = DocsState::new(vec![]);
        st.edit_text = "第一行\n第二行".into();
        st.edit_line = 1;
        st.edit_col = 0;
        st.delete_backspace();
        assert_eq!(st.edit_text, "第一行第二行");
        assert_eq!(st.edit_line, 0);
        assert_eq!(st.edit_col, 3);
    }
}
