//! 侧栏「Agent 结对」视图绘制：
//! - 空闲/配置态：Winc 原生导航列表（「结对任务」草稿与活跃会话入口 + 「Agent 员工」花名册与 5 小时短配额 + `+ 招募 Agent 员工`）；
//! - 结对运行态：任务栏 + 双轨可点筛选（「思考主导」/「实际编辑」，显示员工真实姓名与徽章色点）+
//!   统一时间线 + 底部 `R10 group_bg` 选区补充框（分段按钮显示员工真实姓名）。

use cpui_render::{Color, Font, Frame, Rect};
use winc_i18n::t;
use wincco_pair::{
    PairPeer, PairSessionState, PeerIntentKind, TargetPeer, TimelineActor, TimelineEntry,
    TimelineEventKind,
};

use super::{
    draw_employee_badge, draw_pair_button, draw_pair_input, draw_pair_tab_icon, peer_colors,
};
use crate::app::App;
use crate::app::pair::{
    PairBusy, PairFieldId, PairHit, PairMainPage, PairSnapshot, PairTimelineFilter,
};
use crate::layout::pair::{PAIR_BUTTON_H, PAIR_FIELD_H, layout_pair_sidebar};
use crate::theme::{RADIUS_ROW, RADIUS_TAB};
use crate::view::{center, ellipsize, icons, ui_text, ui_text_small};

/// 侧栏「Agent 结对」主绘制入口（在 `view::workspace::sidebar::draw_sidebar` 内调用）。
pub(in crate::view) fn draw_pair_sidebar(app: &mut App, frame: &mut Frame<'_>) {
    let area = app.layout.tree;
    if area.w <= 16.0 || area.h <= 16.0 {
        return;
    }

    if app.pair.is_active()
        && app.pair.main_page == PairMainPage::Editor
        && let Some(snap) = app.pair.snapshot.clone()
    {
        draw_running_sidebar(app, frame, area, &snap);
        return;
    }

    draw_hub_sidebar(app, frame, area);
}

/// 空闲或主编辑岛正在配置时的侧栏导航（`结对任务` + `Agent 员工` + `+ 招募 Agent 员工`）。
fn draw_hub_sidebar(app: &mut App, frame: &mut Frame<'_>, area: Rect) {
    app.pair_ensure_roster();
    app.pair.timeline_viewport = area;

    let pad = 8.0;
    let x = area.x + pad;
    let w = (area.w - pad * 2.0).max(0.0);
    let start_y = area.y + 4.0 - app.pair.timeline_scroll;
    let mut y = start_y;

    // 1. 分组标题：「结对任务」+ 右侧 `+` 按钮
    y = draw_sidebar_section_header(
        app,
        frame,
        Rect::new(x, y, w, 30.0),
        t!("pair-sidebar-tasks"),
        area,
        PairHit::OpenMainPage(PairMainPage::Create),
    );

    // 若后台存在运行中/待交付会话，顶部提供一键返回入口
    if let Some(snap) = app.pair.snapshot.clone() {
        let row = Rect::new(x, y, w, 44.0);
        let (mx, my) = app.pair_mouse_position();
        if row.contains(mx, my) {
            frame.rect_clipped(row, RADIUS_TAB, app.palette.hover, area);
        }
        draw_pair_tab_icon(
            frame,
            (row.x + 17.0, row.y + 18.0),
            0.9,
            app.palette.accent,
            area,
        );
        let title_rect = Rect::new(row.x + 34.0, row.y + 5.0, (row.w - 42.0).max(20.0), 18.0);
        let sub_rect = Rect::new(row.x + 34.0, row.y + 23.0, (row.w - 42.0).max(20.0), 16.0);
        let title = ellipsize(frame, &snap.target_branch, app.fonts.ui, title_rect.w);
        ui_text(
            frame,
            app,
            title_rect.x,
            title_rect,
            &title,
            app.palette.text,
            title_rect.intersect(area),
        );
        let status = match snap.state {
            PairSessionState::Active => t!("pair-status-active"),
            PairSessionState::Finishing => t!("pair-status-finishing"),
            PairSessionState::ReadyForDelivery => t!("pair-status-ready"),
        };
        ui_text_small(
            frame,
            app,
            sub_rect.x,
            sub_rect,
            status,
            app.palette.accent,
            sub_rect.intersect(area),
        );
        app.pair
            .push_hit(row.intersect(area), PairHit::ReturnToLivePair);
        y += row.h + 2.0;
    }

    // 当前结对草稿行
    {
        let row = Rect::new(x, y, w, 34.0);
        let selected = app.pair.main_page == PairMainPage::Create;
        let (mx, my) = app.pair_mouse_position();
        let bg = if selected {
            Some(app.palette.selected_inactive)
        } else if row.contains(mx, my) {
            Some(app.palette.hover)
        } else {
            None
        };
        if let Some(bg) = bg {
            frame.rect_clipped(row, RADIUS_TAB, bg, area);
        }
        icons::document(
            frame,
            (row.x + 10.0, row.y + 10.0),
            (11.0, 13.0),
            app.palette.text_muted,
            area,
        );
        let draft_tag = t!("pair-sidebar-draft");
        let tag_w = frame.measure(Font::ui(app.fonts.ui_small), draft_tag);
        ui_text_small(
            frame,
            app,
            row.right() - 8.0 - tag_w,
            row,
            draft_tag,
            app.palette.text_muted,
            area,
        );
        let title_avail = (row.w - 38.0 - tag_w - 8.0).max(24.0);
        let draft_title = app.pair.draft_title();
        let shown = ellipsize(frame, &draft_title, app.fonts.ui, title_avail);
        ui_text(
            frame,
            app,
            row.x + 30.0,
            row,
            &shown,
            app.palette.text,
            area,
        );
        app.pair.push_hit(
            row.intersect(area),
            PairHit::OpenMainPage(PairMainPage::Create),
        );
        y += row.h + 10.0;
    }

    // 2. 分组标题：「Agent 员工」+ 右侧 `+` 按钮
    y = draw_sidebar_section_header(
        app,
        frame,
        Rect::new(x, y, w, 30.0),
        t!("pair-tab-employees"),
        area,
        PairHit::StartRecruit(None),
    );

    // 3. 员工列表（20×20 R6 徽章 + 两行名称/模型 + 右侧等宽短额度，无进度条）
    let roster = app.pair.roster.clone();
    let editing_id = app.pair.employee_draft.editing_id.clone();
    let on_emp_page = app.pair.main_page == PairMainPage::Employee;
    for emp in &roster {
        let row = Rect::new(x, y, w, 46.0);
        let selected = on_emp_page && editing_id.as_deref() == Some(emp.id.as_str());
        let (mx, my) = app.pair_mouse_position();
        let bg = if selected {
            Some(app.palette.selected_inactive)
        } else if row.contains(mx, my) {
            Some(app.palette.hover)
        } else {
            None
        };
        if let Some(bg) = bg {
            frame.rect_clipped(row, RADIUS_TAB, bg, area);
        }

        let cy = row.y + row.h / 2.0;
        let badge_size = 22.0;
        let badge_rect = Rect::new(
            row.x + 8.0,
            (cy - badge_size / 2.0).round(),
            badge_size,
            badge_size,
        );
        draw_employee_badge(
            app,
            frame,
            badge_rect,
            emp.badge_index,
            &emp.initial(),
            area,
        );

        let block_top = (cy - 17.0).round();
        let (quota_text, quota_warn) = app.pair.short_quota_summary(emp);
        let quota_w = if quota_text.is_empty() {
            0.0
        } else {
            frame.measure(Font::ui(app.fonts.ui_small), &quota_text) + 8.0
        };
        if !quota_text.is_empty() {
            let qc = if quota_warn {
                app.palette.warning
            } else {
                app.palette.text_muted
            };
            let qx = row.right() - 8.0 - (quota_w - 8.0);
            ui_text_small(
                frame,
                app,
                qx,
                Rect::new(qx, block_top, quota_w, 18.0),
                &quota_text,
                qc,
                area,
            );
        }

        let tx = badge_rect.right() + 10.0;
        let top_avail = (row.right() - 8.0 - quota_w - tx).max(32.0);
        let bot_avail = (row.right() - 8.0 - tx).max(32.0);
        let name_shown = ellipsize(frame, emp.display_name(), app.fonts.ui, top_avail);
        ui_text(
            frame,
            app,
            tx,
            Rect::new(tx, block_top, top_avail, 18.0),
            &name_shown,
            app.palette.text,
            area,
        );
        let model_sub = app
            .pair
            .model_display_name(emp.harness, emp.model.as_deref());
        let sub_shown = ellipsize(frame, &model_sub, app.fonts.ui_small, bot_avail);
        ui_text_small(
            frame,
            app,
            tx,
            Rect::new(tx, block_top + 19.0, bot_avail, 15.0),
            &sub_shown,
            app.palette.text_muted,
            area,
        );

        app.pair
            .push_hit(row.intersect(area), PairHit::SelectEmployee(emp.id.clone()));
        y += row.h + 2.0;
    }

    // 4. 底部「+ 招募 Agent 员工」导航项
    y += 2.0;
    let recruit_row = Rect::new(x, y, w, 34.0);
    let recruit_selected = on_emp_page && editing_id.is_none();
    let (mx, my) = app.pair_mouse_position();
    if recruit_selected {
        frame.rect_clipped(recruit_row, RADIUS_TAB, app.palette.selected_inactive, area);
    } else if recruit_row.contains(mx, my) {
        frame.rect_clipped(recruit_row, RADIUS_TAB, app.palette.hover, area);
    }
    icons::plus(
        frame,
        (recruit_row.x + 17.0, recruit_row.y + recruit_row.h / 2.0),
        7.5,
        app.palette.text_muted,
        area,
    );
    ui_text_small(
        frame,
        app,
        recruit_row.x + 32.0,
        recruit_row,
        t!("pair-title-recruit"),
        if recruit_selected {
            app.palette.text
        } else {
            app.palette.text_muted
        },
        area,
    );
    app.pair
        .push_hit(recruit_row.intersect(area), PairHit::StartRecruit(None));
    y += recruit_row.h + 14.0;

    app.pair.timeline_content_h = (y - start_y + 8.0).max(0.0);
}

/// 绘制侧栏分组小标题与右侧 `+` 图标按钮，返回下一行起始纵坐标。
fn draw_sidebar_section_header(
    app: &mut App,
    frame: &mut Frame<'_>,
    rect: Rect,
    title: &str,
    clip: Rect,
    plus_hit: PairHit,
) -> f32 {
    ui_text_small(
        frame,
        app,
        rect.x + 6.0,
        rect,
        title,
        app.palette.text_muted,
        clip,
    );
    let plus_rect = Rect::new(rect.right() - 24.0, rect.y + 3.0, 24.0, 24.0);
    let (mx, my) = app.pair_mouse_position();
    if plus_rect.contains(mx, my) {
        frame.rect_clipped(plus_rect, RADIUS_ROW, app.palette.hover, clip);
    }
    icons::plus(
        frame,
        center(plus_rect),
        7.5,
        if plus_rect.contains(mx, my) {
            app.palette.text
        } else {
            app.palette.text_muted
        },
        clip,
    );
    app.pair.push_hit(plus_rect.intersect(clip), plus_hit);
    rect.bottom() + 2.0
}

/// 第二阶段：活跃结对会话侧栏（顶部状态/操作 + 双轨筛选 + 统一时间线 + 底部选区补充框）。
fn draw_running_sidebar(app: &mut App, frame: &mut Frame<'_>, area: Rect, snap: &PairSnapshot) {
    let selection = app.pair_active_selection();
    let sections = layout_pair_sidebar(area, selection.is_some());

    draw_active_header(app, frame, sections.header, area, snap);
    draw_dual_track_strip(app, frame, sections.tracks, area, snap);
    draw_timeline(app, frame, sections.timeline, area, snap);
    draw_composer(app, frame, sections.composer, area, selection.as_ref());
}

fn draw_active_header(
    app: &mut App,
    frame: &mut Frame<'_>,
    rect: Rect,
    clip: Rect,
    snap: &PairSnapshot,
) {
    let p = &*app.palette;
    let status_text = match snap.state {
        PairSessionState::Active => t!("pair-status-active"),
        PairSessionState::Finishing => t!("pair-status-finishing"),
        PairSessionState::ReadyForDelivery => t!("pair-status-ready"),
    };
    let status_color = match snap.state {
        PairSessionState::ReadyForDelivery => p.git_added,
        PairSessionState::Finishing => p.warning,
        PairSessionState::Active => p.accent,
    };

    let top = Rect::new(rect.x, rect.y, rect.w, 22.0);
    let status_w = frame.measure(Font::ui(app.fonts.ui_small), status_text) + 12.0;
    let branch_avail = (top.w - status_w - 6.0).max(40.0);
    let branch = ellipsize(frame, &snap.target_branch, app.fonts.ui, branch_avail);
    ui_text(frame, app, top.x, top, &branch, p.text, top.intersect(clip));
    ui_text_small(
        frame,
        app,
        top.right() - status_w + 6.0,
        top,
        status_text,
        status_color,
        top.intersect(clip),
    );

    let btn_y = rect.y + 30.0;
    let busy = app.pair.busy.is_some();
    let finish_label = if app.pair.busy == Some(PairBusy::Finishing) {
        t!("pair-btn-finishing")
    } else {
        t!("pair-btn-finish")
    };
    let abort_label = t!("pair-btn-abort");
    let abort_w = (frame.measure(Font::ui(app.fonts.ui_small), abort_label) + 16.0).ceil();
    let finish_w = (rect.w - abort_w - 6.0).max(70.0);

    draw_pair_button(
        app,
        frame,
        Rect::new(rect.x, btn_y, finish_w, PAIR_BUTTON_H),
        finish_label,
        true,
        busy,
        clip,
        PairHit::RequestFinish,
    );
    draw_pair_button(
        app,
        frame,
        Rect::new(rect.x + finish_w + 6.0, btn_y, abort_w, PAIR_BUTTON_H),
        abort_label,
        false,
        busy,
        clip,
        PairHit::AbortSession,
    );
}

/// 双轨可点击筛选条（显示员工真实姓名 + 7px 徽章色点，点击按轨道筛选下方时间线）。
fn draw_dual_track_strip(
    app: &mut App,
    frame: &mut Frame<'_>,
    rect: Rect,
    clip: Rect,
    snap: &PairSnapshot,
) {
    let thought_row = Rect::new(rect.x, rect.y, rect.w, 27.0);
    let edit_row = Rect::new(rect.x, rect.y + 29.0, rect.w, 27.0);
    let (mx, my) = app.pair_mouse_position();

    // 1. 思考主导轨（点击筛选/取消筛选思考事件）
    let thought_on = app.pair.timeline_filter == PairTimelineFilter::Thought;
    if thought_on {
        frame.rect_clipped(thought_row, RADIUS_ROW, app.palette.selected_inactive, clip);
    } else if thought_row.contains(mx, my) {
        frame.rect_clipped(thought_row, RADIUS_ROW, app.palette.hover, clip);
    }
    ui_text_small(
        frame,
        app,
        thought_row.x + 6.0,
        thought_row,
        t!("pair-track-thought"),
        app.palette.text_muted,
        thought_row.intersect(clip),
    );
    let active_thoughts: Vec<PairPeer> = snap
        .dual_track
        .thought_track
        .iter()
        .filter(|a| a.active)
        .map(|a| a.peer)
        .collect();
    draw_track_peer_list(app, frame, thought_row, &active_thoughts, clip);
    app.pair.push_hit(
        thought_row.intersect(clip),
        PairHit::ToggleTimelineFilter(PairTimelineFilter::Thought),
    );

    // 2. 实际编辑轨（点击筛选/取消筛选编辑与冲突事件）
    let edit_on = app.pair.timeline_filter == PairTimelineFilter::Edit;
    if edit_on {
        frame.rect_clipped(edit_row, RADIUS_ROW, app.palette.selected_inactive, clip);
    } else if edit_row.contains(mx, my) {
        frame.rect_clipped(edit_row, RADIUS_ROW, app.palette.hover, clip);
    }
    ui_text_small(
        frame,
        app,
        edit_row.x + 6.0,
        edit_row,
        t!("pair-track-edit"),
        app.palette.text_muted,
        edit_row.intersect(clip),
    );
    let active_edits: Vec<PairPeer> = snap
        .dual_track
        .edit_track
        .iter()
        .filter(|a| a.active)
        .map(|a| a.peer)
        .collect();
    draw_track_peer_list(app, frame, edit_row, &active_edits, clip);
    app.pair.push_hit(
        edit_row.intersect(clip),
        PairHit::ToggleTimelineFilter(PairTimelineFilter::Edit),
    );
}

/// 在双轨行右侧渲染活跃员工的 `7px` 徽章色点 + 真实姓名（空时显示「待命」）。
fn draw_track_peer_list(
    app: &App,
    frame: &mut Frame<'_>,
    row: Rect,
    peers: &[PairPeer],
    clip: Rect,
) {
    if peers.is_empty() {
        let idle = t!("pair-track-idle");
        let w = frame.measure(Font::ui(app.fonts.ui_small), idle);
        ui_text_small(
            frame,
            app,
            row.right() - 6.0 - w,
            row,
            idle,
            app.palette.text_dim,
            row.intersect(clip),
        );
        return;
    }
    let mut right = row.right() - 6.0;
    for &peer in peers.iter().rev() {
        let name = app.pair.peer_display_name(peer);
        let nw = frame.measure(Font::ui(app.fonts.ui_small), &name);
        let item_w = nw + 12.0;
        let x = right - item_w;
        if x < row.x + 76.0 {
            break;
        }
        let (dot_color, _) = peer_colors(app, peer);
        let dot = Rect::new(x, row.y + (row.h - 7.0) / 2.0, 7.0, 7.0);
        frame.rect_clipped(dot, 3.5, dot_color, clip);
        ui_text_small(
            frame,
            app,
            dot.right() + 5.0,
            row,
            &name,
            app.palette.text,
            row.intersect(clip),
        );
        right = x - 10.0;
    }
}

fn draw_timeline(
    app: &mut App,
    frame: &mut Frame<'_>,
    rect: Rect,
    clip: Rect,
    snap: &PairSnapshot,
) {
    let view = rect.intersect(clip);
    app.pair.timeline_viewport = view;
    if view.h <= 8.0 {
        return;
    }

    frame.rect_clipped(
        Rect::new(view.x, view.y, view.w, 1.0),
        0.0,
        app.palette.separator,
        view,
    );

    let filtered: Vec<&TimelineEntry> = snap
        .timeline
        .iter()
        .filter(|e| app.pair.matches_timeline_filter(&e.kind))
        .collect();

    if filtered.is_empty() {
        app.pair.timeline_content_h = 0.0;
        ui_text_small(
            frame,
            app,
            view.x + 4.0,
            Rect::new(view.x + 4.0, view.y + 12.0, view.w - 8.0, 20.0),
            t!("pair-timeline-empty"),
            app.palette.text_dim,
            view,
        );
        return;
    }

    let mut y = view.y + 6.0 - app.pair.timeline_scroll;
    let start_y = y;
    let (mx, my) = app.pair_mouse_position();

    for entry in &filtered {
        let has_loc = entry.jump_target.is_some();
        let card_h = if has_loc { 58.0 } else { 44.0 };
        let card = Rect::new(view.x, y, view.w, card_h);
        y += card_h + 4.0;

        if card.bottom() < view.y || card.y > view.bottom() {
            continue;
        }

        let is_conflict = matches!(entry.kind, TimelineEventKind::SyncConflict { .. });
        let is_error = matches!(entry.kind, TimelineEventKind::Error);
        let clickable = entry.jump_target.is_some() || is_conflict;
        let hovered = clickable && card.contains(mx, my);
        let p = &*app.palette;

        if hovered {
            frame.rect_clipped(card, RADIUS_ROW, p.hover, view);
        } else if is_conflict {
            frame.rect_clipped(card, RADIUS_ROW, p.git_conflict.alpha(0.14), view);
        }

        // 第一行：员工徽章色点 + 真实姓名 + 事件标签
        let top = Rect::new(card.x + 6.0, card.y + 4.0, card.w - 12.0, 18.0);
        let (speaker, dot_color) = timeline_speaker(app, entry);
        let mut sx = top.x;
        if let Some(c) = dot_color {
            let dot = Rect::new(sx, top.y + 5.5, 7.0, 7.0);
            frame.rect_clipped(dot, 3.5, c, view);
            sx = dot.right() + 6.0;
        }
        let sp_w = frame.measure(Font::ui(app.fonts.ui_small), &speaker);
        ui_text_small(frame, app, sx, top, &speaker, p.text, top.intersect(view));
        let tag_label = timeline_tag_label(&entry.kind);
        let tag_color = if is_conflict {
            p.git_conflict
        } else if is_error {
            p.error
        } else {
            p.text_muted
        };
        ui_text_small(
            frame,
            app,
            sx + sp_w + 6.0,
            top,
            tag_label,
            tag_color,
            top.intersect(view),
        );

        // 第二行：摘要正文
        let body = Rect::new(card.x + 6.0, card.y + 23.0, card.w - 12.0, 18.0);
        let summary = ellipsize(frame, &entry.content, app.fonts.ui_small, body.w);
        ui_text_small(
            frame,
            app,
            body.x,
            body,
            &summary,
            if is_error { p.error } else { p.text_muted },
            body.intersect(view),
        );

        // 第三行：可跳转的文件与行号
        if let Some(jump) = &entry.jump_target {
            let loc_row = Rect::new(card.x + 6.0, card.y + 40.0, card.w - 12.0, 15.0);
            let loc_text = format!("{}:{}", jump.rel_path.display(), jump.line);
            let shown = ellipsize(frame, &loc_text, app.fonts.ui_small, loc_row.w);
            ui_text_small(
                frame,
                app,
                loc_row.x,
                loc_row,
                &shown,
                p.text_dim,
                loc_row.intersect(view),
            );
        }

        if let TimelineEventKind::SyncConflict { rel_path } = &entry.kind {
            app.pair.push_hit(
                card.intersect(view),
                PairHit::OpenConflict(rel_path.clone()),
            );
        } else if let Some(jump) = &entry.jump_target {
            app.pair
                .push_hit(card.intersect(view), PairHit::Jump(jump.clone()));
        }
    }

    app.pair.timeline_content_h = (y - start_y + 8.0).max(0.0);
}

fn timeline_speaker(app: &App, entry: &TimelineEntry) -> (String, Option<Color>) {
    match entry.actor {
        TimelineActor::Peer(peer) => {
            let (bg, _) = peer_colors(app, peer);
            (app.pair.peer_display_name(peer), Some(bg))
        }
        TimelineActor::User => (t!("pair-speaker-user").to_owned(), None),
        TimelineActor::System => ("Winc".to_owned(), None),
    }
}

fn timeline_tag_label(kind: &TimelineEventKind) -> &'static str {
    match kind {
        TimelineEventKind::UserPrompt => t!("pair-tag-user"),
        TimelineEventKind::SelectionSupplement { .. } => t!("pair-tag-selection"),
        TimelineEventKind::ThoughtUpdate {
            intent: Some(PeerIntentKind::Proposal),
        } => t!("pair-tag-proposal"),
        TimelineEventKind::ThoughtUpdate {
            intent: Some(PeerIntentKind::Counterexample),
        } => t!("pair-tag-counterexample"),
        TimelineEventKind::ThoughtUpdate {
            intent: Some(PeerIntentKind::Contract),
        } => t!("pair-tag-contract"),
        TimelineEventKind::ThoughtUpdate { .. } => t!("pair-track-thought"),
        TimelineEventKind::PeerSteerRelayed { .. } => t!("pair-tag-relay"),
        TimelineEventKind::CodeEdit { .. } => t!("pair-tag-edit"),
        TimelineEventKind::SyncConflict { .. } => t!("pair-tag-conflict"),
        TimelineEventKind::Error => t!("pair-tag-error"),
        TimelineEventKind::RelaySuppressed { .. }
        | TimelineEventKind::ToolCall { .. }
        | TimelineEventKind::TurnFinished { .. } => t!("pair-tag-relay"),
    }
}

/// 底部 `R10 group_bg` 补充指令框：支持选区标签与 `[双方 | 员工A姓名 | 员工B姓名]` 分段控件。
fn draw_composer(
    app: &mut App,
    frame: &mut Frame<'_>,
    rect: Rect,
    clip: Rect,
    selection: Option<&wincco_pair::SelectionContext>,
) {
    let box_rect = rect.intersect(clip);
    if box_rect.h < 40.0 {
        return;
    }
    frame.rect_clipped(rect, 10.0, app.palette.group_bg, clip);

    let inner = rect.inset(8.0, 6.0);
    let mut y = inner.y;

    if let Some(sel) = selection {
        let sel_text = format!(
            "{}:{}-{}",
            sel.rel_path.display(),
            sel.start_line,
            sel.end_line
        );
        let sel_row = Rect::new(inner.x, y, inner.w, 18.0);
        let shown = ellipsize(frame, &sel_text, app.fonts.ui_small, sel_row.w);
        ui_text_small(
            frame,
            app,
            sel_row.x,
            sel_row,
            &shown,
            app.palette.accent,
            sel_row.intersect(clip),
        );
        y += 22.0;
    }

    // 输入框 + 发送按钮
    let send_label = t!("pair-composer-send");
    let send_w = (frame.measure(Font::ui(app.fonts.ui_small), send_label) + 16.0).ceil();
    let input_w = (inner.w - send_w - 6.0).max(60.0);
    let input_rect = Rect::new(inner.x, y, input_w, PAIR_FIELD_H);
    let base = app.palette.editor_bg;
    draw_pair_input(
        app,
        frame,
        input_rect,
        base,
        PairFieldId::Composer,
        t!("pair-composer-placeholder"),
        false,
        clip,
    );
    draw_pair_button(
        app,
        frame,
        Rect::new(input_rect.right() + 6.0, y, send_w, PAIR_FIELD_H),
        send_label,
        false,
        false,
        clip,
        PairHit::SendComposer,
    );
    y += PAIR_FIELD_H + 6.0;

    // 底部目标分段控件：[双方 | 员工A姓名 | 员工B姓名]
    let name_a = app.pair.peer_display_name(PairPeer::AgentA);
    let name_b = app.pair.peer_display_name(PairPeer::AgentB);
    let seg_track = Rect::new(inner.x, y, inner.w, 26.0);
    frame.rect_clipped(seg_track, RADIUS_TAB, app.palette.hover, clip);
    let seg_inner = seg_track.inset(2.0, 2.0);
    let seg_w = ((seg_inner.w - 4.0) / 3.0).floor().max(24.0);
    let targets = [
        (TargetPeer::Both, t!("pair-target-both").to_owned()),
        (TargetPeer::AgentA, name_a),
        (TargetPeer::AgentB, name_b),
    ];
    for (idx, (target, label)) in targets.into_iter().enumerate() {
        let r = Rect::new(
            seg_inner.x + idx as f32 * (seg_w + 2.0),
            seg_inner.y,
            seg_w,
            seg_inner.h,
        );
        let active = app.pair.composer_target == target;
        let (mx, my) = app.pair_mouse_position();
        if active {
            frame.rect_clipped(r, RADIUS_ROW, app.palette.selected_inactive, clip);
        } else if r.contains(mx, my) {
            frame.rect_clipped(r, RADIUS_ROW, app.palette.hover, clip);
        }
        let shown = ellipsize(frame, &label, app.fonts.ui_small, (r.w - 8.0).max(8.0));
        let tw = frame.measure(Font::ui(app.fonts.ui_small), &shown);
        ui_text_small(
            frame,
            app,
            r.x + ((r.w - tw) / 2.0).max(4.0),
            r,
            &shown,
            if active {
                app.palette.text
            } else {
                app.palette.text_muted
            },
            r.intersect(clip),
        );
        app.pair
            .push_hit(r.intersect(clip), PairHit::SetTarget(target));
    }
}
