//! 分数排序（fractional index）—— 块的文档内线性序生成算法
//!
//! 平铺语义：块无物理父子，sort 是文档内全局线性序（字符串，按字节序比较）。
//! 中点法保证任意两相邻块之间总能插入新值，无需重排后续块。

use rusqlite::{Connection, params};

use super::super::StoreError;

/// 计算文档级线性 sort（中点法）。
///
/// - after/before：插到指定块的前/后（取目标 sort 与相邻 sort 的中点）
/// - 都不给：append 到文档末尾（最大 sort 追加）
pub(super) fn compute_position(
    conn: &Connection,
    doc_id: &str,
    after: Option<&str>,
    before: Option<&str>,
) -> Result<String, StoreError> {
    if let Some(sibling) = after.or(before) {
        let is_after = after.is_some();
        // 目标块在文档内的线性 sort
        let target_pos: String = conn
            .query_row(
                "SELECT sort FROM knowledge_blocks WHERE doc_id = ?1 AND block_id = ?2",
                params![doc_id, sibling],
                |row| row.get(0),
            )
            .map_err(|_| StoreError::BlockNotFound(sibling.to_string()))?;
        // 相邻块的 sort（后一个 / 前一个）
        let neighbor_pos: Option<String> = if is_after {
            conn.query_row(
                "SELECT sort FROM knowledge_blocks WHERE doc_id = ?1 AND sort > ?2 ORDER BY sort ASC LIMIT 1",
                params![doc_id, target_pos],
                |row| row.get(0),
            )
            .ok()
        } else {
            conn.query_row(
                "SELECT sort FROM knowledge_blocks WHERE doc_id = ?1 AND sort < ?2 ORDER BY sort DESC LIMIT 1",
                params![doc_id, target_pos],
                |row| row.get(0),
            )
            .ok()
        };
        if is_after {
            // 后插：取 [target, 下一个] 中点
            Ok(mid_position(&target_pos, neighbor_pos.as_deref()))
        } else {
            // 前插：取 [前一个, target] 中点（mid_position 要求 lo < hi）
            Ok(mid_position(
                neighbor_pos.as_deref().unwrap_or("a"),
                Some(&target_pos),
            ))
        }
    } else {
        // append 到末尾：文档级最大 sort 追加
        let max_pos: Option<String> = conn
            .query_row(
                "SELECT MAX(sort) FROM knowledge_blocks WHERE doc_id = ?1",
                params![doc_id],
                |row| row.get(0),
            )
            .ok()
            .flatten();
        Ok(next_position(max_pos.as_deref()))
    }
}

/// 生成两个已有 position 之间的中间值（lo < hi，按字节序比较）。
///
/// 标准 fractional index 中点法，保证结果严格落在 (lo, hi) 内：
/// - 一般：共享前缀后第一个不同字节取中点
/// - lo 是 hi 的前缀（如 "a" 与 "a0"）：向 lo 追加一个严格小于 hi 当前字节的字符
/// - 第一个不同字节相邻（如 "a0" 与 "a1"）：对 lo 剩余段递归 grow（lo+后缀恒 < hi，
///   因为首分位 l < l+1 已决定顺序）
pub(super) fn mid_position(lo: &str, hi: Option<&str>) -> String {
    let Some(hi) = hi else {
        return format!("{}n", lo);
    };
    let lo_bytes = lo.as_bytes();
    let hi_bytes = hi.as_bytes();
    // 共享前缀长度
    let mut i = 0;
    while i < lo_bytes.len() && i < hi_bytes.len() && lo_bytes[i] == hi_bytes[i] {
        i += 1;
    }
    let mut s = String::with_capacity(i + 2);
    s.push_str(&lo[..i]);
    // lo 是 hi 的前缀：追加严格小于 hi[i] 的字节
    if i == lo_bytes.len() {
        s.push(small_below(hi_bytes[i]));
        return s;
    }
    // hi 是 lo 的前缀：按 lo < hi 不应发生，防御性 grow
    if i == hi_bytes.len() {
        return format!("{}n", lo);
    }
    let l = lo_bytes[i];
    let h = hi_bytes[i];
    if h - l >= 2 {
        s.push(((l as u32 + h as u32) / 2) as u8 as char);
        s
    } else {
        // 相邻字节：x = 前缀 + l + grow(lo_rest)；l < h 保证 x < hi
        s.push(l as char);
        s.push_str(&lo[i + 1..]);
        s.push('n');
        s
    }
}

/// 生成严格小于 h 的位置字节（h 为位置串字符，正常 >= '0'=0x30）
fn small_below(h: u8) -> char {
    // 在可打印下限(0x20)与 h 之间取中点；h 接近下限时退到 h-1
    let b = if h > 0x22 {
        (0x20 + h) / 2
    } else {
        h.saturating_sub(1)
    };
    b as char
}

/// 生成下一个 position（在最大值之后）
fn next_position(max: Option<&str>) -> String {
    match max {
        Some(m) => format!("{}n", m),
        None => "a0".to_string(),
    }
}
