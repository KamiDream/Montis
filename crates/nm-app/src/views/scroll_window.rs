//! 长列表虚拟化：只渲染视口内的行，用上下占位空间撑住总高度。
//!
//! 滚动内容的总高度必须严格等于 `总行数 × 行高`，否则滚动条会随滚动来回跳。

/// 计算虚拟化窗口：`(首个可见行, 结束行, 上方占位高度, 下方占位高度)`。
///
/// `view_height` 是滚动容器的可视高度，`row_height` 是每行的固定高度，
/// `overscan` 是视口上下额外保留的行数（减少快速滚动时的空白）。
pub(crate) fn visible_window(
    total: usize,
    offset: f32,
    view_height: f32,
    row_height: f32,
    overscan: usize,
) -> (usize, usize, f32, f32) {
    if total == 0 || row_height <= 0.0 {
        return (0, 0, 0.0, 0.0);
    }

    let content_height = total as f32 * row_height;
    let offset = offset.clamp(0.0, (content_height - view_height).max(0.0));

    let first = ((offset / row_height).floor() as usize).saturating_sub(overscan);
    let visible = (view_height.max(row_height) / row_height).ceil() as usize + overscan * 2;
    let last = (first + visible).min(total);

    (
        first,
        last,
        first as f32 * row_height,
        (total - last) as f32 * row_height,
    )
}

/// 把第 `position` 行滚到列表上方所需的偏移（上方留两行上下文）。
///
/// 列表可视高度受标题卡、搜索栏与窗口尺寸影响，这里不依赖它：
/// 固定把目标行放到靠上的位置，无论视口多高都能看见；
/// 实际滚动时滚动容器会再按自身高度把偏移限制在内容范围内。
pub(crate) fn locate_offset(position: usize, total: usize, row_height: f32) -> f32 {
    if total == 0 || row_height <= 0.0 {
        return 0.0;
    }

    let content_height = total as f32 * row_height;
    let target = position as f32 * row_height - row_height * 2.0;
    target.clamp(0.0, (content_height - row_height).max(0.0))
}

/// 同时考虑多个滚动锚点的渲染段。
///
/// 除当前偏移，还可以传入一个正在进行的「跳转目标」：`scroll_to` 生效前
/// 滚动容器仍停在旧位置，只按旧位置算窗口会让新位置的内容空白闪一下。
/// 这里把每个锚点的可见窗口都保留下来，重叠的部分合并，返回按顺序排列的
/// `[first, last)` 行号区间。
pub(crate) fn visible_segments(
    total: usize,
    anchors: &[f32],
    view_height: f32,
    row_height: f32,
    overscan: usize,
) -> Vec<(usize, usize)> {
    if total == 0 || row_height <= 0.0 {
        return Vec::new();
    }

    let mut ranges: Vec<(usize, usize)> = anchors
        .iter()
        .filter_map(|offset| {
            let (first, last, ..) =
                visible_window(total, *offset, view_height, row_height, overscan);
            (first < last).then_some((first, last))
        })
        .collect();

    // 合并重叠区间，保持从小到大的顺序。
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (first, last) in ranges {
        match merged.last_mut() {
            Some(previous) if first <= previous.1 => previous.1 = previous.1.max(last),
            _ => merged.push((first, last)),
        }
    }

    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_list_renders_everything() {
        assert_eq!(visible_window(10, 0.0, 600.0, 50.0, 4), (0, 10, 0.0, 0.0));
    }

    #[test]
    fn scrolled_window_skips_off_screen_rows() {
        let (first, last, top, bottom) = visible_window(1000, 50.0 * 500.0, 500.0, 50.0, 4);

        assert!(first > 0 && first < 500, "first = {first}");
        assert!(last > first && last < 1000, "last = {last}");
        // 占位高度 + 渲染行高度恰好等于完整列表高度，滚动条才不会跳动。
        assert_eq!(top + (last - first) as f32 * 50.0 + bottom, 1000.0 * 50.0);
    }

    #[test]
    fn offset_past_the_end_is_clamped() {
        let (first, last, _, bottom) = visible_window(100, 1_000_000.0, 400.0, 50.0, 4);

        assert!(first < 100);
        assert_eq!(last, 100);
        assert_eq!(bottom, 0.0);
    }

    #[test]
    fn negative_offset_starts_at_the_top() {
        let (first, last, top, _) = visible_window(100, -50.0, 400.0, 50.0, 4);

        assert_eq!(first, 0);
        assert!(last > 0 && last <= 100);
        assert_eq!(top, 0.0);
    }

    #[test]
    fn empty_list_has_an_empty_window() {
        assert_eq!(visible_window(0, 0.0, 500.0, 50.0, 4), (0, 0, 0.0, 0.0));
        assert_eq!(visible_window(10, 0.0, 500.0, 0.0, 4), (0, 0, 0.0, 0.0));
    }

    #[test]
    fn very_short_viewport_still_renders_at_least_one_row() {
        let (first, last, ..) = visible_window(100, 0.0, 10.0, 50.0, 0);
        assert_eq!((first, last), (0, 1));
    }

    #[test]
    fn locate_leaves_two_rows_of_context_above() {
        // 100 行、行高 50：第 50 行顶部是 2500，再往上留两行就是 2400。
        assert_eq!(locate_offset(50, 100, 50.0), 2400.0);
    }

    #[test]
    fn locate_clamps_to_the_first_page() {
        assert_eq!(locate_offset(0, 100, 50.0), 0.0);
        assert_eq!(locate_offset(2, 100, 50.0), 0.0);
    }

    #[test]
    fn locate_never_scrolls_past_the_last_row() {
        // 100 行、行高 50：最后一行顶部 4950，上方留两行后是 4850，没有超过内容范围。
        assert_eq!(locate_offset(99, 100, 50.0), 4850.0);
    }

    #[test]
    fn locate_handles_short_lists() {
        assert_eq!(locate_offset(0, 1, 50.0), 0.0);
        assert_eq!(locate_offset(0, 0, 50.0), 0.0);
    }

    #[test]
    fn segments_for_one_anchor_match_the_visible_window() {
        let (first, last, ..) = visible_window(1000, 500.0, 500.0, 50.0, 4);
        assert_eq!(
            visible_segments(1000, &[500.0], 500.0, 50.0, 4),
            vec![(first, last)]
        );
    }

    #[test]
    fn far_anchors_produce_two_segments() {
        let segments = visible_segments(1000, &[0.0, 40_000.0], 500.0, 50.0, 4);
        assert_eq!(segments.len(), 2);
        assert!(segments[0].1 < segments[1].0);
    }

    #[test]
    fn overlapping_anchors_are_merged() {
        let segments = visible_segments(1000, &[500.0, 520.0], 500.0, 50.0, 4);
        assert_eq!(segments.len(), 1);
    }

    #[test]
    fn duplicate_anchors_are_merged_and_empty_lists_have_no_segments() {
        assert_eq!(
            visible_segments(100, &[300.0, 300.0], 300.0, 50.0, 4).len(),
            1
        );
        assert!(visible_segments(0, &[0.0], 300.0, 50.0, 4).is_empty());
    }
}
