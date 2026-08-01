//! 文档视图：状态 + 交互 + 数据操作
//!
//! 从 app.rs 拆出，保持 App 核心（对话循环/权限/渲染）与文档浏览解耦。
//! 独立模块便于维护与复用：所有文档树/块树的组织、按键分派、块编辑
//! 都在这里，App 仅通过 `handle_key` 委托 + `DocsAction` 收动作。
//!
//! 数据直接调 SqliteStore（进程内），不走 HTTP。

use std::collections::HashMap;

use crossterm::event::{KeyCode, KeyEvent};

use wem_core::knowledge::model::{Block, Document};
use wem_core::knowledge::storage::{BlockStore, DocumentStore, SqliteStore};

// ─── 模式与动作 ─────────────────────────────────────────────

/// 文档视图模式：浏览态（文档列表 + 快捷键）/ 编辑态（全屏编辑）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocsMode {
    /// 浏览态（默认）：当前目录文档列表，↑↓ 选择、Enter 打开、n 新建、d 删除
    Browse,
    /// 编辑态（全屏）：内容区就是文本编辑器，光标直接编辑
    Edit,
}

/// 浏览态帮助（`?` 显示）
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
    /// 新建标题输入态：`n` 触发，底部显示标题输入行
    pub new_title_active: bool,
    /// 标题输入缓冲（Enter 创建，Esc 取消）
    pub new_title: String,
    /// 删除确认态：`d` 触发，再按 `d` 确认删除，其他键取消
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
    pub fn handle_key(&mut self, key: KeyEvent, store: &SqliteStore) -> DocsAction {
        match self.mode {
            DocsMode::Edit => self.handle_edit(key, store),
            DocsMode::Browse => self.handle_browse(key, store),
        }
    }

    // ─── 浏览态：文档列表 + 快捷键（无命令栏）────────────

    fn handle_browse(&mut self, key: KeyEvent, store: &SqliteStore) -> DocsAction {
        // 新建标题输入态：优先接管所有键
        if self.new_title_active {
            return self.handle_new_title(key, store);
        }
        // 删除确认态：再按 d 确认删除，其他键取消
        if self.confirm_delete {
            self.confirm_delete = false;
            self.status.clear();
            if key.code == KeyCode::Char('d') {
                self.do_delete(store);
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
                    self.open_selected_doc(store);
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
                    self.status = format!("删除 [{title}]？再按 d 确认 · 其他键取消");
                }
            }
            KeyCode::Char('?') => {
                self.status = HELP.to_string();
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
    fn handle_new_title(&mut self, key: KeyEvent, store: &SqliteStore) -> DocsAction {
        match key.code {
            KeyCode::Enter => {
                let title = self.new_title.trim().to_string();
                self.new_title_active = false;
                if !title.is_empty() {
                    self.create_doc(&title, store);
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
    fn do_delete(&mut self, store: &SqliteStore) {
        let Some((id, title)) = self
            .children_docs()
            .get(self.selected)
            .map(|d| (d.doc_id.clone(), d.title.clone()))
        else {
            return;
        };
        if let Err(e) = store.delete_document(&id) {
            eprintln!("delete document failed: {e}");
        }
        self.refresh(store);
        if self.open_doc.as_deref() == Some(id.as_str()) {
            self.open_doc = None;
            self.blocks.clear();
        }
        if self.selected >= self.children_docs().len() && self.selected > 0 {
            self.selected -= 1;
        }
        self.status = format!("已删除 [{}]", title);
    }

    fn create_doc(&mut self, title: &str, store: &SqliteStore) {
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
        if let Err(e) = store.create_document(&doc) {
            eprintln!("create document failed: {e}");
            return;
        }
        self.refresh(store);
        self.open_doc = Some(doc_id);
        self.blocks.clear();
        self.block_scroll = 0;
        self.edit_text = String::new();
        self.edit_line = 0;
        self.edit_col = 0;
        self.status.clear();
        self.mode = DocsMode::Edit;
    }

    /// 重新加载文档列表（进入文档视图 / 新建删除后刷新）
    pub fn refresh(&mut self, store: &SqliteStore) {
        if let Ok(docs) = store.list_all_documents() {
            self.docs = docs;
        }
    }

    // ─── 编辑态：Markdown 文本编辑（所见即 markdown 语法）──

    fn handle_edit(&mut self, key: KeyEvent, store: &SqliteStore) -> DocsAction {
        match key.code {
            KeyCode::Tab => {
                self.save_edit(store);
                return DocsAction::ExitView;
            }
            // Esc：保存（解析 Markdown → 块）并回浏览态
            KeyCode::Esc => {
                self.save_edit(store);
                return DocsAction::None;
            }
            KeyCode::Up | KeyCode::Char('k') => self.move_line(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_line(1),
            KeyCode::Left | KeyCode::Char('h') => self.move_col(-1),
            KeyCode::Right | KeyCode::Char('l') => self.move_col(1),
            KeyCode::Home => self.edit_col = 0,
            KeyCode::End => self.edit_col = self.current_line_len(),
            KeyCode::Enter => self.split_line(),
            KeyCode::Backspace => self.delete_backspace(),
            KeyCode::Delete => self.delete_forward(),
            KeyCode::Char(c) => self.insert_char(c),
            _ => {}
        }
        DocsAction::None
    }

    /// 保存：Markdown 文本 → 解析块 → 匹配保留 ID → 写库，回浏览态
    fn save_edit(&mut self, store: &SqliteStore) {
        let Some(doc_id) = self.open_doc.clone() else {
            self.mode = DocsMode::Browse;
            return;
        };
        use crate::tui::markdown_blocks::{markdown_to_blocks, reconcile_ids};
        let new = markdown_to_blocks(&self.edit_text);
        let old = self.blocks.clone();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
            .to_string();
        let reconciled = reconcile_ids(&old, &new, &doc_id, "user:cli", &now);
        // 原子替换：单事务删旧块 + 写新块 + 一次索引重建（失败自动回滚，不丢块）
        if let Err(e) = store.replace_doc_blocks(&doc_id, &reconciled) {
            eprintln!("save_edit: {e}");
        }
        self.blocks = store.list_blocks(&doc_id).unwrap_or_default();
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
        self.edit_text
            .lines()
            .nth(self.edit_line)
            .unwrap_or("")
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
        if c == '\n' {
            self.edit_line += 1;
            self.edit_col = 0;
            self.clamp_scroll_to_cursor();
        } else {
            self.edit_col += 1;
        }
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
        let prev_ch = self.edit_text[..pos].chars().last().map(|c| c.len_utf8()).unwrap_or(1);
        self.edit_text.remove(pos - prev_ch);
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
        let ch = self.edit_text[pos..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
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

    /// 当前目录的子文档可视行（/ls 列表用，一层无缩进）
    pub fn children_rows(&self) -> Vec<(String, String, usize)> {
        self.children_docs()
            .iter()
            .map(|d| (d.doc_id.clone(), d.title.clone(), 0))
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

    /// 全文档树可视行（保留，供其他用途）
    pub fn doc_rows(&self) -> Vec<(String, String, usize)> {
        // 按 parent_doc_id 递归成树，缩进
        let by_parent: HashMap<Option<&str>, Vec<&Document>> = {
            let mut m: HashMap<Option<&str>, Vec<&Document>> = HashMap::new();
            for d in &self.docs {
                m.entry(d.parent_doc_id.as_deref()).or_default().push(d);
            }
            m
        };
        let mut rows = Vec::new();
        fn walk<'a>(
            parent: Option<&str>,
            depth: usize,
            by_parent: &HashMap<Option<&str>, Vec<&'a Document>>,
            rows: &mut Vec<(String, String, usize)>,
        ) {
            if let Some(children) = by_parent.get(&parent) {
                for d in children {
                    rows.push((d.doc_id.clone(), d.title.clone(), depth));
                    walk(Some(&d.doc_id), depth + 1, by_parent, rows);
                }
            }
        }
        walk(None, 0, &by_parent, &mut rows);
        rows
    }

    /// 块可视行：(block_id, depth)。
    ///
    /// 平铺语义：块按 `sort` 线性顺序（`self.blocks` 已按 sort 加载）。
    /// depth = 列表缩进（`indent`）；标题/普通块 depth 0（标题用 level 样式区分）。
    /// 树关系由派生索引表达，TUI 显示直接用线性流 + 缩进，无需递归。
    pub fn block_rows(&self) -> Vec<(String, usize)> {
        self.blocks
            .iter()
            .map(|b| (b.block_id.clone(), b.indent as usize))
            .collect()
    }

    /// 打开当前选中文档（Enter），加载块并进入编辑态
    fn open_selected_doc(&mut self, store: &SqliteStore) {
        let rows = self.children_rows();
        if let Some((doc_id, _, _)) = rows.get(self.selected) {
            let doc_id = doc_id.clone();
            self.blocks = store.list_blocks(&doc_id).unwrap_or_default();
            self.open_doc = Some(doc_id);
            self.block_scroll = 0;
            // 打开 → 序列化为 Markdown 文本缓冲（所见即 markdown）
            self.edit_text = crate::tui::markdown_blocks::blocks_to_markdown(&self.blocks);
            self.edit_line = 0;
            self.edit_col = 0;
            self.status.clear();
            self.mode = DocsMode::Edit;
        }
    }
}

// ─── 单元测试：平铺逻辑 + 光标编辑 ──────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;
    use wem_core::knowledge::model::BlockType;
    use wem_core::repo::init_memory_db;

    fn doc(id: &str) -> Document {
        Document {
            doc_id: id.to_string(),
            title: id.to_string(),
            icon: None,
            file_ids: Vec::new(),
            tags: Vec::new(),
            parent_doc_id: None,
            created: "0".into(),
            modified: "0".into(),
            author: "test".into(),
            permission: None,
        }
    }

    fn block(id: &str, bt: BlockType, indent: u32, content: &str) -> Block {
        Block {
            block_id: id.to_string(),
            block_type: bt,
            properties: Default::default(),
            content: Some(content.to_string()),
            ref_id: None,
            indent,
            doc_id: "d1".into(),
            created: "0".into(),
            modified: "0".into(),
            author: "test".into(),
        }
    }

    fn store() -> SqliteStore {
        SqliteStore::new(init_memory_db())
    }

    #[test]
    fn block_rows_linear_with_indent() {
        let mut st = DocsState::new(vec![doc("d1")]);
        st.blocks = vec![
            block("h1", BlockType::Heading, 0, "标题"),
            block("l1", BlockType::ListItem, 0, "项一"),
            block("l2", BlockType::ListItem, 1, "子项"),
            block("p1", BlockType::Paragraph, 0, "段落"),
        ];
        let rows = st.block_rows();
        assert_eq!(
            rows,
            vec![
                ("h1".to_string(), 0),
                ("l1".to_string(), 0),
                ("l2".to_string(), 1),
                ("p1".to_string(), 0),
            ]
        );
    }


    #[test]
    fn create_document_via_n_key() {
        let s = store();
        let mut st = DocsState::new(vec![]);
        // 浏览态按 n → 标题输入态，输入标题 → Enter 创建并进入编辑
        st.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE), &s);
        assert!(st.new_title_active, "按 n 应进入标题输入态");
        for c in "测试文档".chars() {
            st.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), &s);
        }
        assert_eq!(st.new_title, "测试文档");
        st.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &s);

        let docs = s.list_all_documents().unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].title, "测试文档");
        // 创建后自动打开并进入编辑态
        assert_eq!(st.open_doc.as_deref(), Some(docs[0].doc_id.as_str()));
        assert_eq!(st.mode, DocsMode::Edit);
        assert!(!st.new_title_active);
    }

    #[test]
    fn esc_cancels_title_input() {
        let s = store();
        let mut st = DocsState::new(vec![]);
        st.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE), &s);
        st.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE), &s);
        st.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &s);
        assert!(!st.new_title_active, "Esc 应取消标题输入");
        assert!(s.list_all_documents().unwrap().is_empty());
    }

    #[test]
    fn esc_from_browse_exits_view() {
        let s = store();
        let mut st = DocsState::new(vec![]);
        let action = st.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &s);
        assert_eq!(action, DocsAction::ExitView);
    }

    #[test]
    fn cursor_move_scrolls_viewport_to_keep_visible() {
        let mut st = DocsState::new(vec![]);
        st.edit_view_h = 10; // 模拟视口 10 行（上下各留 2 行边距）
        st.edit_text = (0..40).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        st.edit_line = 0;
        st.edit_col = 0;

        // 光标下移 15 行：视口应跟随，光标保持在视口内
        st.move_line(15);
        assert_eq!(st.edit_line, 15);
        let vis = st.edit_line as isize - st.block_scroll as isize;
        assert!((2..=7).contains(&vis), "光标应保持在边距内: vis={vis} scroll={}", st.block_scroll);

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

    #[test]
    fn save_edit_parses_markdown_to_blocks() {
        let s = store();
        let mut d = doc("d1");
        d.doc_id = "d1".into();
        s.create_document(&d).unwrap();

        let mut st = DocsState::new(vec![d]);
        st.open_doc = Some("d1".into());
        st.mode = DocsMode::Edit;
        st.edit_text = "# 标题\n段落\n- 列表\n".into();
        st.save_edit(&s);

        let blocks = s.list_blocks("d1").unwrap();
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].block_type, BlockType::Heading);
        assert_eq!(blocks[0].properties.get("level").and_then(|v| v.as_u64()), Some(1));
        assert_eq!(blocks[1].block_type, BlockType::Paragraph);
        assert_eq!(blocks[2].block_type, BlockType::ListItem);
        assert_eq!(st.mode, DocsMode::Browse);
    }

    #[test]
    fn esc_from_edit_returns_to_browse() {
        let s = store();
        let mut st = DocsState::new(vec![]);
        st.mode = DocsMode::Edit;
        st.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &s);
        assert_eq!(st.mode, DocsMode::Browse);
    }

    #[test]
    fn browse_enter_opens_doc() {
        let s = store();
        // 建一个文档
        let mut d = doc("d1");
        d.doc_id = "d1".into();
        d.title = "我的笔记".into();
        s.create_document(&d).unwrap();

        let mut st = DocsState::new(vec![d]);
        // 浏览态：Enter 打开列表第一项
        st.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &s);
        assert_eq!(st.open_doc.as_deref(), Some("d1"), "应打开文档");
        assert_eq!(st.mode, DocsMode::Edit, "打开后应进入编辑态");
    }

    #[test]
    fn delete_requires_confirm() {
        let s = store();
        let mut d = doc("d1");
        d.doc_id = "d1".into();
        d.title = "要删的".into();
        s.create_document(&d).unwrap();

        let mut st = DocsState::new(vec![d]);
        // d → 进入确认态（未删除）
        st.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE), &s);
        assert!(st.confirm_delete, "按 d 应进入确认态");
        assert!(st.status.contains("确认"), "确认态应有提示");
        assert_eq!(s.list_all_documents().unwrap().len(), 1);
        // 其他键 → 取消
        st.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE), &s);
        assert!(!st.confirm_delete, "其他键应取消确认");
        assert_eq!(s.list_all_documents().unwrap().len(), 1);
        // 再次 d → d 确认删除
        st.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE), &s);
        assert!(st.confirm_delete);
        st.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE), &s);
        assert!(s.list_all_documents().unwrap().is_empty(), "确认后应删除");
    }

    #[test]
    fn question_mark_shows_help() {
        let mut st = DocsState::new(vec![]);
        st.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE), &store());
        assert!(st.status.contains("Enter"), "? 应显示帮助");
    }

    #[test]
    fn keyboard_dir_navigation_tree() {
        let s = store();
        // 建 根 → 子 → 孙 三层
        let mut root = doc("root");
        root.title = "工作".into();
        root.parent_doc_id = None;
        let mut child = doc("child");
        child.title = "项目A".into();
        child.parent_doc_id = Some("root".into());
        let mut grand = doc("grand");
        grand.title = "笔记".into();
        grand.parent_doc_id = Some("child".into());
        s.create_document(&root).unwrap();
        s.create_document(&child).unwrap();
        s.create_document(&grand).unwrap();

        let mut st = DocsState::new(vec![root, child, grand]);

        // 根目录：列表应只显示根级文档（工作）
        assert_eq!(st.children_rows().len(), 1, "根目录应有 1 个子文档");
        assert_eq!(st.children_rows()[0].1, "工作");

        // → 进入工作 的子目录
        st.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &s);
        assert_eq!(st.cwd.as_deref(), Some("root"));
        assert_eq!(st.cwd_path(), "/工作");
        assert_eq!(st.children_rows().len(), 1);
        assert_eq!(st.children_rows()[0].1, "项目A");

        // → 进入 项目A 的子目录
        st.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &s);
        assert_eq!(st.cwd.as_deref(), Some("child"));
        assert_eq!(st.cwd_path(), "/工作/项目A");
        assert_eq!(st.children_rows().len(), 1);
        assert_eq!(st.children_rows()[0].1, "笔记");

        // g 回根
        st.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE), &s);
        assert_eq!(st.cwd, None);
        assert_eq!(st.cwd_path(), "/");

        // ← 逐级深入 → 逐级返回
        st.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &s);
        assert_eq!(st.cwd.as_deref(), Some("root"));
        st.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &s);
        assert_eq!(st.cwd.as_deref(), Some("child"));
        st.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE), &s);
        assert_eq!(st.cwd.as_deref(), Some("root"), "← 应回到父目录");
        st.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE), &s);
        assert_eq!(st.cwd, None);
        assert_eq!(st.cwd_path(), "/");
    }
}
