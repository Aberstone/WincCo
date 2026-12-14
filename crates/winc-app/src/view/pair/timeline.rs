//! Agent 结对实时时间线的虚拟化绘制（`O(log N + V)`）与三段轨道筛选器。
//!
//! 直接借用 `PairTaskTab::snapshot` 与 `PairTaskTab::timeline_cache`（零 `PairSnapshot` 克隆、
//! 零 `Vec<TimelineEntry>` 收集、零折行 `String` 分配），先按 `(text_w, ui_font_size)` 增量同步
//! 排版缓存，再通过 `partition_point` 在 `O(log N)` 内定位首条可见行，仅绘制视口内的 `V` 条事件。

use cpui_render::{Color, Font, Frame, Rect};
use winc_i18n::t;
use wincco_pair::{JumpLocation, PairPeer, PeerIntentKind, TimelineActor, TimelineEventKind};

use super::{HitLayer, draw_pill_tag, peer_colors, record_hit};
use crate::app::pair::{
    PairHit, PairTaskTab, PairTimelineFilter, TIMELINE_HEADER_BODY_GAP, TIMELINE_HEADER_H,
    TIMELINE_LINE_H, TIMELINE_ROW_PAD_Y,
};
use crate::layout::scrollbar_thumb;
use crate::theme::{RADIUS_ROW, SCROLLBAR_HIT};
use crate::view::*;

/// 绘制实时结对面板的时间线标题栏、未读「最新」按钮、三段筛选器与虚拟化事件列表。
pub(super) fn draw_live_timeline(
    app: &mut App,
    frame: &mut Frame<'_>,
    header: Rect,
    viewport: Rect,
    inset: f32,
    clip: Rect,
) {
    let title = t!("pair-col-timeline");
    let title_end = ui_text_small(
        frame,
        app,
        header.x + 2.0,
        header,
        title,
        app.palette.text_muted,
        clip,
    );

    let (filter, unread, pinned) =
        app.pair
            .active_tab()
            .map_or((PairTimelineFilter::All, 0, true), |t| {
                let st = t.timeline_state();
                (t.timeline_filter, st.unread, st.pinned_to_bottom)
            });

    // 暂停跟随且有未读时，在「时间线」标题右侧显示 22px 高的「最新 ⌄」按钮。
    if !pinned && unread > 0 {
        let lbl = t!("pair-btn-latest");
        let lw = (frame.measure(Font::ui(app.fonts.ui_small), lbl) + 26.0).ceil();
        let pill = Rect::new(
            title_end + 8.0,
            header.y + ((header.h - 22.0) / 2.0).round(),
            lw,
            22.0,
        );
        let (mx, my) = app.pair_mouse_position();
        let hov = pill.contains(mx, my);
        let bg = if hov {
            app.palette.accent
        } else {
            app.palette.accent_fill
        };
        frame.rect_clipped(pill, RADIUS_ROW, bg, header.intersect(clip));
        ui_text_small(
            frame,
            app,
            pill.x + 8.0,
            pill,
            lbl,
            app.palette.text_on_accent,
            header.intersect(clip),
        );
        icons::chevron(
            frame,
            (pill.right() - 10.0, pill.y + pill.h / 2.0),
            6.5,
            icons::Direction::Down,
            app.palette.text_on_accent,
            header.intersect(clip),
        );
        record_hit(
            app,
            HitLayer::Panel,
            pill.intersect(clip),
            PairHit::TimelineJumpLatest,
        );
    }

    // 标题行右侧三段筛选器 `controls::segment_track`（全部 | 思考主导 | 实际编辑）。
    draw_timeline_segment(app, frame, header, filter, clip);

    // 仅时间线标题下方保留 1px 细横线。
    frame.rect_clipped(
        Rect::new(header.x, header.bottom() - 1.0, header.w, 1.0),
        0.0,
        app.palette.separator,
        clip,
    );

    // 为右侧 12px 快速滚动条轨道预留恒定宽度，避免跨过溢出临界点时文本反复重新折行。
    let list_w = (viewport.w - SCROLLBAR_HIT - 2.0).max(80.0);
    let text_w = (list_w - inset).max(60.0);
    let ui_font_size = app.fonts.ui;
    let ui_font = Font::ui(ui_font_size);

    let (scroll, content_h, owner, is_empty) = {
        let Some(tab) = app.pair.active_tab_mut() else {
            return;
        };
        if tab.snapshot.is_none() {
            return;
        }
        tab.sync_timeline_layout(text_w, ui_font_size, |s| frame.measure(ui_font, s));
        tab.timeline_viewport = viewport;
        tab.reconcile_timeline_scroll();
        let owner = (tab.id << 2) | (PairTaskTab::filter_index(filter) as u64);
        let content_h = tab.timeline_content_h();
        let scroll = tab.timeline_state().scroll;
        let is_empty = tab.timeline_cache.rows_for(filter).is_empty();
        (scroll, content_h, owner, is_empty)
    };

    if is_empty {
        frame.within(viewport, |frame| {
            ui_text_small(
                frame,
                app,
                viewport.x + 2.0,
                Rect::new(viewport.x + 2.0, viewport.y + 10.0, viewport.w - 4.0, 20.0),
                t!("pair-timeline-empty"),
                app.palette.text_muted,
                viewport,
            );
        });
        let _ = app.scrollbar_look(ScrollArea::PairTimeline, owner, 0.0, None);
        return;
    }

    let (mx, my) = app.pair_mouse_position();
    let show_loc = viewport.w >= 360.0;
    let mut visible_hits: Vec<(Rect, JumpLocation)> = Vec::new();

    frame.within(viewport, |frame| {
        if let Some(tab) = app.pair.active_tab()
            && let Some(snap) = tab.snapshot.as_ref()
        {
            let filtered = tab.timeline_cache.rows_for(filter);
            let visible = filtered.visible_range(scroll, viewport.h);
            for row_meta in &filtered.as_slice()[visible] {
                let Some(entry) = snap.timeline.get(row_meta.entry_idx) else {
                    continue;
                };
                let Some(cached) = tab.timeline_cache.entry(row_meta.entry_idx) else {
                    continue;
                };
                let y = (viewport.y + row_meta.top_y - scroll).round();
                let row = Rect::new(viewport.x, y, list_w, cached.row_h);

                let clickable = entry.jump_target.is_some();
                if clickable && row.contains(mx, my) {
                    frame.rect_clipped(row, RADIUS_ROW, app.palette.hover, viewport);
                }

                // 上行（18px）：伙伴色点 + 名称 + 事件类别标签 + 可选文件位置。
                let top_row = Rect::new(
                    row.x + 4.0,
                    row.y + TIMELINE_ROW_PAD_Y,
                    (row.w - 8.0).max(40.0),
                    TIMELINE_HEADER_H,
                );
                let mut rx = top_row.x;
                let (actor_name, actor_col) = match entry.actor {
                    TimelineActor::Peer(PairPeer::AgentA) => (
                        snap.agent_a_name.as_str(),
                        peer_colors(app, PairPeer::AgentA).0,
                    ),
                    TimelineActor::Peer(PairPeer::AgentB) => (
                        snap.agent_b_name.as_str(),
                        peer_colors(app, PairPeer::AgentB).0,
                    ),
                    TimelineActor::User => (t!("pair-speaker-user"), app.palette.text),
                    TimelineActor::System => ("System", app.palette.text_muted),
                };
                frame.rect_clipped(
                    Rect::new(rx, top_row.y + 6.0, 6.0, 6.0),
                    3.0,
                    actor_col,
                    viewport,
                );
                rx += 11.0;
                rx = ui_text_small(frame, app, rx, top_row, actor_name, actor_col, viewport) + 6.0;

                let (tag, tag_bg, tag_fg) = timeline_tag(&app.palette, &entry.kind);
                rx = draw_pill_tag(
                    app,
                    frame,
                    rx,
                    top_row.y + 1.0,
                    16.0,
                    tag,
                    tag_bg,
                    tag_fg,
                    viewport,
                ) + 6.0;

                if show_loc && let Some(loc_text) = cached.jump_label.as_deref() {
                    let avail_loc = (top_row.right() - rx).max(0.0);
                    if avail_loc >= 48.0 {
                        let shown = ellipsize(frame, loc_text, app.fonts.ui_small, avail_loc);
                        let lw = frame.measure(Font::ui(app.fonts.ui_small), &shown);
                        ui_text_small(
                            frame,
                            app,
                            (top_row.right() - lw).max(rx),
                            top_row,
                            &shown,
                            app.palette.text_dim,
                            viewport,
                        );
                    }
                }

                // 下行（13px 正文，19px 行距，直接借用缓存字节切片零拷贝绘制）。
                let mut ly = top_row.bottom() + TIMELINE_HEADER_BODY_GAP;
                for range in &cached.line_ranges {
                    let line = entry.content.get(range.clone()).unwrap_or("");
                    let lrect =
                        Rect::new(row.x + 15.0, ly, (row.w - 19.0).max(20.0), TIMELINE_LINE_H);
                    ui_text(frame, app, lrect.x, lrect, line, app.palette.text, viewport);
                    ly += TIMELINE_LINE_H;
                }

                if let Some(jump) = &entry.jump_target {
                    visible_hits.push((row.intersect(viewport), jump.clone()));
                }
            }
        }

        // 原生快速滚动条（`ScrollArea::PairTimeline`，溢出时静止也可见，R3 6px 滑块）。
        if let Some(thumb) = scrollbar_thumb(viewport, scroll, content_h) {
            let look = app.scrollbar_look(ScrollArea::PairTimeline, owner, scroll, Some(viewport));
            let color = ThumbLook {
                opacity: 1.0,
                heat: look.heat,
            }
            .color(app.palette.scrollbar, app.palette.scrollbar_active);
            frame.rect_clipped(thumb, thumb.w / 2.0, color, viewport);
        } else {
            let _ = app.scrollbar_look(ScrollArea::PairTimeline, owner, 0.0, None);
        }
    });

    for (hit_rect, jump) in visible_hits {
        record_hit(app, HitLayer::Panel, hit_rect, PairHit::Jump(jump));
    }
}

fn draw_timeline_segment(
    app: &mut App,
    frame: &mut Frame<'_>,
    header: Rect,
    current: PairTimelineFilter,
    clip: Rect,
) {
    let items = [
        (PairTimelineFilter::All, t!("pair-filter-all")),
        (PairTimelineFilter::Thought, t!("pair-track-thought")),
        (PairTimelineFilter::Edit, t!("pair-filter-edit")),
    ];
    let pad = 2.0;
    let h = 24.0;
    let widths: [f32; 3] = std::array::from_fn(|i| {
        (frame.measure(Font::ui(app.fonts.ui_small), items[i].1) + 14.0).ceil()
    });
    let total_w = widths.iter().sum::<f32>() + 2.0 * pad;
    let track = Rect::new(
        header.right() - total_w,
        header.y + ((header.h - h) / 2.0).round(),
        total_w,
        h,
    );
    let selected = items.iter().position(|(f, _)| *f == current).unwrap_or(0);
    let mut sx = track.x + pad;
    let mut pill = Rect::new(sx, track.y + pad, widths[0], h - 2.0 * pad);
    let mut rects = [Rect::default(); 3];
    for (i, w) in widths.iter().enumerate() {
        rects[i] = Rect::new(sx, track.y + pad, *w, h - 2.0 * pad);
        if i == selected {
            pill = rects[i];
        }
        sx += *w;
    }
    controls::segment_track(
        frame,
        &app.palette,
        track,
        app.palette.editor_bg,
        Some(pill),
        clip,
    );

    let (mx, my) = app.pair_mouse_position();
    for (i, (filter, label)) in items.into_iter().enumerate() {
        let r = rects[i];
        let is_sel = i == selected;
        let hov = r.contains(mx, my);
        let col = if is_sel || hov {
            app.palette.text
        } else {
            app.palette.text_muted
        };
        let lw = frame.measure(Font::ui(app.fonts.ui_small), label);
        ui_text_small(
            frame,
            app,
            r.x + ((r.w - lw) / 2.0).max(2.0),
            r,
            label,
            col,
            clip,
        );
        record_hit(
            app,
            HitLayer::Panel,
            r.intersect(clip),
            PairHit::SetTimelineFilter(filter),
        );
    }
}

fn timeline_tag(
    p: &crate::theme::Palette,
    kind: &TimelineEventKind,
) -> (&'static str, Color, Color) {
    match kind {
        TimelineEventKind::ThoughtUpdate {
            intent: Some(PeerIntentKind::Proposal),
        } => (t!("pair-tag-proposal"), p.selected_inactive, p.accent),
        TimelineEventKind::ThoughtUpdate {
            intent: Some(PeerIntentKind::Counterexample),
        } => (
            t!("pair-tag-counterexample"),
            p.selected_inactive,
            p.warning,
        ),
        TimelineEventKind::ThoughtUpdate {
            intent: Some(PeerIntentKind::Contract),
        } => (t!("pair-tag-contract"), p.selected_inactive, p.git_added),
        TimelineEventKind::ThoughtUpdate { .. } => {
            (t!("pair-track-thought"), p.selected_inactive, p.text_muted)
        }
        TimelineEventKind::PeerSteerRelayed { .. } | TimelineEventKind::RelaySuppressed { .. } => {
            (t!("pair-tag-relay"), p.selected_inactive, p.text_muted)
        }
        TimelineEventKind::CodeEdit { .. } | TimelineEventKind::ToolCall { .. } => {
            (t!("pair-tag-edit"), p.selected_inactive, p.git_modified)
        }
        TimelineEventKind::UserPrompt => (t!("pair-tag-user"), p.selected_inactive, p.text),
        TimelineEventKind::SelectionSupplement { .. } => {
            (t!("pair-tag-selection"), p.selected_inactive, p.accent)
        }
        TimelineEventKind::TurnFinished { .. } => {
            (t!("pair-tag-relay"), p.selected_inactive, p.text_dim)
        }
        TimelineEventKind::Error => (t!("pair-tag-error"), p.selected_inactive, p.error),
    }
}
