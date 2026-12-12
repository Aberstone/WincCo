//! Zed 风格远端多人协同编辑器视觉效果（迁移至 Winc CPUI 设计语言）。
//!
//! 挂接在 `view::editor::draw_editor` 与 `view::editor::ruler::draw_editor_scrollbar` 之后，
//! 在 `dev-worktree/` 活动文档上渲染四项核心协同效果：
//! 1. 伙伴活跃编辑行的低透明度底色跨度（alpha ~ 0.10）+ 行号装订线左缘 3px 彩色竖条；
//! 2. 2px 伙伴彩色远端光标竖线 + 防重叠的悬浮圆角名牌胶囊（`A · Codex` / `B · Agy`），空闲数秒后柔和淡出；
//! 3. 编辑器竖向滚动条上的 2.5px 伙伴位置刻度线；
//! 4. 开启「Follow Peer」跟随模式时，围绕编辑区卡片（`app.layout.editor`，`RADIUS_ISLAND`）绘制
//!    1.5px 伙伴色圆角边框环。

use std::time::Instant;

use cpui_render::{Color, Font, Frame, Rect};
use winc_core::Lines;
use wincco_pair::{PeerActivityKind, PeerPresence};

use super::peer_colors;
use crate::app::App;
use crate::layout::pair::{PEER_FLAG_PAD_X, PeerCaretAnchor, layout_peer_flags};
use crate::layout::{Ruler, drawn_scroll_line};
use crate::theme::{RADIUS_ISLAND, RADIUS_ROW};
use crate::view::ui_text_small;

/// 绘制 `dev-worktree/` 活动文档上的 Zed 风格协同叠加层与跟随模式边框环。
pub(in crate::view) fn draw_pair_editor_overlay(app: &App, frame: &mut Frame<'_>, index: usize) {
    if !app.pair_active() {
        return;
    }

    let p = &*app.palette;
    let layout = app.layout;

    // 1. 若开启了「Follow Peer」跟随模式，先在编辑区卡片外缘绘制 1.5px 伙伴色圆角环。
    if let Some(followed) = app.pair.follow.following() {
        let (ring_color, _) = peer_colors(p, followed);
        draw_follow_ring(frame, layout.editor, ring_color);
    }

    let Some(rel_path) = app.pair_doc_rel_path(index) else {
        return;
    };
    let Some(presences) = app.pair_presences() else {
        return;
    };

    let doc = &app.editor.documents[index];
    let text = doc.text();
    let line_count = text.line_count();
    if line_count == 0 {
        return;
    }

    let lh = app.fonts.line_height;
    let scroll = drawn_scroll_line(doc.scroll_line, lh);
    let pad = app.text_pad();
    let origin_x = layout.text.x + pad - doc.scroll_x;
    let tab_width = doc.tab_width(app.editor.tab_width);
    let cell = app.metrics.cell;
    let now = Instant::now();

    let mut anchors: Vec<PeerCaretAnchor> = Vec::with_capacity(2);
    let mut anchor_meta: Vec<(&PeerPresence, f32, String)> = Vec::with_capacity(2);

    for presence in presences {
        if presence.active_file.as_deref() != Some(rel_path.as_path()) {
            continue;
        }
        let (peer_bg, _) = peer_colors(p, presence.peer);
        let opacity = app.pair.follow.opacity_for(presence, now);

        // 2. 活跃编辑行半透明底色跨度 + 装订线左缘 3px 彩色竖条。
        if let Some((start_1, end_1)) = presence.active_lines {
            let start = start_1.saturating_sub(1).min(line_count.saturating_sub(1));
            let end = end_1
                .saturating_sub(1)
                .clamp(start, line_count.saturating_sub(1));
            let band_alpha = if presence.activity_kind == PeerActivityKind::Editing {
                0.11 * opacity
            } else {
                0.08 * opacity
            };
            let band_color = peer_bg.alpha(band_alpha);
            let stripe_color = peer_bg.alpha(0.9 * opacity);

            for line in start..=end {
                if doc.folds().is_hidden(line) {
                    continue;
                }
                let row = doc.row_of(line);
                let y = layout.text.y + ((row as f64 - scroll) * f64::from(lh)) as f32;
                if y + lh < layout.text.y || y > layout.text.bottom() {
                    continue;
                }
                let span_rect = Rect::new(layout.text.x, y, layout.text.w, lh);
                frame.rect_clipped(span_rect, 0.0, band_color, layout.text);

                if layout.gutter.w > 0.0 {
                    let stripe = Rect::new(layout.gutter.x, y, 3.0, lh);
                    frame.rect_clipped(stripe, 1.0, stripe_color, layout.gutter);
                }
            }
        }

        // 3. 2px 远端彩色光标竖线 + 收集名牌胶囊锚点。
        if let Some((caret_line_1, caret_col_1)) = presence.caret {
            let line = caret_line_1
                .saturating_sub(1)
                .min(line_count.saturating_sub(1));
            if doc.folds().is_hidden(line) {
                continue;
            }
            let row = doc.row_of(line);
            let y = layout.text.y + ((row as f64 - scroll) * f64::from(lh)) as f32;
            if y + lh < layout.text.y || y > layout.text.bottom() {
                continue;
            }

            let col_0 = caret_col_1.saturating_sub(1);
            let content = text.line_content(line);
            let visual_col = visual_column_at(content.slice().chars(), col_0, tab_width);
            let x = origin_x + visual_col as f32 * cell;

            let caret_rect = Rect::new(x, y, 2.0, lh);
            frame.rect_clipped(caret_rect, 0.5, peer_bg.alpha(opacity), layout.text);

            let label = app.pair.peer_pill_label(presence.peer);
            let flag_w = (frame.measure(Font::ui(app.fonts.ui_small), &label)
                + PEER_FLAG_PAD_X * 2.0)
                .ceil();
            anchors.push(PeerCaretAnchor {
                peer: presence.peer,
                line,
                caret_x: x,
                caret_y: y,
                flag_w,
            });
            anchor_meta.push((presence, opacity, label));
        }
    }

    // 4. 统一排布并绘制不重叠的悬浮圆角名牌胶囊。
    let placements = layout_peer_flags(&anchors, layout.text);
    for (placement, (presence, opacity, label)) in placements.into_iter().zip(anchor_meta) {
        let (peer_bg, peer_fg) = peer_colors(p, presence.peer);
        let bg = peer_bg.alpha(opacity);
        let fg = peer_fg.alpha(opacity);
        frame.rect_clipped(placement.rect, RADIUS_ROW, bg, layout.text);
        ui_text_small(
            frame,
            app,
            placement.rect.x + PEER_FLAG_PAD_X,
            placement.rect,
            &label,
            fg,
            placement.rect.intersect(layout.text),
        );
    }
}

/// 在编辑区竖向滚动条上绘制 Agent A / Agent B 的当前位置彩色刻度线（2.5px 高）。
pub(in crate::view) fn draw_pair_scrollbar_ticks(
    app: &App,
    frame: &mut Frame<'_>,
    index: usize,
    ruler: &Ruler,
) {
    if !app.pair_active() {
        return;
    }
    let Some(rel_path) = app.pair_doc_rel_path(index) else {
        return;
    };
    let Some(presences) = app.pair_presences() else {
        return;
    };

    let doc = &app.editor.documents[index];
    let line_count = doc.text().line_count();
    if line_count == 0 {
        return;
    }

    let p = &*app.palette;
    for presence in presences {
        if presence.active_file.as_deref() != Some(rel_path.as_path()) {
            continue;
        }
        let Some((line_1, _)) = presence.caret else {
            continue;
        };
        let line = line_1.saturating_sub(1).min(line_count.saturating_sub(1));
        let row = doc.row_of(line);
        let (color, _) = peer_colors(p, presence.peer);
        ruler.line(frame, row, color);
    }
}

/// 绘制 1.5px 宽的圆角跟随模式边框环，覆盖 `editor` 卡片边缘但不遮挡内部代码。
fn draw_follow_ring(frame: &mut Frame<'_>, editor: Rect, color: Color) {
    if editor.w <= 4.0 || editor.h <= 4.0 {
        return;
    }
    let inner = editor.inset(1.5, 1.5);
    let covered = frame.covered(inner, (RADIUS_ISLAND - 1.5).max(0.0));
    frame.rect_except(editor, RADIUS_ISLAND, color, covered);
}

/// 计算单行中第 `col_0`（0-based 字符列）对应的视觉等宽列数（正确处理制表符与宽字符）。
fn visual_column_at(chars: impl Iterator<Item = char>, col_0: usize, tab_width: usize) -> usize {
    let mut col = 0usize;
    for (i, ch) in chars.enumerate() {
        if i >= col_0 || ch == '\n' || ch == '\r' {
            break;
        }
        col += winc_core::text::char_cells(ch, col, tab_width);
    }
    col
}
