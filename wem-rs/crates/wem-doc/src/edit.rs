//! 改文档：一次提交一组操作，整批原子生效；每个操作带着「我看到的版本」，对不上就整批
//! 拒绝；每次提交记下逆动作，撤销按提交为单位。
//!
//! 版本两级：文档一个，块各一个。块自己的直接内容（正文、引用、属性、子块列表）变了，它
//! 的版本 +1，一次提交里每块最多前进一代；文档的版本每次成功提交 +1。撤销只往前不往后：
//! 撤掉之后被撤的块同样 +1，拿着旧版本号的人不会把退回去的内容当成他看过的那一版。
//!
//! 原子性分两层。判得出来的（版本、块在不在、占位、新 id 重不重复）在动手之前一次判完，
//! 所有过期块收进同一个错误，调用方一次就能重读齐；判不出来的只有「目标层还剩几个兄弟」
//! 这类取决于同一批里前面几个操作的，留在应用时判，真失败了按逆动作倒序退回。两条路都
//! 保证失败之后文档和调用前一模一样，不做半截。

use std::fmt::Write as _;

use crate::block::Block;
use crate::document::Document;

/// 撤销能退几步：留最近这么多次提交的逆动作。再往前的丢掉，不然一次会话的整篇历史都挂在
/// 内存里，删掉的子树也一直被攥着。
const UNDO_DEPTH: usize = 20;

// ─── 操作 ─────────────────────────────────────────────────────────

/// 一次提交里的一个操作。
///
/// 每个操作都带着它针对的那一块「我看到的版本」：改、删、移是自己，插是锚点。对不上就整
/// 批拒绝，由调用方重读之后再提交。
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// 改一块的正文。
    SetContent {
        id: String,
        content: String,
        version: u64,
    },
    /// 插一块：锚定在另一块之前、之后，或者作为它的最后一个子块。
    Insert {
        block: Block,
        at: InsertAt,
        version: u64,
    },
    /// 删一块，连它的子树。
    Remove { id: String, version: u64 },
    /// 搬一块：换父块与位置。parent 是 None 时搬到顶层。
    ///
    /// index 是这块从原处摘出来之后，在目标层的兄弟里的下标（0..=剩下几个）。先摘后放，
    /// 所以同一个父块里前后挪动也用它。
    Move {
        id: String,
        parent: Option<String>,
        index: usize,
        version: u64,
    },
}

/// 插在哪里。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InsertAt {
    Before {
        anchor: String,
    },
    After {
        anchor: String,
    },
    /// 作为这一块的最后一个子块。
    Into {
        parent: String,
    },
}

impl Op {
    /// 这个操作针对的那一块：它的版本说了算。
    fn subject(&self) -> (&str, u64) {
        match self {
            Self::SetContent { id, version, .. } => (id, *version),
            Self::Insert { at, version, .. } => (at.anchor(), *version),
            Self::Remove { id, version } => (id, *version),
            Self::Move { id, version, .. } => (id, *version),
        }
    }
}

impl InsertAt {
    /// 锚点：新块落进它的父层，或者落进它自己的子块。
    fn anchor(&self) -> &str {
        match self {
            Self::Before { anchor } | Self::After { anchor } => anchor,
            Self::Into { parent } => parent,
        }
    }
}

// ─── 结果与错误 ───────────────────────────────────────────────────

/// 一次提交的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    /// 提交后文档的版本。
    pub revision: u64,
    /// 这次提交碰过的块与它们现在的版本：改的块、插入的锚点、删除与移动两端的父块。
    /// 已经删掉的块不在里面。
    pub blocks: Vec<BlockVersion>,
}

/// 一块现在的版本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockVersion {
    pub id: String,
    pub revision: u64,
}

/// 一块的版本对不上：调用方看到的是 expected，文档里现在是 actual。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stale {
    pub id: String,
    pub expected: u64,
    pub actual: u64,
}

/// 一次提交失败。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApplyError {
    #[error("这次提交里一个操作都没有：要改就至少给一个")]
    EmptyBatch,
    #[error("文档里没有 id 为 {id} 的块：重读文档，这块可能已经被删了")]
    BlockNotFound { id: String },
    #[error("{}：重读这些块，按读到的版本重新提交", stale_text(.0))]
    Stale(Vec<Stale>),
    #[error("块 {block} 的子树被 {holder} 占着：等它 release 之后再提交，或者先改别的块")]
    Reserved { block: String, holder: String },
    #[error("块 id {id} 已经在这篇文档里：新块要用一个没人用过的 id")]
    DuplicateId { id: String },
    #[error("不能把块 {id} 搬到 {into} 底下：那是它自己或者它的子块，会让树打结")]
    IllegalMove { id: String, into: String },
    #[error(
        "块 {id} 要放到第 {index} 位，目标层摘出之后只有 {siblings} 个兄弟：下标要给 0..={siblings}，重读文档之后重新提交"
    )]
    IndexOutOfRange {
        id: String,
        index: usize,
        siblings: usize,
    },
}

fn stale_text(blocks: &[Stale]) -> String {
    let mut text = String::new();
    for (index, block) in blocks.iter().enumerate() {
        if index > 0 {
            text.push_str("；");
        }
        // 写进内存字符串不会出错
        let _ = write!(
            text,
            "块 {} 期望第 {} 代、文档里是第 {} 代",
            block.id, block.expected, block.actual
        );
    }
    text
}

// ─── 逆动作 ───────────────────────────────────────────────────────

/// 提交里的一步，和把它退回去要的东西。倒着走一遍，文档回到那一步之前的样子。
///
/// 记的是块 id 和下标，不记位置：位置会随着同一批里别的操作挪动，id 不会。
#[derive(Debug)]
pub(crate) enum Step {
    /// 改了一块的内容：退回去要原来的内容。
    Content {
        id: String,
        previous: Option<String>,
    },
    /// 插进了一块：退回去把它摘掉。
    Inserted { id: String },
    /// 摘掉了一棵子树：退回去把它放回原处。
    Removed {
        parent: Option<String>,
        index: usize,
        block: Block,
    },
    /// 搬了一块：退回去把这块搬回原处。
    Moved {
        id: String,
        parent: Option<String>,
        index: usize,
    },
}

// ─── 提交 ─────────────────────────────────────────────────────────

impl Document {
    /// 一次提交一组操作：要么整批成，要么文档一点不动。
    pub fn apply(&mut self, actor: &str, ops: Vec<Op>) -> Result<Applied, ApplyError> {
        if ops.is_empty() {
            return Err(ApplyError::EmptyBatch);
        }
        self.check(actor, &ops)?;
        let mut touched = Touched::default();
        let mut steps = Vec::new();
        for op in ops {
            if let Err(error) = self.run(op, &mut steps, &mut touched) {
                // 应用期失败：按逆动作倒序退回，再把碰过的块的版本照抄回提交前
                self.revert(steps);
                self.restore(&touched);
                return Err(error);
            }
        }
        self.bump_revision();
        let applied = self.applied(&touched);
        self.history.push_back(steps);
        if self.history.len() > UNDO_DEPTH {
            self.history.pop_front();
        }
        Ok(applied)
    }

    /// 撤掉最近一次提交：一次提交是一回意图，撤销也按整回退。没有可撤的提交时是 None。
    ///
    /// 版本只往前：撤掉之后被撤的块各 +1 代，内容和结构回到提交前。
    pub fn undo_last(&mut self) -> Option<Applied> {
        let steps = self.history.pop_back()?;
        let mut touched = Touched::default();
        for id in self.revert(steps) {
            self.touch(&id, &mut touched);
        }
        self.bump_revision();
        Some(self.applied(&touched))
    }

    /// 动手之前一次判完：版本、块在不在、占位、新 id 重不重复。版本过期一次收齐，其余按
    /// 第一个撞上的报。
    fn check(&self, actor: &str, ops: &[Op]) -> Result<(), ApplyError> {
        let mut stale = Vec::new();
        let mut inserted: Vec<&str> = Vec::new();
        for op in ops {
            let (id, version) = op.subject();
            match self.block(id) {
                Some(block) if block.revision == version => {}
                Some(block) => stale.push(Stale {
                    id: id.to_string(),
                    expected: version,
                    actual: block.revision,
                }),
                None => {
                    return Err(ApplyError::BlockNotFound { id: id.to_string() });
                }
            }
            match op {
                Op::SetContent { .. } => self.no_hold(id, actor)?,
                Op::Insert { block, .. } => {
                    self.no_hold(id, actor)?;
                    if self.block(&block.id).is_some() || inserted.contains(&block.id.as_str()) {
                        return Err(ApplyError::DuplicateId {
                            id: block.id.clone(),
                        });
                    }
                    inserted.push(block.id.as_str());
                }
                Op::Remove { .. } => {
                    self.no_hold(id, actor)?;
                    self.no_hold_inside(id, actor)?;
                }
                Op::Move { parent, .. } => {
                    self.no_hold(id, actor)?;
                    self.no_hold_inside(id, actor)?;
                    if let Some(parent) = parent {
                        self.no_hold(parent, actor)?;
                    }
                }
            }
        }
        if stale.is_empty() {
            Ok(())
        } else {
            Err(ApplyError::Stale(stale))
        }
    }

    /// 应用一个操作，把退回它要的东西记进 steps。
    fn run(
        &mut self,
        op: Op,
        steps: &mut Vec<Step>,
        touched: &mut Touched,
    ) -> Result<(), ApplyError> {
        match op {
            Op::SetContent { id, content, .. } => {
                let path = self.path_of(&id)?;
                let previous = self.write_content(&path, Some(content));
                steps.push(Step::Content {
                    id: id.clone(),
                    previous,
                });
                self.touch(&id, touched);
            }
            Op::Insert { block, at, .. } => {
                let (parent_path, index) = self.insertion(at)?;
                let mut added = block;
                // 新块从第 0 代算起：它从别处带来的版本不算数
                added.revision = 0;
                let id = added.id.clone();
                self.attach(&parent_path, index, added);
                steps.push(Step::Inserted { id });
                if let Some(parent) = self.id_at(&parent_path).map(str::to_string) {
                    self.touch(&parent, touched);
                }
            }
            Op::Remove { id, .. } => {
                let path = self.path_of(&id)?;
                let (parent_path, index) = split(&path);
                let parent = self.id_at(parent_path).map(str::to_string);
                let block = self.detach(parent_path, index);
                steps.push(Step::Removed {
                    parent: parent.clone(),
                    index,
                    block,
                });
                if let Some(parent) = parent {
                    self.touch(&parent, touched);
                }
            }
            Op::Move {
                id, parent, index, ..
            } => {
                let path = self.path_of(&id)?;
                let (from_path, from_index) = split(&path);
                let from = self.id_at(from_path).map(str::to_string);
                self.relocate(&id, parent.as_deref(), index)?;
                steps.push(Step::Moved {
                    id: id.clone(),
                    parent: from.clone(),
                    index: from_index,
                });
                if let Some(from) = from {
                    self.touch(&from, touched);
                }
                if let Some(to) = parent {
                    self.touch(&to, touched);
                }
            }
        }
        Ok(())
    }

    /// 插入点：锚定在块上时落到它的父层，Into 落到它自己的子块末尾。
    fn insertion(&self, at: InsertAt) -> Result<(Vec<usize>, usize), ApplyError> {
        Ok(match at {
            InsertAt::Before { anchor } => {
                let path = self.path_of(&anchor)?;
                let (parent, index) = split(&path);
                (parent.to_vec(), index)
            }
            InsertAt::After { anchor } => {
                let path = self.path_of(&anchor)?;
                let (parent, index) = split(&path);
                (parent.to_vec(), index + 1)
            }
            InsertAt::Into { parent } => {
                let path = self.path_of(&parent)?;
                let end = self.children(&path).map_or(0, <[Block]>::len);
                (path, end)
            }
        })
    }

    /// 把一块搬到 to_parent 下的第 index 位。查环与下标越界都在摘出之前判完，判不过时文档
    /// 一步没动。
    fn relocate(
        &mut self,
        id: &str,
        to_parent: Option<&str>,
        index: usize,
    ) -> Result<(), ApplyError> {
        let own = self.path_of(id)?;
        if let Some(parent) = to_parent {
            let destination = self.path_of(parent)?;
            // 先查环再摘出：目标在自己的子树里时，摘出会把目标一起带走
            if destination.starts_with(&own) {
                return Err(ApplyError::IllegalMove {
                    id: id.to_string(),
                    into: parent.to_string(),
                });
            }
        }
        let (from_parent, from_index) = split(&own);
        let block = self.detach(from_parent, from_index);
        // 摘出之后父块的路径可能挪了位，按 id 现取
        let parent_path = match to_parent {
            None => Vec::new(),
            Some(parent) => match self.path(parent) {
                Some(path) => path,
                None => {
                    self.attach(from_parent, from_index, block);
                    return Err(ApplyError::BlockNotFound {
                        id: parent.to_string(),
                    });
                }
            },
        };
        let siblings = self.children(&parent_path).map_or(0, <[Block]>::len);
        if index > siblings {
            self.attach(from_parent, from_index, block);
            return Err(ApplyError::IndexOutOfRange {
                id: id.to_string(),
                index,
                siblings,
            });
        }
        self.attach(&parent_path, index, block);
        Ok(())
    }

    /// 把一次提交的逆动作倒着走一遍，文档回到那次提交之前。返回退的过程中碰过的块。
    fn revert(&mut self, steps: Vec<Step>) -> Vec<String> {
        let mut touched = Vec::new();
        for step in steps.into_iter().rev() {
            match step {
                Step::Content { id, previous } => {
                    if let Some(path) = self.path(&id) {
                        let _ = self.write_content(&path, previous);
                        touched.push(id);
                    }
                }
                Step::Inserted { id } => {
                    if let Some(path) = self.path(&id) {
                        let (parent_path, index) = split(&path);
                        let parent = self.id_at(parent_path).map(str::to_string);
                        self.detach(parent_path, index);
                        touched.extend(parent);
                    }
                }
                Step::Removed {
                    parent,
                    index,
                    block,
                } => {
                    let path = self.parent_path(&parent);
                    self.attach(&path, index, block);
                    touched.extend(self.id_at(&path).map(str::to_string));
                }
                Step::Moved { id, parent, index } => {
                    let from = self.parent_of(&id);
                    self.relocate(&id, parent.as_deref(), index)
                        .expect("逆动作记的是从这份文档上取下来的位置，搬得回去");
                    touched.push(id);
                    touched.extend(from);
                    touched.extend(parent);
                }
            }
        }
        touched
    }

    /// 碰一块：第一次碰到时版本 +1，一次提交里每块最多前进一代。
    fn touch(&mut self, id: &str, touched: &mut Touched) {
        let Some(path) = self.path(id) else {
            return;
        };
        // 位置表里的位置一定在树上
        let block = self.block_mut(&path).expect("位置表里的位置一定在树上");
        if touched.first_sight(id, block.revision) {
            block.revision += 1;
        }
    }

    /// 退回时照抄提交前的版本：被拒的提交不该让任何块的版本动过。
    fn restore(&mut self, touched: &Touched) {
        for (id, revision) in &touched.previous {
            if let Some(path) = self.path(id) {
                // 位置表里的位置一定在树上
                self.block_mut(&path)
                    .expect("位置表里的位置一定在树上")
                    .revision = *revision;
            }
        }
    }

    /// 这次提交碰过的块与它们现在的版本。已经不在文档里的块不在里面。
    fn applied(&self, touched: &Touched) -> Applied {
        Applied {
            revision: self.revision(),
            blocks: touched
                .order
                .iter()
                .filter_map(|id| {
                    self.block(id).map(|block| BlockVersion {
                        id: id.clone(),
                        revision: block.revision,
                    })
                })
                .collect(),
        }
    }

    /// 这一块不在别人的占位里：它本身、或者它的某个祖先被占都算。
    fn no_hold(&self, id: &str, actor: &str) -> Result<(), ApplyError> {
        match self.holder_of(id, actor) {
            Some(holder) => Err(ApplyError::Reserved {
                block: id.to_string(),
                holder: holder.to_string(),
            }),
            None => Ok(()),
        }
    }

    /// 这一块的子树里没有别人的占位根。
    fn no_hold_inside(&self, id: &str, actor: &str) -> Result<(), ApplyError> {
        match self.holder_inside(id, actor) {
            Some(holder) => Err(ApplyError::Reserved {
                block: id.to_string(),
                holder: holder.to_string(),
            }),
            None => Ok(()),
        }
    }

    /// 块的位置。写在 apply 里的版本把找不到翻译成错误，这里只给 Option。
    fn path(&self, id: &str) -> Option<Vec<usize>> {
        self.position(id).map(<[usize]>::to_vec)
    }

    fn path_of(&self, id: &str) -> Result<Vec<usize>, ApplyError> {
        self.path(id)
            .ok_or_else(|| ApplyError::BlockNotFound { id: id.to_string() })
    }

    /// 日志里记的父块在这一刻的位置：None 是顶层。
    fn parent_path(&self, parent: &Option<String>) -> Vec<usize> {
        match parent {
            None => Vec::new(),
            // 逆动作倒着走，走回来时父块一定还在原来的地方
            Some(parent) => self.path(parent).expect("逆动作记的父块一定还在文档里"),
        }
    }

    /// 一块的父块的 id，顶层是 None。
    fn parent_of(&self, id: &str) -> Option<String> {
        let path = self.path(id)?;
        self.id_at(split(&path).0).map(str::to_string)
    }
}

/// 位置分成「父块的位置」和「在兄弟里的下标」。
fn split(path: &[usize]) -> (&[usize], usize) {
    let (index, parent) = path.split_last().expect("位置表里的位置不会是空的");
    (parent, *index)
}

// ─── 这次提交碰过的块 ─────────────────────────────────────────────

/// 一次提交碰过的块：第一次碰到的顺序，和它当时的版本。
#[derive(Default)]
struct Touched {
    /// 碰过的块，按碰到的顺序；提交后的版本与它一一对应。
    order: Vec<String>,
    /// 每块在提交前的版本，退回时照抄回去。
    previous: Vec<(String, u64)>,
}

impl Touched {
    /// 第一次碰到这一块：记下它当时的版本，返回该不该 +1。
    fn first_sight(&mut self, id: &str, revision: u64) -> bool {
        if self.previous.iter().any(|(seen, _)| seen == id) {
            return false;
        }
        self.order.push(id.to_string());
        self.previous.push((id.to_string(), revision));
        true
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use crate::tests::{NESTED, body_with_paragraphs, body_with_sections, document, paragraph};

    use super::*;

    #[test]
    fn a_commit_applies_every_operation_it_carries() {
        let mut document = document(NESTED);
        let applied = document
            .apply(
                "ai-1",
                vec![
                    Op::SetContent {
                        id: "p0".to_string(),
                        content: "新的开头".to_string(),
                        version: 0,
                    },
                    Op::Insert {
                        block: paragraph("n1", "插在二后面"),
                        at: InsertAt::After {
                            anchor: "i2".to_string(),
                        },
                        version: 0,
                    },
                    Op::Move {
                        id: "p3".to_string(),
                        parent: Some("l1".to_string()),
                        index: 0,
                        version: 0,
                    },
                    Op::Remove {
                        id: "i1".to_string(),
                        version: 0,
                    },
                ],
            )
            .expect("四块都在，版本是刚读到的");

        let ids: Vec<&str> = document.iter().map(|block| block.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["p0", "l1", "p3", "i2", "p2", "n1"],
            "改、插、搬、删按同一个意图落地"
        );
        assert_eq!(
            document.position("n1"),
            Some([1, 2].as_slice()),
            "插在锚点之后"
        );
        assert_eq!(
            document.position("p2"),
            Some([1, 1, 0].as_slice()),
            "更深的一层跟着父块一起挪了位置"
        );
        assert_eq!(
            document
                .block("p0")
                .and_then(|block| block.content.as_deref()),
            Some("新的开头")
        );
        assert_eq!(
            applied,
            Applied {
                revision: 1,
                blocks: vec![
                    BlockVersion {
                        id: "p0".to_string(),
                        revision: 1
                    },
                    BlockVersion {
                        id: "l1".to_string(),
                        revision: 1
                    },
                ],
            },
            "碰过的块各前进一代，按碰到的顺序列出"
        );
    }

    #[test]
    fn a_commit_that_fails_halfway_leaves_the_document_untouched() {
        let mut document = document(NESTED);
        let before = document.to_bytes().expect("写到内存不会失败");
        let refused = document.apply(
            "ai-1",
            vec![
                Op::SetContent {
                    id: "p0".to_string(),
                    content: "改了".to_string(),
                    version: 0,
                },
                Op::Insert {
                    block: paragraph("n1", "新段"),
                    at: InsertAt::Into {
                        parent: "l1".to_string(),
                    },
                    version: 0,
                },
                Op::Move {
                    id: "p2".to_string(),
                    parent: None,
                    index: 9,
                    version: 0,
                },
            ],
        );
        assert_eq!(
            refused,
            Err(ApplyError::IndexOutOfRange {
                id: "p2".to_string(),
                index: 9,
                siblings: 3,
            }),
            "前两个操作已经落地，第三个越界：整批要退回"
        );
        assert_eq!(
            document.to_bytes().expect("写到内存不会失败"),
            before,
            "退回之后内容、结构、顺序都要和提交前一模一样"
        );
        let revisions: Vec<u64> = ["p0", "l1", "i1", "i2", "p2", "p3"]
            .iter()
            .map(|id| document.block(id).expect("块还在文档里").revision)
            .collect();
        assert_eq!(revisions, vec![0; 6], "被拒的提交不该让任何块的版本动过");
        assert_eq!(document.revision(), 0, "被拒的提交不算一次提交");
        assert!(document.undo_last().is_none(), "被拒的提交不进撤销记录");
    }

    #[test]
    fn a_commit_with_any_stale_block_is_refused_and_lists_every_stale_block() {
        let mut document = document(NESTED);
        document
            .apply(
                "ai-1",
                vec![Op::SetContent {
                    id: "p0".to_string(),
                    content: "改过".to_string(),
                    version: 0,
                }],
            )
            .expect("版本是刚读到的");
        let refused = document.apply(
            "ai-2",
            vec![
                Op::SetContent {
                    id: "p0".to_string(),
                    content: "又改".to_string(),
                    version: 0,
                },
                Op::SetContent {
                    id: "p3".to_string(),
                    content: "也改".to_string(),
                    version: 7,
                },
            ],
        );
        assert_eq!(
            refused,
            Err(ApplyError::Stale(vec![
                Stale {
                    id: "p0".to_string(),
                    expected: 0,
                    actual: 1
                },
                Stale {
                    id: "p3".to_string(),
                    expected: 7,
                    actual: 0
                },
            ])),
            "过期的块一次列全，调用方只重读一趟"
        );
        assert_eq!(
            document
                .block("p0")
                .and_then(|block| block.content.as_deref()),
            Some("改过"),
            "被拒的提交一块都不改"
        );
    }

    #[test]
    fn every_block_a_commit_touches_moves_one_generation_forward_only_once() {
        let mut document = document(NESTED);
        let applied = document
            .apply(
                "ai-1",
                vec![
                    Op::SetContent {
                        id: "p2".to_string(),
                        content: "改一".to_string(),
                        version: 0,
                    },
                    Op::SetContent {
                        id: "p2".to_string(),
                        content: "改二".to_string(),
                        version: 0,
                    },
                ],
            )
            .expect("同一批里同一块出现两次也行，版本按提交前的算");
        assert_eq!(
            applied,
            Applied {
                revision: 1,
                blocks: vec![BlockVersion {
                    id: "p2".to_string(),
                    revision: 1
                }],
            },
            "同一次提交里碰两次也只前进一代"
        );
        assert_eq!(document.revision(), 1);
        assert_eq!(
            document
                .block("p2")
                .and_then(|block| block.content.as_deref()),
            Some("改二")
        );
        let untouched: Vec<u64> = ["p0", "l1", "i1", "i2", "p3"]
            .iter()
            .map(|id| document.block(id).expect("块在文档里").revision)
            .collect();
        assert_eq!(untouched, vec![0; 5], "没被碰的块版本不该动");
    }

    #[test]
    fn a_commit_needs_at_least_one_operation() {
        let mut document = document(NESTED);
        assert_eq!(
            document.apply("ai", Vec::new()),
            Err(ApplyError::EmptyBatch)
        );
        assert_eq!(document.revision(), 0);
        assert!(document.undo_last().is_none());
    }

    #[test]
    fn a_block_that_is_not_there_is_refused() {
        let mut document = document(NESTED);
        let refused = document.apply(
            "ai",
            vec![Op::SetContent {
                id: "nope".to_string(),
                content: "改".to_string(),
                version: 0,
            }],
        );
        assert_eq!(
            refused,
            Err(ApplyError::BlockNotFound {
                id: "nope".to_string()
            }),
            "找不到的块要拒绝，不能猜"
        );
        assert_eq!(document.revision(), 0);
    }

    #[test]
    fn a_block_cannot_be_moved_into_its_own_subtree() {
        let mut document = document(NESTED);
        let before = document.to_bytes().expect("写到内存不会失败");
        for (id, into) in [("i2", "p2"), ("i2", "i2")] {
            let refused = document.apply(
                "ai",
                vec![Op::Move {
                    id: id.to_string(),
                    parent: Some(into.to_string()),
                    index: 0,
                    version: 0,
                }],
            );
            assert_eq!(
                refused,
                Err(ApplyError::IllegalMove {
                    id: id.to_string(),
                    into: into.to_string()
                }),
                "{id} 搬到自己或自己的子块底下会让树打结"
            );
        }
        assert_eq!(document.to_bytes().expect("写到内存不会失败"), before);
    }

    #[test]
    fn inserting_a_block_with_an_id_that_is_taken_is_refused() {
        let mut document = document(NESTED);
        let refused = document.apply(
            "ai",
            vec![
                Op::Insert {
                    block: paragraph("n1", "新段"),
                    at: InsertAt::After {
                        anchor: "p0".to_string(),
                    },
                    version: 0,
                },
                Op::Insert {
                    block: paragraph("n1", "又一个"),
                    at: InsertAt::Into {
                        parent: "l1".to_string(),
                    },
                    version: 0,
                },
            ],
        );
        assert_eq!(
            refused,
            Err(ApplyError::DuplicateId {
                id: "n1".to_string()
            }),
            "同一批里两个新块撞 id 也要拒绝"
        );
        assert!(document.block("n1").is_none());
        assert_eq!(document.revision(), 0);
    }

    /// 五个 AI 各改自己那一章的提交：谁先谁后都一样。
    #[test]
    fn commits_to_different_sections_land_the_same_whatever_the_order() {
        let changes = || {
            vec![
                vec![Op::SetContent {
                    id: "a0".to_string(),
                    content: "改过 0".to_string(),
                    version: 0,
                }],
                vec![Op::Insert {
                    block: paragraph("n1", "插在 1 甲之后"),
                    at: InsertAt::After {
                        anchor: "a1".to_string(),
                    },
                    version: 0,
                }],
                vec![Op::Remove {
                    id: "b2".to_string(),
                    version: 0,
                }],
                vec![Op::Move {
                    id: "a3".to_string(),
                    parent: Some("s5".to_string()),
                    index: 1,
                    version: 0,
                }],
                vec![
                    Op::SetContent {
                        id: "b4".to_string(),
                        content: "改过 4".to_string(),
                        version: 0,
                    },
                    Op::Insert {
                        block: paragraph("n4", "4 乙之后"),
                        at: InsertAt::After {
                            anchor: "b4".to_string(),
                        },
                        version: 0,
                    },
                ],
            ]
        };
        let mut first: Option<Document> = None;
        for seed in 0..20 {
            let mut document = document(&body_with_sections(6));
            for change in shuffled(&changes(), seed) {
                document
                    .apply("ai", change)
                    .expect("每章只有一个 AI 碰，按什么顺序都该成");
            }
            match &first {
                None => first = Some(document),
                Some(expected) => assert_eq!(
                    &document, expected,
                    "第 {seed} 次洗牌的结果和第一次不一样：不相交的提交没有交换律"
                ),
            }
        }
    }

    #[test]
    fn two_commits_to_the_same_block_cannot_both_land() {
        let jia = vec![Op::SetContent {
            id: "a0".to_string(),
            content: "甲写的".to_string(),
            version: 0,
        }];
        let yi = vec![Op::SetContent {
            id: "a0".to_string(),
            content: "乙写的".to_string(),
            version: 0,
        }];

        let mut first = document(&body_with_sections(2));
        first.apply("ai-1", jia.clone()).expect("没人占，先到先得");
        assert_eq!(
            first.apply("ai-2", yi.clone()),
            Err(ApplyError::Stale(vec![Stale {
                id: "a0".to_string(),
                expected: 0,
                actual: 1
            }])),
            "后到的拿着旧版本号，整批拒绝"
        );
        assert_eq!(
            first.block("a0").and_then(|block| block.content.as_deref()),
            Some("甲写的")
        );

        let mut second = document(&body_with_sections(2));
        second.apply("ai-2", yi).expect("没人占，先到先得");
        assert!(second.apply("ai-1", jia).is_err(), "反过来也一样");
        assert_eq!(
            second
                .block("a0")
                .and_then(|block| block.content.as_deref()),
            Some("乙写的"),
            "先到的落地，后到的重读再来"
        );
    }

    #[test]
    fn undo_takes_back_a_whole_commit_not_one_block() {
        let mut document = document(NESTED);
        let before = document.to_bytes().expect("写到内存不会失败");
        document
            .apply(
                "ai",
                vec![
                    Op::SetContent {
                        id: "p0".to_string(),
                        content: "改了开头".to_string(),
                        version: 0,
                    },
                    Op::Insert {
                        block: paragraph("n1", "新段"),
                        at: InsertAt::Into {
                            parent: "l1".to_string(),
                        },
                        version: 0,
                    },
                    Op::Remove {
                        id: "i1".to_string(),
                        version: 0,
                    },
                    Op::Move {
                        id: "p3".to_string(),
                        parent: Some("l1".to_string()),
                        index: 0,
                        version: 0,
                    },
                ],
            )
            .expect("四块都在，版本是刚读到的");
        let undone = document.undo_last().expect("刚提交过，撤得动");
        assert_eq!(
            document.to_bytes().expect("写到内存不会失败"),
            before,
            "一次提交是一回意图，撤也是整回"
        );
        assert_eq!(undone.revision, document.revision());
        assert_eq!(document.revision(), 2, "提交一次、撤一次，各前进一代");
        assert!(document.undo_last().is_none(), "只提交过这一回");
    }

    #[test]
    fn undo_reaches_back_twenty_commits_and_no_further() {
        let mut document = document(NESTED);
        for step in 0..25u64 {
            document
                .apply(
                    "ai",
                    vec![Op::SetContent {
                        id: "p0".to_string(),
                        content: format!("第 {step} 稿"),
                        version: step,
                    }],
                )
                .expect("版本是刚读到的");
        }
        let mut undone = 0;
        while document.undo_last().is_some() {
            undone += 1;
        }
        assert_eq!(undone, 20, "只留最近二十次提交的逆动作");
        assert_eq!(
            document
                .block("p0")
                .and_then(|block| block.content.as_deref()),
            Some("第 4 稿"),
            "第二十次撤销退到第五次提交之后的那一刻"
        );
    }

    /// 改一块的开销不随文档块数增长：100 块与 10000 块的文档改同一位置，取最快的一次比。
    /// 噪声只会让某一次变慢，最小值才是单次开销的估计。块数差 100 倍，真做整篇的活也会
    /// 差 100 倍，这里留 10 倍给缓存和内存布局的差别。
    #[test]
    fn a_commit_that_changes_one_block_costs_the_same_in_a_small_and_a_huge_document() {
        let mut small = document(&body_with_paragraphs(100));
        let mut huge = document(&body_with_paragraphs(10_000));
        let small = fastest_commit(&mut small, "b50");
        let huge = fastest_commit(&mut huge, "b50");
        assert!(
            huge <= small * 10,
            "100 块改一块用了 {small:?}，10000 块用了 {huge:?}——常数时间的提交不该差这么多"
        );
    }

    /// 反复提交同一块的改动，取最快的一次。
    fn fastest_commit(document: &mut Document, id: &str) -> Duration {
        let mut fastest = Duration::MAX;
        for _ in 0..500 {
            let version = document.block(id).expect("块在文档里").revision;
            let ops = vec![Op::SetContent {
                id: id.to_string(),
                content: "改过".to_string(),
                version,
            }];
            let started = Instant::now();
            document
                .apply("测试", ops)
                .expect("版本是刚读到的，提交一定成");
            fastest = fastest.min(started.elapsed());
        }
        fastest
    }

    /// 定死种子的洗牌：测试不依赖随机库，同一个种子每次跑的顺序一样。
    fn shuffled<T: Clone>(items: &[T], seed: u64) -> Vec<T> {
        let mut shuffled = items.to_vec();
        let mut state = seed.wrapping_add(1);
        for index in (1..shuffled.len()).rev() {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let pick = ((state >> 33) as usize) % (index + 1);
            shuffled.swap(index, pick);
        }
        shuffled
    }
}
