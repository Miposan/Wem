//! 改文档：改一块的正文。按 ID 在位置表里定位，只碰那一块，不重新解析整篇。
//!
//! 版本两级：文档一个，块各一个。改一次两块都前进一代。拒绝过期的改动靠它们——调用方
//! 报出自己看到的是第几代，对不上就拒绝，由它重读（拒绝策略随四种操作一起在 M3 落地）。

use crate::document::Document;

/// 改一块失败。
#[derive(Debug, thiserror::Error)]
pub enum EditError {
    #[error("文档里没有 id 为 {id} 的块")]
    BlockNotFound { id: String },
}

impl Document {
    /// 改一块的正文。
    ///
    /// 位置表给出这一块在哪，沿位置走下去只碰它：耗时只和树的深度有关，与文档有多少块
    /// 无关，也不解析整篇。
    pub fn set_content(&mut self, id: &str, content: impl Into<String>) -> Result<(), EditError> {
        let position = self
            .position(id)
            .ok_or_else(|| EditError::BlockNotFound { id: id.to_string() })?
            .to_vec();
        // 位置表由树建出来，两者只在这里一起变：取得回位置就取得回块
        let block = self.block_mut(&position).expect("位置表里的位置一定在树上");
        block.content = Some(content.into());
        block.revision += 1;
        self.bump_revision();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::tests::{NESTED, body_with_paragraphs, document};

    #[test]
    fn changing_a_block_keeps_its_position_and_its_neighbours() {
        let mut document = document(NESTED);
        document.set_content("p2", "改过了").expect("p2 在文档里");
        assert_eq!(
            document
                .block("p2")
                .and_then(|block| block.content.as_deref()),
            Some("改过了")
        );
        assert_eq!(
            document.position("p2"),
            Some([1, 1, 0].as_slice()),
            "位置没变"
        );
        let neighbours: Vec<Option<&str>> = ["p0", "l1", "i1", "i2", "p3"]
            .iter()
            .map(|id| {
                document
                    .block(id)
                    .and_then(|block| block.content.as_deref())
            })
            .collect();
        assert_eq!(
            neighbours,
            vec![Some("开头"), None, Some("一"), Some("二"), Some("结尾")]
        );
    }

    #[test]
    fn an_edit_advances_the_revision_of_that_block_and_of_the_document_only() {
        let mut document = document(NESTED);
        assert_eq!(document.revision(), 0);
        document.set_content("p2", "改过了").expect("p2 在文档里");
        assert_eq!(document.revision(), 1);
        assert_eq!(document.block("p2").expect("p2 在文档里").revision, 1);
        let untouched: Vec<u64> = ["p0", "l1", "i1", "i2", "p3"]
            .iter()
            .map(|id| document.block(id).expect("块在文档里").revision)
            .collect();
        assert_eq!(untouched, vec![0; 5], "没被改的块版本不该动");
    }

    #[test]
    fn changing_a_block_that_is_not_there_is_refused() {
        let mut document = document(NESTED);
        let refused = document.set_content("nope", "改");
        assert!(
            matches!(refused, Err(EditError::BlockNotFound { id }) if id == "nope"),
            "找不到的块要拒绝，不能猜"
        );
        assert_eq!(document.revision(), 0, "拒绝的改动不算一次提交");
    }

    /// 改一块的开销不随文档块数增长：100 块与 10000 块的文档改同一位置，取最快的一次比。
    /// 噪声只会让某一次变慢，最小值才是单次开销的估计。块数差 100 倍，真做整篇的活也会
    /// 差 100 倍，这里留 10 倍给缓存和内存布局的差别。
    #[test]
    fn changing_one_block_costs_the_same_in_a_small_and_a_huge_document() {
        let mut small = document(&body_with_paragraphs(100));
        let mut huge = document(&body_with_paragraphs(10_000));
        let small = fastest_edit(&mut small, "b50");
        let huge = fastest_edit(&mut huge, "b50");
        assert!(
            huge <= small * 10,
            "100 块改一块用了 {small:?}，10000 块用了 {huge:?}——常数时间的编辑不该差这么多"
        );
    }

    /// 反复改同一块，取最快的一次。
    fn fastest_edit(document: &mut Document, id: &str) -> Duration {
        let mut fastest = Duration::MAX;
        for _ in 0..500 {
            let started = Instant::now();
            document.set_content(id, "改过").expect("块在文档里");
            fastest = fastest.min(started.elapsed());
        }
        fastest
    }
}
