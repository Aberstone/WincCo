//! 结对编程界面布局：顶栏伙伴胶囊与编辑器远端名牌防重叠排布。
//!
//! 坐标与尺寸单位均为逻辑像素；绘制与命中测试共用同一套几何计算。

use cpui_render::Rect;
use wincco_pair::PairPeer;

use crate::theme::TAB_GAP;

/// Agent 结对界面在窗口排版中的共享几何槽位，集中收纳于 [`crate::layout::Layout::pair`]。
#[derive(Debug, Clone, Copy, Default)]
pub struct PairLayout {
    /// 窗口右上角固定位置的 Agent 结对面板开关按钮（有右端窗口控制组时位于 `controls` 左侧
    /// 12px，否则贴右端内缩 6px）；模块禁用时为空矩形。
    pub button: Rect,
    /// 结对会话活跃且处于前台聚焦窗格时，标签栏右端的两位伙伴在场胶囊排布；由
    /// `App::place_pair_pills` 计算。
    pub pills: Option<TopBarPeerPills>,
    /// 编辑区右侧停靠的 Agent 结对面板；不显示时尺寸为 0。由 `App::place_pair_panel` 计算。
    pub panel: Rect,
    /// 编辑区和 Agent 结对面板之间的 6px 竖向分隔条：左右拖动调整面板宽度，双击复位。
    pub divider: Rect,
}

/// 当窗口右上角 `pair_button` 与面板标题栏 `header` 纵向重叠且落入其右边界内时，将标题栏
/// 可用右边界 `end` 进一步收窄到 `pair_button.x - TAB_GAP`。
#[must_use]
pub fn clamp_pair_button_right(header: Rect, pair_button: Rect, end: f32) -> f32 {
    let overlaps =
        pair_button.w > 0.0 && pair_button.y < header.bottom() && pair_button.bottom() > header.y;
    if overlaps && pair_button.x < header.right() {
        end.min(pair_button.x - TAB_GAP)
    } else {
        end
    }
}

/// 在设置搜索中匹配「Agent 结对」页条目。
#[must_use]
pub fn search_pair_settings(whole: bool, query: &str) -> Vec<crate::layout::Setting> {
    (whole || crate::layout::Setting::PairSettings.matches(query))
        .then_some(crate::layout::Setting::PairSettings)
        .into_iter()
        .collect()
}

/// 顶栏伙伴在场胶囊的高度（逻辑像素）。
pub const PAIR_PILL_H: f32 = 22.0;
/// 顶栏两个伙伴胶囊之间的横向间距（逻辑像素）。
pub const PAIR_PILL_GAP: f32 = 6.0;
/// 单个顶栏伙伴胶囊除标签文字外的横向附加宽度（左内边距 7 + 圆点 6 + 圆点间距 6 + 右内边距 5，逻辑像素）。
pub const PAIR_PILL_EXTRA_W: f32 = 24.0;
/// 右侧停靠 `PairPanel` 顶栏内容相对窗口级按钮的水平安全间距（逻辑像素）。
pub const PAIR_HEADER_RIGHT_GAP: f32 = 8.0;

/// 计算右侧停靠 `PairPanel` 顶栏标签与 `+` 按钮可用的最右横坐标（逻辑像素）。
///
/// 当窗口级 `pair_button` 或右端系统窗口控制按钮 `controls` 与 `header` 纵向重叠且落入其右边界内时，
/// 在最左侧重叠按钮的左边缘再向左留出 [`PAIR_HEADER_RIGHT_GAP`]；在 Linux 左侧 CSD（GNOME）、
/// 原生 SSD（KDE/X11）或全屏模式下 `controls` 为空时自动释放全部额外空间。
#[must_use]
pub fn pair_panel_header_right_limit(header: Rect, pair_button: Rect, controls: Rect) -> f32 {
    let overlaps = |r: Rect| r.w > 0.0 && r.y < header.bottom() && r.bottom() > header.y;
    let mut limit = header.right() - PAIR_HEADER_RIGHT_GAP;
    for reserved in [pair_button, controls] {
        if overlaps(reserved) && reserved.x < header.right() {
            limit = limit.min(reserved.x - PAIR_HEADER_RIGHT_GAP);
        }
    }
    limit
}
/// 编辑器远端光标悬浮名牌胶囊的高度（逻辑像素）。
pub const PEER_FLAG_H: f32 = 16.0;
/// 编辑器远端光标悬浮名牌胶囊左右内边距（逻辑像素）。
pub const PEER_FLAG_PAD_X: f32 = 5.0;
/// 同一行出现两位伙伴名牌时的横向分隔间距（逻辑像素）。
pub const PEER_FLAG_GAP: f32 = 4.0;

/// 单个顶栏伙伴在场胶囊的矩形与伙伴标识。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TopBarPill {
    /// 胶囊矩形（窗口坐标，逻辑像素）。
    pub rect: Rect,
    /// 对应的结对伙伴。
    pub peer: PairPeer,
}

/// 顶栏右侧两位伙伴在场胶囊的整体排布。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TopBarPeerPills {
    /// 依次为 Agent A、Agent B 的胶囊区域（从左到右排列）。
    pub pills: [TopBarPill; 2],
    /// 整组胶囊的最左端横坐标（供顶栏标签区在其左侧截断）。
    pub left: f32,
    /// 聚焦窗格完整标签栏行的裁剪矩形（在 `place_split` / `place_merge_panes` 切分 `editor` 之前捕获）。
    pub clip: Rect,
}

/// 在聚焦窗格标签栏 `tab_bar` 右端 `right_edge` 左侧放置两位伙伴的紧凑胶囊 `[● A · Codex]` `[● B · Agy]`。
///
/// `width_a` 与 `width_b` 为按当前 UI 字体测得的两枚胶囊宽度；垂直位置对齐 `tab_bar`（兼容窗口顶栏与
/// 上下分栏中的下方聚焦窗格标签栏），左边界按 `tab_bar.x` 钳制。
#[must_use]
pub fn layout_top_bar_peer_pills(
    tab_bar: Rect,
    right_edge: f32,
    width_a: f32,
    width_b: f32,
) -> TopBarPeerPills {
    let y = tab_bar.y + ((tab_bar.h - PAIR_PILL_H) / 2.0).round();
    let x_b = (right_edge - width_b).max(tab_bar.x);
    let x_a = (x_b - PAIR_PILL_GAP - width_a).max(tab_bar.x);
    TopBarPeerPills {
        pills: [
            TopBarPill {
                rect: Rect::new(x_a, y, width_a, PAIR_PILL_H),
                peer: PairPeer::AgentA,
            },
            TopBarPill {
                rect: Rect::new(x_b, y, width_b, PAIR_PILL_H),
                peer: PairPeer::AgentB,
            },
        ],
        left: x_a - TAB_GAP,
        clip: tab_bar,
    }
}

/// 编辑器中单个伙伴光标的锚点输入，用于计算悬浮名牌胶囊位置。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PeerCaretAnchor {
    /// 所属结对伙伴。
    pub peer: PairPeer,
    /// 所在的 0-based 文档行号。
    pub line: usize,
    /// 光标竖线的逻辑左上角坐标 `(x, y)`。
    pub caret_x: f32,
    pub caret_y: f32,
    /// 名牌胶囊按当前小号 UI 字体测得的宽度（含左右内边距）。
    pub flag_w: f32,
}

/// 经防重叠和视口边界裁剪后，单个伙伴悬浮名牌胶囊的最终绘制矩形。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PeerFlagPlacement {
    /// 所属结对伙伴。
    pub peer: PairPeer,
    /// 名牌胶囊的最终矩形。
    pub rect: Rect,
}

/// 为当前文档可见范围内的结对伙伴光标排布悬浮名牌胶囊：
/// - 默认贴在光标竖线上方（若靠近文本区顶部放不下，则贴在光标行顶部）；
/// - 水平位置钳制在 `text_rect` 之内；
/// - 若 Agent A 与 Agent B 恰好位于同一行且名牌横向重叠，自动将 B 的名牌向右偏移（右侧放不下则向左偏移），
///   确保两枚名牌永不重叠。
#[must_use]
pub fn layout_peer_flags(anchors: &[PeerCaretAnchor], text_rect: Rect) -> Vec<PeerFlagPlacement> {
    let mut placed: Vec<(usize, PeerFlagPlacement)> = Vec::with_capacity(anchors.len());

    for anchor in anchors {
        let mut x = anchor.caret_x;
        let max_x = (text_rect.right() - anchor.flag_w - 2.0).max(text_rect.x);
        x = x.clamp(text_rect.x + 1.0, max_x);

        let above_y = anchor.caret_y - PEER_FLAG_H + 1.0;
        let y = if above_y >= text_rect.y {
            above_y
        } else {
            anchor.caret_y.max(text_rect.y)
        };

        let mut rect = Rect::new(x, y, anchor.flag_w, PEER_FLAG_H);

        // 若同一行上已经放置了另一位伙伴的名牌且水平重叠，则错开当前名牌。
        for (prev_line, prev) in &placed {
            if *prev_line == anchor.line && rects_overlap_x(prev.rect, rect) {
                let shift_right = prev.rect.right() + PEER_FLAG_GAP;
                if shift_right + rect.w <= text_rect.right() - 2.0 {
                    rect.x = shift_right;
                } else {
                    let shift_left = prev.rect.x - PEER_FLAG_GAP - rect.w;
                    rect.x = shift_left.max(text_rect.x + 1.0);
                }
            }
        }

        placed.push((
            anchor.line,
            PeerFlagPlacement {
                peer: anchor.peer,
                rect,
            },
        ));
    }

    placed.into_iter().map(|(_, p)| p).collect()
}

/// 判断两个矩形在水平方向上是否相交（或间距小于 1 像素）。
#[must_use]
fn rects_overlap_x(a: Rect, b: Rect) -> bool {
    a.x < b.right() + 1.0 && b.x < a.right() + 1.0
}
