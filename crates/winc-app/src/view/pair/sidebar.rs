//! 侧栏「结对（`SidebarView::Pair`）」视图绘制：
//! - 无活跃会话时：展示内联「创建结对」卡片（主仓库与基线信息、需求、Agent A/B 切换、目标分支、验证命令与主按钮）；
//! - 活跃会话时：展示顶部状态栏（「完成开发」「中止结对」）、双轨实时状态条（「思考主导」与「实际编辑」）、
//!   可滚动统一时间线（点击带位置的卡片或同步冲突直跳 `dev-worktree/`）以及底部选区补充输入框。

use cpui_render::{Color, Font, Frame, Rect};
use winc_i18n::t;
use wincco_pair::{
    PairPeer, PairSessionState, PeerIntentKind, TargetPeer, TimelineActor, TimelineEntry,
    TimelineEventKind,
};

use super::{draw_pair_button, draw_pair_input, draw_pill_tag, peer_colors};
use crate::app::App;
use crate::app::pair::{PairBusy, PairFieldId, PairHit};
use crate::layout::pair::{PAIR_BUTTON_H, PAIR_FIELD_H, layout_pair_sidebar};
use crate::theme::RADIUS_ROW;
use crate::view::{ellipsize, ui_text, ui_text_small};

/// 绘制侧栏「结对」视图内容（位于第二行上下文栏之下）。
pub(in crate::view) fn draw_pair_sidebar(app: &mut App, frame: &mut Frame<'_>) {
    let area = app.layout.tree;
    if area.w <= 0.0 || area.h <= 0.0 {
        return;
    }

    if app.pair.is_active() {
        draw_active_pair_sidebar(app, frame, area);
    } else {
        draw_starter_sidebar(app, frame, area);
    }
}

/// 无活跃会话时在侧栏内展示的第一阶段「创建结对」卡片。
fn draw_starter_sidebar(app: &mut App, frame: &mut Frame<'_>, area: Rect) {
    let clip = area;
    let pad = 10.0;
    let x = area.x + pad;
    let w = (area.w - pad * 2.0).max(0.0);
    let mut y = area.y + 8.0;

    let title_row = Rect::new(x, y, w, 22.0);
    ui_text(
        frame,
        app,
        x,
        title_row,
        t!("pair-title-create"),
        app.palette.text,
        clip,
    );
    y = title_row.bottom() + 6.0;

    // 主仓库与基线分支/提交摘要。
    let repo_row = Rect::new(x, y, w, 20.0);
    let repo_text = match app.pair_repo_summary() {
        Some((repo, base)) => t!("pair-repo-info", repo = repo, base = base),
        None => t!("pair-no-folder").to_owned(),
    };
    let repo_shown = ellipsize(frame, &repo_text, app.fonts.ui_small, w);
    ui_text_small(
        frame,
        app,
        x,
        repo_row,
        &repo_shown,
        app.palette.text_muted,
        clip,
    );
    y = repo_row.bottom() + 10.0;

    // 需求输入框。
    let req_label = Rect::new(x, y, w, 16.0);
    ui_text_small(
        frame,
        app,
        x,
        req_label,
        t!("pair-field-requirement"),
        app.palette.text_muted,
        clip,
    );
    y = req_label.bottom() + 4.0;
    let req_rect = Rect::new(x, y, w, PAIR_FIELD_H);
    let sidebar_bg = app.palette.sidebar_bg;
    draw_pair_input(
        app,
        frame,
        req_rect,
        sidebar_bg,
        PairFieldId::Requirement,
        t!("pair-field-requirement-placeholder"),
        false,
        clip,
    );
    y = req_rect.bottom() + 10.0;

    // Agent A / Agent B 预设切换器（并排两列）。
    let half_w = ((w - 8.0) / 2.0).floor().max(40.0);
    let a_label = Rect::new(x, y, half_w, 16.0);
    let b_label = Rect::new(x + half_w + 8.0, y, half_w, 16.0);
    ui_text_small(
        frame,
        app,
        a_label.x,
        a_label,
        t!("pair-field-agent-a"),
        app.palette.text_muted,
        clip,
    );
    ui_text_small(
        frame,
        app,
        b_label.x,
        b_label,
        t!("pair-field-agent-b"),
        app.palette.text_muted,
        clip,
    );
    y = a_label.bottom() + 4.0;

    let a_rect = Rect::new(x, y, half_w, PAIR_FIELD_H);
    let b_rect = Rect::new(x + half_w + 8.0, y, half_w, PAIR_FIELD_H);
    let a_text = app.pair.form.agent_a.peer_badge_label(PairPeer::AgentA);
    let b_text = app.pair.form.agent_b.peer_badge_label(PairPeer::AgentB);
    draw_pair_button(
        app,
        frame,
        a_rect,
        &a_text,
        false,
        false,
        clip,
        PairHit::ToggleAgentA,
    );
    draw_pair_button(
        app,
        frame,
        b_rect,
        &b_text,
        false,
        false,
        clip,
        PairHit::ToggleAgentB,
    );
    y = a_rect.bottom() + 10.0;

    // 目标分支名输入框。
    let branch_label = Rect::new(x, y, w, 16.0);
    ui_text_small(
        frame,
        app,
        x,
        branch_label,
        t!("pair-field-target-branch"),
        app.palette.text_muted,
        clip,
    );
    y = branch_label.bottom() + 4.0;
    let branch_rect = Rect::new(x, y, w, PAIR_FIELD_H);
    draw_pair_input(
        app,
        frame,
        branch_rect,
        sidebar_bg,
        PairFieldId::TargetBranch,
        t!("pair-field-target-branch-placeholder"),
        false,
        clip,
    );
    y = branch_rect.bottom() + 10.0;

    // 验证命令输入框（可选）。
    let verify_label = Rect::new(x, y, w, 16.0);
    ui_text_small(
        frame,
        app,
        x,
        verify_label,
        t!("pair-field-verify-command"),
        app.palette.text_muted,
        clip,
    );
    y = verify_label.bottom() + 4.0;
    let verify_rect = Rect::new(x, y, w, PAIR_FIELD_H);
    draw_pair_input(
        app,
        frame,
        verify_rect,
        sidebar_bg,
        PairFieldId::VerifyCommand,
        t!("pair-field-verify-placeholder"),
        false,
        clip,
    );
    y = verify_rect.bottom() + 12.0;

    // 错误信息（如有）。
    if let Some(err) = app.pair.form.error.clone() {
        let err_row = Rect::new(x, y, w, 18.0);
        let shown = ellipsize(frame, &err, app.fonts.ui_small, w);
        ui_text_small(frame, app, x, err_row, &shown, app.palette.error, clip);
        y = err_row.bottom() + 6.0;
    }

    // 主按钮：「创建结对」。
    let creating = app.pair.busy == Some(PairBusy::Starting);
    let btn_label = if creating {
        t!("pair-btn-creating")
    } else {
        t!("pair-btn-create")
    };
    let submit_rect = Rect::new(x, y, w, PAIR_BUTTON_H);
    draw_pair_button(
        app,
        frame,
        submit_rect,
        btn_label,
        true,
        creating || app.pair_repo_summary().is_none(),
        clip,
        PairHit::SubmitCreate,
    );
}

/// 活跃结对会话时的第二阶段侧栏：头部操作栏 + 双轨实时条 + 统一时间线 + 底部选区补充发送器。
fn draw_active_pair_sidebar(app: &mut App, frame: &mut Frame<'_>, area: Rect) {
    let selection = app.pair_active_selection();
    let sections = layout_pair_sidebar(area, selection.is_some());

    draw_active_header(app, frame, sections.header, area);
    draw_dual_track_strip(app, frame, sections.tracks, area);
    draw_timeline(app, frame, sections.timeline);
    draw_composer(app, frame, sections.composer, selection.as_ref(), area);
}

/// 绘制活跃结对侧栏头部：目标分支、状态徽章、「完成开发」主按钮与「中止结对」次按钮。
fn draw_active_header(app: &mut App, frame: &mut Frame<'_>, rect: Rect, clip: Rect) {
    let Some(snap) = app.pair.snapshot.clone() else {
        return;
    };
    let p = &*app.palette;
    frame.rect_clipped(rect, RADIUS_ROW, p.group_bg, clip);

    let top = Rect::new(rect.x + 8.0, rect.y + 6.0, (rect.w - 16.0).max(0.0), 20.0);
    let state_label = match snap.state {
        PairSessionState::Active => t!("pair-status-active"),
        PairSessionState::Finishing => t!("pair-status-finishing"),
        PairSessionState::ReadyForDelivery => t!("pair-status-ready"),
    };
    let status_w = (frame.measure(Font::ui(app.fonts.ui_small), state_label) + 12.0).ceil();
    let branch_max_w = (top.w - status_w - 6.0).max(20.0);
    let branch_text = ellipsize(frame, &snap.target_branch, app.fonts.ui_small, branch_max_w);
    ui_text_small(frame, app, top.x, top, &branch_text, p.text, clip);
    draw_pill_tag(
        app,
        frame,
        (top.right() - status_w).max(top.x),
        top.y + 1.0,
        18.0,
        state_label,
        p.selected,
        p.text,
        clip,
    );

    let btn_y = rect.y + 30.0;
    let btn_h = 24.0;
    let abort_w = 72.0;
    let finish_w = (rect.w - 16.0 - abort_w - 6.0).max(60.0);
    let finish_rect = Rect::new(rect.x + 8.0, btn_y, finish_w, btn_h);
    let abort_rect = Rect::new(finish_rect.right() + 6.0, btn_y, abort_w, btn_h);

    let finishing = app.pair.busy == Some(PairBusy::Finishing);
    let finish_label = if finishing {
        t!("pair-btn-finishing")
    } else {
        t!("pair-btn-finish")
    };
    draw_pair_button(
        app,
        frame,
        finish_rect,
        finish_label,
        true,
        app.pair.busy.is_some(),
        clip,
        PairHit::RequestFinish,
    );
    draw_pair_button(
        app,
        frame,
        abort_rect,
        t!("pair-btn-abort"),
        false,
        app.pair.busy.is_some(),
        clip,
        PairHit::AbortSession,
    );
}

/// 绘制双轨实时状态条：上方「思考主导」、下方「实际编辑」，允许 A 与 B 同时出现在两条轨上。
fn draw_dual_track_strip(app: &App, frame: &mut Frame<'_>, rect: Rect, clip: Rect) {
    let Some(snap) = &app.pair.snapshot else {
        return;
    };
    let p = &*app.palette;
    frame.rect_clipped(rect, RADIUS_ROW, p.group_bg, clip);

    let row_h = 22.0;
    let thought_row = Rect::new(rect.x + 8.0, rect.y + 6.0, (rect.w - 16.0).max(0.0), row_h);
    let edit_row = Rect::new(
        rect.x + 8.0,
        thought_row.bottom() + 4.0,
        (rect.w - 16.0).max(0.0),
        row_h,
    );

    // 1. 思考主导轨。
    let thought_title = t!("pair-track-thought");
    let mut tx = ui_text_small(
        frame,
        app,
        thought_row.x,
        thought_row,
        thought_title,
        p.text_muted,
        thought_row.intersect(clip),
    ) + 6.0;
    let mut any_thought = false;
    for act in snap.dual_track.thought_track.iter().filter(|a| a.active) {
        any_thought = true;
        let (bg, fg) = peer_colors(app, act.peer);
        let tag = app.pair.peer_pill_label(act.peer);
        tx = draw_pill_tag(
            app,
            frame,
            tx,
            thought_row.y + 2.0,
            18.0,
            &tag,
            bg,
            fg,
            thought_row.intersect(clip),
        ) + 4.0;
    }
    if !any_thought {
        ui_text_small(
            frame,
            app,
            tx,
            thought_row,
            t!("pair-track-idle"),
            p.text_dim,
            thought_row.intersect(clip),
        );
    }

    // 2. 实际编辑轨（显示活跃伙伴与相对文件名）。
    let edit_title = t!("pair-track-edit");
    let mut ex = ui_text_small(
        frame,
        app,
        edit_row.x,
        edit_row,
        edit_title,
        p.text_muted,
        edit_row.intersect(clip),
    ) + 6.0;
    let mut any_edit = false;
    for act in snap.dual_track.edit_track.iter().filter(|a| a.active) {
        any_edit = true;
        let (bg, fg) = peer_colors(app, act.peer);
        let short = match act.peer {
            PairPeer::AgentA => "A",
            PairPeer::AgentB => "B",
        };
        let label = match &act.rel_path {
            Some(path) => {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_else(|| path.to_str().unwrap_or(""));
                format!("{short} · {name}")
            }
            None => short.to_owned(),
        };
        let avail = (edit_row.right() - ex).max(24.0);
        let shown = ellipsize(frame, &label, app.fonts.ui_small, avail - 10.0);
        ex = draw_pill_tag(
            app,
            frame,
            ex,
            edit_row.y + 2.0,
            18.0,
            &shown,
            bg,
            fg,
            edit_row.intersect(clip),
        ) + 4.0;
    }
    if !any_edit {
        ui_text_small(
            frame,
            app,
            ex,
            edit_row,
            t!("pair-track-idle"),
            p.text_dim,
            edit_row.intersect(clip),
        );
    }
}

/// 绘制中部可滚动统一时间线（按时间序卡片展示提案、反例、约定、引导转发、编辑与冲突）。
fn draw_timeline(app: &mut App, frame: &mut Frame<'_>, viewport: Rect) {
    app.pair.timeline_viewport = viewport;
    if viewport.w <= 0.0 || viewport.h <= 0.0 {
        return;
    }
    let Some(entries) = app.pair.snapshot.as_ref().map(|s| s.timeline.clone()) else {
        return;
    };

    if entries.is_empty() {
        app.pair.timeline_content_h = 0.0;
        let row = Rect::new(viewport.x, viewport.y + 8.0, viewport.w, 20.0);
        ui_text_small(
            frame,
            app,
            row.x,
            row,
            t!("pair-timeline-empty"),
            app.palette.text_dim,
            viewport,
        );
        return;
    }

    let card_h = 52.0;
    let gap = 6.0;
    let total_h = entries.len() as f32 * (card_h + gap);
    app.pair.timeline_content_h = total_h;
    let max_scroll = (total_h - viewport.h).max(0.0);
    app.pair.timeline_scroll = app.pair.timeline_scroll.clamp(0.0, max_scroll);
    let scroll = app.pair.timeline_scroll;

    let (mx, my) = app.mouse_position();
    for (idx, entry) in entries.iter().enumerate() {
        let y = viewport.y + idx as f32 * (card_h + gap) - scroll;
        let card = Rect::new(viewport.x, y, viewport.w, card_h);
        if card.bottom() < viewport.y || card.y > viewport.bottom() {
            continue;
        }
        draw_timeline_card(app, frame, card, viewport, entry, card.contains(mx, my));
    }
}

/// 绘制单条统一时间线卡片，并为带跳转位置或冲突的条目登记点击命中。
fn draw_timeline_card(
    app: &mut App,
    frame: &mut Frame<'_>,
    card: Rect,
    clip: Rect,
    entry: &TimelineEntry,
    hovered: bool,
) {
    let p = &*app.palette;
    let clickable =
        entry.jump_target.is_some() || matches!(entry.kind, TimelineEventKind::SyncConflict { .. });
    let bg = if clickable && hovered {
        p.hover
    } else {
        p.group_bg
    };
    frame.rect_clipped(card, RADIUS_ROW, bg, clip);

    let (tag_text, tag_bg, tag_fg) = timeline_badge(p, entry);
    let mut cx = draw_pill_tag(
        app,
        frame,
        card.x + 6.0,
        card.y + 6.0,
        16.0,
        tag_text,
        tag_bg,
        tag_fg,
        clip,
    ) + 6.0;

    let actor_text = match entry.actor {
        TimelineActor::User => "You".to_owned(),
        TimelineActor::Peer(peer) => app.pair.peer_pill_label(peer),
        TimelineActor::System => "System".to_owned(),
    };
    let top_row = Rect::new(cx, card.y + 5.0, (card.right() - cx - 6.0).max(0.0), 18.0);
    cx = ui_text_small(
        frame,
        app,
        cx,
        top_row,
        &actor_text,
        p.text_muted,
        top_row.intersect(clip),
    ) + 6.0;

    if let Some(jump) = &entry.jump_target {
        let name = jump
            .rel_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_else(|| jump.rel_path.to_str().unwrap_or(""));
        let loc_text = format!("{name}:{}", jump.line);
        let avail = (card.right() - cx - 6.0).max(0.0);
        if avail > 20.0 {
            let shown = ellipsize(frame, &loc_text, app.fonts.ui_small, avail);
            let lw = frame.measure(Font::ui(app.fonts.ui_small), &shown);
            ui_text_small(
                frame,
                app,
                (card.right() - 6.0 - lw).max(cx),
                top_row,
                &shown,
                p.accent,
                card.intersect(clip),
            );
        }
    }

    let body_row = Rect::new(card.x + 8.0, card.y + 26.0, (card.w - 16.0).max(0.0), 20.0);
    let first_line = entry.content.lines().next().unwrap_or("");
    let shown = ellipsize(frame, first_line, app.fonts.ui_small, body_row.w);
    ui_text_small(
        frame,
        app,
        body_row.x,
        body_row,
        &shown,
        p.text,
        body_row.intersect(clip),
    );

    if let TimelineEventKind::SyncConflict { ref rel_path } = entry.kind {
        app.pair.push_hit(
            card.intersect(clip),
            PairHit::OpenConflict(rel_path.clone()),
        );
    } else if let Some(jump) = &entry.jump_target {
        app.pair
            .push_hit(card.intersect(clip), PairHit::Jump(jump.clone()));
    }
}

/// 返回时间线条目对应的标签文字及配色。
fn timeline_badge(
    p: &crate::theme::Palette,
    entry: &TimelineEntry,
) -> (&'static str, Color, Color) {
    match &entry.kind {
        TimelineEventKind::UserPrompt => (t!("pair-tag-user"), p.selected, p.text),
        TimelineEventKind::SelectionSupplement { .. } => {
            (t!("pair-tag-selection"), p.accent_fill, p.text_on_accent)
        }
        TimelineEventKind::ThoughtUpdate {
            intent: Some(PeerIntentKind::Proposal),
        } => (t!("pair-tag-proposal"), p.badges[5].0, p.badges[5].1),
        TimelineEventKind::ThoughtUpdate {
            intent: Some(PeerIntentKind::Counterexample),
        } => (
            t!("pair-tag-counterexample"),
            p.warning,
            Color::hex(0x1A1B1F),
        ),
        TimelineEventKind::ThoughtUpdate {
            intent: Some(PeerIntentKind::Contract),
        } => (t!("pair-tag-contract"), p.badges[4].0, p.badges[4].1),
        TimelineEventKind::ThoughtUpdate { .. } => (t!("pair-track-thought"), p.hover, p.text),
        TimelineEventKind::PeerSteerRelayed { .. } => {
            (t!("pair-tag-relay"), p.badges[7].0, p.badges[7].1)
        }
        TimelineEventKind::CodeEdit { .. } => {
            (t!("pair-tag-edit"), p.git_added, Color::hex(0x1A1B1F))
        }
        TimelineEventKind::SyncConflict { .. } => {
            (t!("pair-tag-conflict"), p.error, p.text_on_accent)
        }
        TimelineEventKind::Error => (t!("pair-tag-error"), p.error, p.text_on_accent),
        TimelineEventKind::RelaySuppressed { .. }
        | TimelineEventKind::ToolCall { .. }
        | TimelineEventKind::TurnFinished { .. } => (t!("pair-tag-relay"), p.hover, p.text_muted),
    }
}

/// 绘制底部选区补充发送器：选区徽章（如有）+ 目标切换（双方 / A / B）+ 输入框 + 发送按钮。
fn draw_composer(
    app: &mut App,
    frame: &mut Frame<'_>,
    rect: Rect,
    selection: Option<&wincco_pair::SelectionContext>,
    clip: Rect,
) {
    let mut y = rect.y;
    let w = rect.w;

    // 选区徽章（`<file>:L<start>-L<end>`）。
    if let Some(sel) = selection {
        let name = sel
            .rel_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_else(|| sel.rel_path.to_str().unwrap_or(""));
        let badge = format!("{name}:L{}-L{}", sel.start_line, sel.end_line);
        let shown = ellipsize(frame, &badge, app.fonts.ui_small, (w - 12.0).max(0.0));
        draw_pill_tag(
            app,
            frame,
            rect.x,
            y,
            18.0,
            &shown,
            app.palette.selected,
            app.palette.text,
            clip,
        );
        y += 22.0;
    }

    // 目标切换按钮组：双方 / Agent A / Agent B。
    let targets = [
        (TargetPeer::Both, t!("pair-target-both")),
        (TargetPeer::AgentA, t!("pair-target-a")),
        (TargetPeer::AgentB, t!("pair-target-b")),
    ];
    let gap = 4.0;
    let seg_w = ((w - gap * 2.0) / 3.0).floor().max(32.0);
    let current = app.pair.composer_target;
    for (i, (target, label)) in targets.into_iter().enumerate() {
        let seg = Rect::new(rect.x + i as f32 * (seg_w + gap), y, seg_w, 22.0);
        let active = current == target;
        draw_pair_button(
            app,
            frame,
            seg,
            label,
            active,
            false,
            clip,
            PairHit::SetTarget(target),
        );
    }
    y += 28.0;

    // 输入框 + 发送按钮。
    let send_w = 54.0;
    let input_rect = Rect::new(rect.x, y, (w - send_w - 6.0).max(40.0), PAIR_FIELD_H);
    let send_rect = Rect::new(input_rect.right() + 6.0, y, send_w, PAIR_FIELD_H);
    let sidebar_bg = app.palette.sidebar_bg;
    draw_pair_input(
        app,
        frame,
        input_rect,
        sidebar_bg,
        PairFieldId::Composer,
        t!("pair-composer-placeholder"),
        false,
        clip,
    );
    draw_pair_button(
        app,
        frame,
        send_rect,
        t!("pair-composer-send"),
        true,
        app.pair.composer.text().trim().is_empty(),
        clip,
        PairHit::SendComposer,
    );
}
