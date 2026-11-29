//! 子树占位：动手之前先声明要改哪几块，别人对同一子树的提交直接被拒，不必反复撞车。
//!
//! 占位只在这一次打开的内存里，随文档一起消失，不写进文件。占住的人自己的提交照常放行——
//! 占位是「这一块我在改」，不是「这一块冻结」。

use crate::document::Document;

/// 占住的一组块：这几块连同各自的子树。
///
/// 字段私有：只能由 Document::reserve 发出来，撤销时按它的内容找回去。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reservation {
    holder: String,
    blocks: Vec<String>,
}

impl Reservation {
    /// 占着这几块的是谁。
    pub fn holder(&self) -> &str {
        &self.holder
    }

    /// 占住的根块。
    pub fn blocks(&self) -> &[String] {
        &self.blocks
    }
}

/// 占位失败。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReserveError {
    #[error("文档里没有 id 为 {id} 的块：占位之前先看这块还在不在")]
    BlockNotFound { id: String },
    #[error("块 {block} 的子树被 {holder} 占着：等它 release 之后再占，或者先改别的块")]
    Held { block: String, holder: String },
}

impl Document {
    /// 占住这些块及其子树。别人（actor 之外的）对这些子树的提交会被拒绝。
    ///
    /// 调用方负责 release；没 release 的占位随文档一起消失。同一个 actor 重复占同一块是
    /// 允许的，release 撤掉的是与它完全相同的那一次。
    pub fn reserve(&mut self, actor: &str, blocks: &[&str]) -> Result<Reservation, ReserveError> {
        for id in blocks {
            if self.block(id).is_none() {
                return Err(ReserveError::BlockNotFound { id: id.to_string() });
            }
            // 别人已经占住的子树里、或者别人的占位根落在自己要占的子树里，都算撞车
            let holder = self
                .holder_of(id, actor)
                .or_else(|| self.holder_inside(id, actor));
            if let Some(holder) = holder {
                return Err(ReserveError::Held {
                    block: id.to_string(),
                    holder: holder.to_string(),
                });
            }
        }
        let reservation = Reservation {
            holder: actor.to_string(),
            blocks: blocks.iter().map(|id| id.to_string()).collect(),
        };
        self.holds.push(reservation.clone());
        Ok(reservation)
    }

    /// 撤掉占位。撤过的再撤一次什么也不做。
    pub fn release(&mut self, reservation: Reservation) {
        if let Some(index) = self.holds.iter().position(|hold| *hold == reservation) {
            self.holds.remove(index);
        }
    }

    /// 这一块被别人的谁占着：它本身、或者它的某个祖先被占都算。actor 自己占的不算。
    pub(crate) fn holder_of(&self, id: &str, actor: &str) -> Option<&str> {
        let path = self.position(id)?;
        (1..=path.len())
            .filter_map(|length| self.block_at(&path[..length]))
            .find_map(|block| self.held_by(&block.id, actor))
    }

    /// 这一块的子树里有没有别人占着的根块。actor 自己占的不算。
    pub(crate) fn holder_inside(&self, id: &str, actor: &str) -> Option<&str> {
        self.subtree(id)?
            .find_map(|block| self.held_by(&block.id, actor))
    }

    /// 谁把这一块占住了。
    fn held_by(&self, id: &str, actor: &str) -> Option<&str> {
        self.holds
            .iter()
            .find(|hold| hold.holder != actor && hold.blocks.iter().any(|held| held == id))
            .map(|hold| hold.holder.as_str())
    }
}

#[cfg(test)]
mod tests {
    use crate::Op;
    use crate::edit::ApplyError;
    use crate::tests::{NESTED, document};

    use super::*;

    #[test]
    fn a_reserved_subtree_keeps_other_actors_out_and_lets_the_holder_in() {
        let mut document = document(NESTED);
        let reservation = document
            .reserve("ai-1", &["i2"])
            .expect("i2 在文档里，没人占");
        assert_eq!(reservation.holder(), "ai-1");
        assert_eq!(reservation.blocks(), ["i2".to_string()]);

        let refused = document.apply(
            "ai-2",
            vec![Op::SetContent {
                id: "p2".to_string(),
                content: "改".to_string(),
                version: 0,
            }],
        );
        assert_eq!(
            refused,
            Err(ApplyError::Reserved {
                block: "p2".to_string(),
                holder: "ai-1".to_string()
            }),
            "占住的子树里的一块，别人改不了，错误里说清是谁占着"
        );

        document
            .apply(
                "ai-1",
                vec![Op::SetContent {
                    id: "p2".to_string(),
                    content: "改".to_string(),
                    version: 0,
                }],
            )
            .expect("占住的人自己能改，占位不是冻结");

        document.release(reservation);
        document
            .apply(
                "ai-2",
                vec![Op::SetContent {
                    id: "p2".to_string(),
                    content: "再改".to_string(),
                    version: 1,
                }],
            )
            .expect("release 之后别人就能改");
    }

    #[test]
    fn the_same_subtree_cannot_be_reserved_by_two_actors() {
        let mut document = document(NESTED);
        document.reserve("ai-1", &["l1"]).expect("l1 在文档里");
        for id in ["i1", "p2"] {
            assert_eq!(
                document.reserve("ai-2", &[id]),
                Err(ReserveError::Held {
                    block: id.to_string(),
                    holder: "ai-1".to_string()
                }),
                "{id} 在 ai-1 占住的子树里"
            );
        }
        document
            .reserve("ai-1", &["i1"])
            .expect("自己再占一次自己的，不算撞车");
    }

    #[test]
    fn a_subtree_that_holds_someone_elses_reservation_cannot_be_reserved() {
        let mut document = document(NESTED);
        document.reserve("ai-1", &["i1"]).expect("i1 在文档里");
        assert_eq!(
            document.reserve("ai-2", &["l1"]),
            Err(ReserveError::Held {
                block: "l1".to_string(),
                holder: "ai-1".to_string()
            }),
            "占住 l1 就要连 i1 一起占，而 i1 已经在别人手里"
        );
    }

    #[test]
    fn a_reserved_block_cannot_be_taken_out_with_its_subtree() {
        let mut document = document(NESTED);
        document.reserve("ai-1", &["p2"]).expect("p2 在文档里");
        assert_eq!(
            document.apply(
                "ai-2",
                vec![Op::Remove {
                    id: "l1".to_string(),
                    version: 0
                }]
            ),
            Err(ApplyError::Reserved {
                block: "l1".to_string(),
                holder: "ai-1".to_string()
            }),
            "删掉 l1 会连 p2 一起没"
        );
        assert_eq!(
            document.apply(
                "ai-2",
                vec![Op::Move {
                    id: "i2".to_string(),
                    parent: None,
                    index: 0,
                    version: 0
                }]
            ),
            Err(ApplyError::Reserved {
                block: "i2".to_string(),
                holder: "ai-1".to_string()
            }),
            "搬走 i2 会把 p2 一起搬走"
        );
        assert_eq!(document.revision(), 0, "被占位挡下的提交一步都没动");
    }

    #[test]
    fn two_adjacent_sections_do_not_block_each_other() {
        let mut document = document(NESTED);
        document.reserve("ai-1", &["i1"]).expect("i1 在文档里");
        document
            .apply(
                "ai-2",
                vec![Op::SetContent {
                    id: "i2".to_string(),
                    content: "改".to_string(),
                    version: 0,
                }],
            )
            .expect("相邻的 i2 不在占位里，别人照常改");
    }

    #[test]
    fn reserving_a_block_that_is_not_there_is_refused() {
        let mut document = document(NESTED);
        assert_eq!(
            document.reserve("ai-1", &["nope"]),
            Err(ReserveError::BlockNotFound {
                id: "nope".to_string()
            })
        );
    }
}
