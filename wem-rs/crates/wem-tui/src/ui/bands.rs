//! 底部区块栈 —— 一列自报高度的区块，从底边往上堆叠
//!
//! 底部托盘（提问面板 / 计划行 / 排队区 / 输入框 / 执行单元条 / 状态栏）此前
//! 在 screen.rs 里逐块手算 Rect：每块 `.saturating_sub(上一块高度)`，新增或删减
//! 一块就得顺着改动整条减法链，而「谁在谁上面」只藏在这些减法里。这里把它收成
//! 一份显式的「从上到下」清单——每项自报高度，栈统一从底边往上分配。插拔一块
//! 只动清单一处，顺序一眼可读。
//!
//! 与 layout.rs 的分工：layout.rs 管「行级」（逻辑行 wrap 成视觉行）；本文管
//! 「屏级」的一维（纵向）分块。

use ratatui::layout::Rect;

/// 已分配的一块：名字（查找 / 调试用）+ 落点区域
#[derive(Debug, Clone)]
pub struct Band {
    pub name: &'static str,
    pub area: Rect,
}

/// 从底边往上堆叠。bands 按**从上到下**的显示顺序给出，最后一项贴底。
///
/// 总高超过可用高度时，从**顶部**（最先给的）开始压缩：贴底的输入框与状态栏
/// 是用户与界面交互的落点，任何终端尺寸下都必须可见——宁可裁掉最上面的区块。
pub fn stack(area: Rect, bands: &[(&'static str, u16)]) -> Vec<Band> {
    let mut y = area.y as i32 + area.height as i32;
    let mut reversed: Vec<Band> = Vec::with_capacity(bands.len());
    for (name, h) in bands.iter().rev() {
        let top = (y - *h as i32).max(area.y as i32);
        reversed.push(Band {
            name: *name,
            area: Rect {
                x: area.x,
                y: top as u16,
                width: area.width,
                height: (y - top).max(0) as u16,
            },
        });
        y = top;
    }
    reversed.reverse();
    reversed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 总高在可用范围内：按从上到下顺序分配，最后一项贴底
    #[test]
    fn stacks_from_bottom_in_order() {
        let area = Rect::new(0, 0, 40, 24);
        let b = stack(area, &[("a", 1), ("b", 3), ("c", 1)]);
        assert_eq!(b[0].name, "a");
        assert_eq!(b[0].area.y, 24 - 5, "最上面的 a 顶边 = 底边 - 总高");
        assert_eq!(b[1].area.y, 24 - 4);
        assert_eq!(b[1].area.height, 3);
        assert_eq!(b[2].area.y, 23);
        assert_eq!(b[2].area.y + b[2].area.height, 24, "c 贴底");
    }

    /// 零高度区块不占位（提问挂起时计划 / 排队 / 输入框归零让位）
    #[test]
    fn zero_height_bands_take_no_space() {
        let area = Rect::new(0, 0, 40, 10);
        let b = stack(area, &[("plan", 0), ("input", 3), ("footer", 1)]);
        assert_eq!(b[0].area.height, 0);
        // 输入框与 footer 相叠：零高的 plan 不把 input 顶上去
        assert_eq!(b[0].area.y, b[1].area.y);
        assert_eq!(b[1].area.y, 10 - 4);
    }

    /// 总高超过可用：从顶部压缩，贴底区块完整保留（输入框 / 状态栏不可丢）
    #[test]
    fn overflow_clips_top_keeps_bottom() {
        let area = Rect::new(0, 0, 40, 3);
        let b = stack(area, &[("big", 10), ("input", 2), ("footer", 1)]);
        assert!(b[0].area.height < 10, "顶部区块被压缩: {:?}", b[0].area);
        assert_eq!(b[2].area.height, 1, "footer 完整");
        assert_eq!(b[2].area.y + b[2].area.height, 3, "footer 贴底");
        assert_eq!(b[1].area.height, 2, "input 完整");
    }
}