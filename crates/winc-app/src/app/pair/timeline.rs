//! Agent 结对实时时间线的增量折行排版、三筛选前缀和索引与 `O(log N + V)` 视口虚拟化查询。
//!
//! 本模块位于逻辑层（`app/`），复用 Winc 原生线性时间折行器 [`crate::layout::wrap_text`]，
//! 为每条历史事件缓存指向 `TimelineEntry::content` 的零拷贝字节切片区间（`Range<usize>`）、
//! 预格式化的跳转位置文本与整行高度，并按三个筛选视图（全部 / 思考主导 / 实际编辑）
//! 维护单调递增的前缀和行表，彻底消除滚动、悬停、输入与增量流式追加时的全量重排。

use std::ops::Range;

use wincco_pair::TimelineEntry;

use super::{PairState, PairTaskTab, PairTimelineFilter};

/// 时间线列表顶部与底部留白（逻辑像素）。
pub(crate) const TIMELINE_PAD_Y: f32 = 4.0;
/// 单条事件卡片上下内边距（逻辑像素）。
pub(crate) const TIMELINE_ROW_PAD_Y: f32 = 7.0;
/// 单条事件卡片标题行高（逻辑像素）。
pub(crate) const TIMELINE_HEADER_H: f32 = 18.0;
/// 标题行与正文首行之间的垂直间距（逻辑像素）。
pub(crate) const TIMELINE_HEADER_BODY_GAP: f32 = 2.0;
/// 正文每行行高（逻辑像素）。
pub(crate) const TIMELINE_LINE_H: f32 = 19.0;

/// 根据正文折行行数计算单条时间线事件的整行高度（逻辑像素）。
#[must_use]
pub(crate) fn timeline_row_height(line_count: usize) -> f32 {
    let body_h = line_count.max(1) as f32 * TIMELINE_LINE_H;
    (TIMELINE_ROW_PAD_Y
        + TIMELINE_HEADER_H
        + TIMELINE_HEADER_BODY_GAP
        + body_h
        + TIMELINE_ROW_PAD_Y)
        .ceil()
}

/// 按 Winc 原生线性折行器 [`crate::layout::wrap_text`] 将单条事件正文折为若干行，
/// 以零拷贝字节区间 `Range<usize>` 记录每行在 `content` 中的切片位置。
pub(crate) fn wrap_content_ranges(
    content: &str,
    text_w: f32,
    mut measure: impl FnMut(&str) -> f32,
) -> Vec<Range<usize>> {
    let base_ptr = content.as_ptr() as usize;
    let mut ranges = Vec::new();
    for raw_line in content.split('\n') {
        let para = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if para.is_empty() {
            let offset = para.as_ptr() as usize - base_ptr;
            ranges.push(offset..offset);
            continue;
        }
        for line in crate::layout::wrap_text(para, text_w, &mut measure) {
            let start = line.as_ptr() as usize - base_ptr;
            let end = start + line.len();
            ranges.push(start..end);
        }
    }
    if ranges.is_empty() {
        ranges.push(0..0);
    }
    ranges
}

/// 单条时间线事件在当前 `(text_w, ui_font_size)` 下的缓存排版信息。
#[derive(Debug, Clone)]
pub(crate) struct CachedTimelineEntry {
    /// 指向 `TimelineEntry::content` 的折行字节区间（零 `String` 分配）。
    pub(crate) line_ranges: Vec<Range<usize>>,
    /// 预格式化的代码跳转标签（`rel_path:line`），避免每帧重复 `format!`。
    pub(crate) jump_label: Option<String>,
    /// 该条目整行高度（逻辑像素）。
    pub(crate) row_h: f32,
}

/// 某个筛选视图内单条可见行的前缀和定位记录。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CachedTimelineRow {
    /// 对应 `PairSnapshot::timeline` 中的下标。
    pub(crate) entry_idx: usize,
    /// 对应 `TimelineEntry::seq`（在每个筛选视图内严格单调递增）。
    pub(crate) seq: u64,
    /// 该行相对时间线内容顶部的纵坐标（逻辑像素，严格单调递增）。
    pub(crate) top_y: f32,
    /// 该行高度（逻辑像素）。
    pub(crate) row_h: f32,
}

/// 单个筛选视图（全部 / 思考主导 / 实际编辑）维护的单调前缀和行表。
#[derive(Debug, Clone, Default)]
pub(crate) struct FilteredTimelineRows {
    rows: Vec<CachedTimelineRow>,
    cursor_y: f32,
}

impl FilteredTimelineRows {
    /// 清空全部缓存行与累计高度。
    pub(crate) fn clear(&mut self) {
        self.rows.clear();
        self.cursor_y = 0.0;
    }

    /// 增量追加一条匹配当前筛选的缓存行（`O(1)` 摊还）。
    fn push(&mut self, entry_idx: usize, seq: u64, row_h: f32) {
        let top_y = if self.rows.is_empty() {
            TIMELINE_PAD_Y
        } else {
            self.cursor_y
        };
        self.rows.push(CachedTimelineRow {
            entry_idx,
            seq,
            top_y,
            row_h,
        });
        self.cursor_y = top_y + row_h;
    }

    /// 返回当前筛选视图下的所有缓存行切片。
    #[must_use]
    pub(crate) fn as_slice(&self) -> &[CachedTimelineRow] {
        &self.rows
    }

    /// 当前筛选视图是否没有任何事件。
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// 当前筛选视图下的总内容高度（逻辑像素）。
    #[must_use]
    pub(crate) fn content_h(&self) -> f32 {
        if self.rows.is_empty() {
            0.0
        } else {
            self.cursor_y + TIMELINE_PAD_Y
        }
    }

    /// 返回在滚动偏移 `scroll` 与视口高度 `viewport_h` 下的可见行半开区间（`O(log N + V)`）。
    #[must_use]
    pub(crate) fn visible_range(&self, scroll: f32, viewport_h: f32) -> Range<usize> {
        if self.rows.is_empty() || viewport_h <= 0.0 {
            return 0..0;
        }
        let first = self.rows.partition_point(|r| r.top_y + r.row_h <= scroll);
        let limit = scroll + viewport_h;
        let mut end = first;
        while end < self.rows.len() && self.rows[end].top_y <= limit {
            end += 1;
        }
        first..end
    }

    /// 查找在滚动偏移 `scroll` 下首条进入视口的行，返回 `(seq, top_y - scroll)`（`O(log N)`）。
    #[must_use]
    pub(crate) fn first_visible_anchor(&self, scroll: f32) -> Option<(u64, f32)> {
        let idx = self.rows.partition_point(|r| r.top_y + r.row_h <= scroll);
        self.rows.get(idx).map(|r| (r.seq, r.top_y - scroll))
    }

    /// 按单调递增的 `seq` 二分查找行顶部纵坐标（`O(log N)`）。
    #[must_use]
    pub(crate) fn find_seq_top(&self, seq: u64) -> Option<f32> {
        let idx = self.rows.partition_point(|r| r.seq < seq);
        self.rows.get(idx).filter(|r| r.seq == seq).map(|r| r.top_y)
    }
}

/// 单个任务标签的时间线增量排版与三筛选前缀和缓存。
///
/// 以 `(text_w.to_bits(), ui_font_size.to_bits())` 为失效键：
/// - 宽度与字号未变时，已缓存的 `0..cached_len` 条历史事件绝不重新测宽，
///   仅对新追加条目执行 `O(ΔN)` 折行测量（滚动/悬停/输入为 `O(1)`）；
/// - 仅在宽度或字号变化、或时间线前缀失效时全量重建。
#[derive(Debug, Clone, Default)]
pub(crate) struct TimelineLayoutCache {
    key: Option<(u32, u32)>,
    first_seq: Option<u64>,
    last_seq: Option<u64>,
    entries: Vec<CachedTimelineEntry>,
    filtered: [FilteredTimelineRows; 3],
}

impl TimelineLayoutCache {
    /// 清空所有缓存条目与三组筛选前缀和索引。
    pub(crate) fn clear(&mut self) {
        self.key = None;
        self.first_seq = None;
        self.last_seq = None;
        self.entries.clear();
        for group in &mut self.filtered {
            group.clear();
        }
    }

    /// 返回当前已缓存的条目数。
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn cached_len(&self) -> usize {
        self.entries.len()
    }

    /// 返回当前缓存绑定的 `(text_w.to_bits(), ui_font_size.to_bits())` 键。
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn key(&self) -> Option<(u32, u32)> {
        self.key
    }

    /// 获取第 `entry_idx` 条历史事件的缓存排版信息。
    #[must_use]
    pub(crate) fn entry(&self, entry_idx: usize) -> Option<&CachedTimelineEntry> {
        self.entries.get(entry_idx)
    }

    /// 返回指定筛选视图的前缀和行表。
    #[must_use]
    pub(crate) fn rows_for(&self, filter: PairTimelineFilter) -> &FilteredTimelineRows {
        &self.filtered[PairTaskTab::filter_index(filter)]
    }

    /// 返回指定筛选视图的总内容高度（逻辑像素）。
    #[must_use]
    pub(crate) fn content_h(&self, filter: PairTimelineFilter) -> f32 {
        self.rows_for(filter).content_h()
    }

    /// 将缓存与当前 `timeline` 同步，返回本次实际测量的条目数量（增量命中时为 `ΔN`，稳态为 `0`）。
    pub(crate) fn sync(
        &mut self,
        timeline: &[TimelineEntry],
        text_w: f32,
        ui_font_size: f32,
        mut measure: impl FnMut(&str) -> f32,
    ) -> usize {
        let key = (text_w.to_bits(), ui_font_size.to_bits());
        let prefix_valid = self.key == Some(key)
            && self.entries.len() <= timeline.len()
            && (self.entries.is_empty()
                || (timeline.first().map(|e| e.seq) == self.first_seq
                    && timeline.get(self.entries.len() - 1).map(|e| e.seq) == self.last_seq));

        if !prefix_valid {
            self.clear();
            self.key = Some(key);
        }

        let start_idx = self.entries.len();
        if start_idx == timeline.len() {
            return 0;
        }

        self.entries.reserve(timeline.len() - start_idx);
        for (entry_idx, entry) in timeline.iter().enumerate().skip(start_idx) {
            let line_ranges = wrap_content_ranges(&entry.content, text_w, &mut measure);
            let row_h = timeline_row_height(line_ranges.len());
            let jump_label = entry
                .jump_target
                .as_ref()
                .map(|loc| format!("{}:{}", loc.rel_path.display(), loc.line));

            self.entries.push(CachedTimelineEntry {
                line_ranges,
                jump_label,
                row_h,
            });

            // All 视图始终收录全部条目；Thought / Edit 按统一过滤规则增量入队。
            self.filtered[PairTaskTab::filter_index(PairTimelineFilter::All)]
                .push(entry_idx, entry.seq, row_h);
            if PairState::matches_timeline_filter(PairTimelineFilter::Thought, &entry.kind) {
                self.filtered[PairTaskTab::filter_index(PairTimelineFilter::Thought)]
                    .push(entry_idx, entry.seq, row_h);
            }
            if PairState::matches_timeline_filter(PairTimelineFilter::Edit, &entry.kind) {
                self.filtered[PairTaskTab::filter_index(PairTimelineFilter::Edit)]
                    .push(entry_idx, entry.seq, row_h);
            }
        }

        self.first_seq = timeline.first().map(|e| e.seq);
        self.last_seq = timeline.last().map(|e| e.seq);
        timeline.len() - start_idx
    }
}
