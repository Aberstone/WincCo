//! Agent 结对右侧停靠面板绘制（定稿桌面 UX 规范）。
//!
//! - 停靠在主编辑器右侧（`P.y = 6.0`），与左栏和主编辑区顶栏共线（`TOP_BAR = 40.0`，无底边线）；
//! - 左侧可关闭多标签复用 `workspace::top_bar::{draw_tab_fill, tab_close, draw_tab_close}`（`26px` `R8` `p.tab_fill`）+ `28×28` `+`；
//! - 右侧仅为窗口级固定 `pair_button` 与系统 `controls` 留白（无最大化、无侧栏收起、无齿轮）；
//! - 正文严格顶对齐（`Y = B.y + 6.0`）、纵向单列居中定宽（新建 `<=520`，实时/交付 `<=624`）：
//!   1. `新建结对`：需求卡片（内嵌附件/Issue 底栏）-> 结对 Agent -> 分支与验证（常态透明右对齐等宽值）-> 相邻主按钮；
//!   2. `实时结对`：伙伴跟随与可点击「✓ 已同步」 -> 折行时间线（粘底自动跟随 + 未读「最新」 + 原生快速滚动条 `ScrollArea::PairTimeline`）-> `86px` 无标题紧凑补充要求卡（2–5 行自适应）；
//!   3. `交付 / 已交付`：更改的文件 -> 验证输出 -> 交付信息（含可编辑 `目标分支` 与 `提交说明`）+ 相邻动作按钮。

use cpui_render::{Color, Font, Frame, Rect};
use winc_i18n::t;
use wincco_pair::{
    ChangedFileKind, DeliveredBranch, PairPeer, PeerIntentKind, TargetPeer, TimelineActor,
    TimelineEntry, TimelineEventKind,
};

use super::{
    HitLayer, RADIUS_GROUP, draw_employee_badge, draw_ghost_button, draw_pair_button,
    draw_pair_input, draw_pill_tag, draw_resting_mono_field, peer_colors, record_hit,
};
use crate::app::Hover;
use crate::app::pair::{
    PAIR_PANEL_HEADER, PairBusy, PairFieldId, PairHit, PairModal, PairTaskStage,
    PairTimelineFilter, SourceKind,
};
use crate::layout::scrollbar_thumb;
use crate::theme::{BUTTON, RADIUS_ROW, SCROLLBAR_HIT, TAB_GAP, TAB_HEIGHT};
use crate::view::*;

/// 标签栏上沿与左侧内缩（`(40 - 26) / 2 = 7`）。
const TAB_INSET: f32 = 7.0;
/// 单个任务标签最大宽度（逻辑像素）。
const TAB_MAX_W: f32 = 220.0;
/// 短窗口紧凑排布高度阈值（逻辑像素）。
const SHORT_BODY_THRESHOLD: f32 = 602.0;

/// 计算底部「补充要求」紧凑输入卡的总高度（逻辑像素）：
/// - `M = 14 + 18 * clamp(wrapped_lines, 2, 5)`（空白/1/2 行均取 `50px`，3 行 `68`，4 行 `86`，5+ 行 `104`）；
/// - `C = has_selection ? 28 : 0`；
/// - `S = C + M + 36`（常态无选区为 `86px`）。
#[must_use]
pub(crate) fn steering_card_height(wrapped_lines: usize, has_selection: bool) -> f32 {
    let lines = wrapped_lines.clamp(2, 5) as f32;
    let m = 14.0 + 18.0 * lines;
    let c = if has_selection { 28.0 } else { 0.0 };
    c + m + 36.0
}

/// 绘制右侧停靠的 Agent 结对面板与其左缘 6px 竖向分隔条悬停/拖动指示线。
pub(in crate::view) fn draw_pair_panel(app: &mut App, frame: &mut Frame<'_>) {
    if !app.pair_enabled() || app.layout.pair_panel.w <= 0.0 || app.layout.pair_panel.h <= 0.0 {
        return;
    }
    if app.pair.tabs.is_empty() {
        return;
    }

    // 1. 绘制 6px 竖向分隔条悬停或拖动时的 2px 强调色竖线（上下各缩 5px）。
    let div = app.layout.pair_divider;
    if div.w > 0.0
        && div.h > 12.0
        && (app.pointer.hover == Hover::PairDivider || app.pair_divider_dragging())
    {
        let line = Rect::new(
            div.x + ((div.w - 2.0) / 2.0).round(),
            div.y + 5.0,
            2.0,
            (div.h - 10.0).max(0.0),
        );
        frame.rect_clipped(line, 1.0, app.palette.accent, div);
    }

    let card = app.layout.pair_panel;
    frame.surface(card, app.palette.editor_bg);

    let header = Rect::new(card.x, card.y, card.w, PAIR_PANEL_HEADER);
    let shown = app.pair_panel_shown();
    draw_header_tabs(app, frame, header, shown);

    let body = Rect::new(
        card.x,
        header.bottom(),
        card.w,
        (card.h - PAIR_PANEL_HEADER).max(0.0),
    );
    if body.h <= 12.0 {
        return;
    }

    let kept_hits = (!shown).then(|| std::mem::take(&mut app.pair.panel_hits));
    let Some(stage) = app
        .pair
        .active_tab()
        .map(crate::app::pair::PairTaskTab::stage)
    else {
        return;
    };

    match stage {
        PairTaskStage::Create => draw_create_stage(app, frame, body),
        PairTaskStage::Live => draw_live_stage(app, frame, body),
        PairTaskStage::Delivery | PairTaskStage::Delivered => draw_delivery_stage(app, frame, body),
    }

    if let Some(kept) = kept_hits {
        app.pair.panel_hits = kept;
    }
}

/// 绘制 `40px` `TOP_BAR` 标签栏（无底边线）：左侧可关闭 `R8` `26px` 标签 + `28×28` `+`，
/// 右侧仅按交集为窗口级 `pair_button` 与系统 `controls` 留位。
fn draw_header_tabs(app: &mut App, frame: &mut Frame<'_>, header: Rect, record: bool) {
    let size = app.fonts.ui;
    let y = header.y + TAB_INSET;
    let btn_y = header.y + (header.h - BUTTON) / 2.0;
    let (mx, my) = app.pair_mouse_position();

    // 右侧按窗口级 `pair_button` / `controls` 与本顶栏的交集动态留白，
    // 兼顾 Linux 右侧 CSD、左侧 CSD（GNOME）、原生 SSD（KDE/X11）与全屏模式。
    let right_limit = crate::layout::pair::pair_panel_header_right_limit(
        header,
        app.layout.pair_button,
        app.layout.controls,
    );
    let header_clip = Rect::new(
        header.x,
        header.y,
        (right_limit - header.x).max(0.0),
        header.h,
    );

    // 先为紧随标签列表末尾的 `28×28` `+` 按钮和前间距 `TAB_GAP` 留位。
    let tabs_left = header.x + TAB_INSET;
    let tabs_room = (right_limit - tabs_left - TAB_GAP - BUTTON).max(0.0);
    let tab_cap = TAB_MAX_W.min(tabs_room.max(48.0));
    // 标签内部结构：左缩 12 + 文字 + 间隔 4 + 16×16 关闭盒 + 右缩 6 = 38px。
    let chrome = 12.0 + 4.0 + 16.0 + 6.0;
    let tab_infos: Vec<(u64, String, f32)> = app
        .pair
        .tabs
        .iter()
        .map(|tab| {
            let title = tab.tab_title();
            let shown = ellipsize(frame, &title, size, (tab_cap - chrome).max(24.0)).into_owned();
            let w = (frame.measure(Font::ui(size), &shown) + chrome).min(tab_cap);
            (tab.id, shown, w.ceil())
        })
        .collect();

    let active_id = app.pair.active_tab_id;
    let active_idx = tab_infos
        .iter()
        .position(|(id, _, _)| *id == active_id)
        .unwrap_or(0);

    let mut start = active_idx;
    let mut used = tab_infos.get(start).map_or(0.0, |(_, _, w)| *w);
    while start > 0 && used + TAB_GAP + tab_infos[start - 1].2 <= tabs_room {
        start -= 1;
        used += TAB_GAP + tab_infos[start].2;
    }

    let tabs_clip = Rect::new(tabs_left, header.y, tabs_room, header.h);
    let text_col = app.palette.text;
    let muted_col = app.palette.text_muted;
    let mut x = tabs_left;

    for (idx, (id, text, w)) in tab_infos.iter().enumerate().skip(start) {
        if x + *w > tabs_clip.right() && idx != active_idx {
            break;
        }
        let tab_w = (*w).min((tabs_clip.right() - x).max(0.0));
        let tab_rect = Rect::new(x, y, tab_w, TAB_HEIGHT);
        let close_rect = workspace::top_bar::tab_close(tab_rect);
        let is_active = *id == active_id;
        let tab_hovered = record && tab_rect.contains(mx, my);
        let close_hovered = record && close_rect.contains(mx, my);

        workspace::top_bar::draw_tab_fill(
            frame,
            &app.palette,
            tab_rect,
            is_active,
            tab_hovered,
            tabs_clip,
        );
        let fg = if is_active || tab_hovered {
            text_col
        } else {
            muted_col
        };
        let label_clip = Rect::new(
            tab_rect.x + 12.0,
            tab_rect.y,
            (close_rect.x - 4.0 - (tab_rect.x + 12.0)).max(0.0),
            tab_rect.h,
        )
        .intersect(tabs_clip);
        ui_text(
            frame,
            app,
            tab_rect.x + 12.0,
            tab_rect,
            text,
            fg,
            label_clip,
        );

        // 先记录 Tab 再记录 CloseTab，反序查找保证 16×16 圆形关闭热区优先于标签切换。
        if record {
            record_hit(
                app,
                HitLayer::Panel,
                tab_rect.intersect(tabs_clip),
                PairHit::Tab(*id),
            );
        }
        if is_active || tab_hovered {
            workspace::top_bar::draw_tab_close(
                frame,
                &app.palette,
                close_rect,
                close_hovered,
                tabs_clip,
            );
            if record {
                record_hit(
                    app,
                    HitLayer::Panel,
                    close_rect.intersect(tabs_clip),
                    PairHit::CloseTab(*id),
                );
            }
        }
        x = tab_rect.right() + TAB_GAP;
    }

    // 紧随标签末尾的 `28×28` `+` 新建按钮（严格裁剪在 `right_limit` 左侧，绝不与 `pair_button` / `controls` 重叠）。
    let plus_x = x.min((right_limit - BUTTON).max(tabs_left));
    let plus_rect = Rect::new(plus_x, btn_y, BUTTON, BUTTON);
    if plus_rect.right() <= right_limit + 0.5 && header_clip.w > 0.0 {
        let plus_hovered = record && plus_rect.contains(mx, my);
        draw_button(
            frame,
            &app.palette,
            plus_rect,
            header_clip,
            plus_hovered,
            false,
        );
        icons::plus(
            frame,
            center(plus_rect),
            9.0,
            if plus_hovered { text_col } else { muted_col },
            header_clip,
        );
        if record {
            record_hit(
                app,
                HitLayer::Panel,
                plus_rect.intersect(header_clip),
                PairHit::NewTab,
            );
        }
    }
}

/// 计算正文居中列几何：`(x, width, inset, is_short)`。
fn content_column(body: Rect, limit: f32) -> (f32, f32, f32, bool) {
    let wide = body.w >= 360.0;
    let pad = if wide { 16.0 } else { 14.0 };
    let inset = if wide { 12.0 } else { 10.0 };
    let d = (body.w - 2.0 * pad).min(limit).max(120.0).round();
    let x = body.x + ((body.w - d) / 2.0).round();
    let short = body.h < SHORT_BODY_THRESHOLD;
    (x, d, inset, short)
}

/// 绘制无通栏底线的段小标题（`12px` `text_muted`，左缩 `2px`），返回标题矩形。
#[allow(clippy::too_many_arguments)]
fn draw_section_title(
    app: &App,
    frame: &mut Frame<'_>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    title: &str,
    clip: Rect,
) -> Rect {
    let rect = Rect::new(x, y, w, h);
    ui_text_small(
        frame,
        app,
        x + 2.0,
        rect,
        title,
        app.palette.text_muted,
        clip,
    );
    rect
}

// ---------------------------------------------------------------------------
// 阶段 1：新建结对（顶对齐单列：`需求` -> `结对 Agent` -> `分支与验证` -> 相邻主按钮）
// ---------------------------------------------------------------------------

fn draw_create_stage(app: &mut App, frame: &mut Frame<'_>, body: Rect) {
    let (x, d, inset, short) = content_column(body, 520.0);
    let title_h = if short { 28.0 } else { 32.0 };
    let gap = if short { 7.0 } else { 14.0 };
    let req_h = if short {
        (body.h - 362.0).clamp(120.0, 230.0)
    } else {
        (body.h - 416.0).min(0.34 * body.h).clamp(164.0, 316.0)
    }
    .round();
    let agent_row_h = if short { 48.0 } else { 56.0 };
    let branch_row_h = if short { 36.0 } else { 40.0 };
    let action_h = 38.0;
    let total_h = 6.0
        + title_h
        + req_h
        + gap
        + title_h
        + 2.0 * agent_row_h
        + gap
        + title_h
        + 3.0 * branch_row_h
        + action_h
        + 16.0;

    if let Some(tab) = app.pair.active_tab_mut() {
        tab.body_viewport = body;
        tab.body_content_h = total_h;
        let max_scroll = (total_h - body.h).max(0.0);
        tab.body_scroll = tab.body_scroll.clamp(0.0, max_scroll);
    }
    let scroll = app.pair.active_tab().map_or(0.0, |t| t.body_scroll);

    frame.within(body, |frame| {
        let mut y = (body.y + 6.0 - scroll).round();

        // 1. 需求
        draw_section_title(
            app,
            frame,
            x,
            y,
            d,
            title_h,
            t!("pair-col-requirement"),
            body,
        );
        y += title_h;
        let req_card = Rect::new(x, y, d, req_h);
        draw_requirement_card(app, frame, req_card, inset, body);
        y = req_card.bottom() + gap;

        // 2. 结对 Agent（右端「管理 ›」）
        let ag_header = draw_section_title(
            app,
            frame,
            x,
            y,
            d,
            title_h,
            t!("pair-section-employees"),
            body,
        );
        let manage_lbl = format!("{} ›", t!("pair-btn-manage-employees"));
        let mw = (frame.measure(Font::ui(app.fonts.ui_small), &manage_lbl) + 12.0).ceil();
        draw_ghost_button(
            app,
            frame,
            Rect::new(
                ag_header.right() - mw,
                ag_header.y + ((ag_header.h - 24.0) / 2.0).round(),
                mw,
                24.0,
            ),
            &manage_lbl,
            app.palette.text_muted,
            body,
            HitLayer::Panel,
            PairHit::OpenPairSettings,
        );
        y += title_h;
        let agents_card = Rect::new(x, y, d, 2.0 * agent_row_h);
        draw_agents_card(app, frame, agents_card, agent_row_h, inset, body);
        y = agents_card.bottom() + gap;

        // 3. 分支与验证
        draw_section_title(
            app,
            frame,
            x,
            y,
            d,
            title_h,
            t!("pair-col-branch-verify"),
            body,
        );
        y += title_h;
        let branch_card = Rect::new(x, y, d, 3.0 * branch_row_h);
        draw_branch_card(app, frame, branch_card, branch_row_h, inset, body);
        y = branch_card.bottom();

        // 4. 创建动作带（紧随字段组，按钮顶边 = 字段组底 + 10）
        draw_create_action_band(app, frame, Rect::new(x, y, d, action_h), body);
    });
}

fn draw_requirement_card(app: &mut App, frame: &mut Frame<'_>, card: Rect, inset: f32, clip: Rect) {
    let focused =
        app.focus == crate::app::Focus::Pair && app.pair.active_field == PairFieldId::Requirement;
    if focused {
        frame.rect_clipped(
            card.inset(-1.5, -1.5),
            RADIUS_GROUP + 1.5,
            app.palette.accent,
            clip,
        );
    }
    frame.rect_clipped(card, RADIUS_GROUP, app.palette.group_bg, clip);

    let toolbar_h = 36.0;
    let toolbar = Rect::new(card.x, card.bottom() - toolbar_h, card.w, toolbar_h);

    let sources = collect_source_chips(app);
    let chips_block_h = if sources.is_empty() { 0.0 } else { 30.0 };
    let input_h = (card.h - toolbar_h - chips_block_h).max(40.0);
    let input_rect = Rect::new(card.x, card.y, card.w, input_h);
    app.pair.requirement_rect = input_rect;

    // 仅绘制纯多行输入区（不套额外深色框，复用外层 R12 卡片背景与焦点环）。
    if let Some(slot) = app.pair.field_mut(PairFieldId::Requirement) {
        let mut field = std::mem::take(slot);
        let area = Rect::new(
            input_rect.x + inset,
            input_rect.y + 10.0,
            (input_rect.w - 2.0 * inset).max(16.0),
            (input_rect.h - 20.0).max(16.0),
        )
        .intersect(clip);
        let wrap = wrap_area_field(app, frame, area.w.max(16.0), &mut field, focused);
        let caret = draw_area_field(
            app,
            frame,
            area,
            &mut field,
            wrap,
            t!("pair-field-requirement-placeholder"),
            focused,
        );
        if let Some(slot) = app.pair.field_mut(PairFieldId::Requirement) {
            *slot = field;
        }
        if let Some(caret) = caret {
            app.ime.cursor = Some(caret);
        }
        record_hit(
            app,
            HitLayer::Panel,
            input_rect.intersect(clip),
            PairHit::Field(PairFieldId::Requirement),
        );
    }

    // 可选 24px 水平来源芯片行（空时高度为 0）。
    if !sources.is_empty() {
        let chip_y = toolbar.y - 6.0 - 24.0;
        let strip = Rect::new(
            card.x + inset,
            chip_y,
            (card.w - 2.0 * inset).max(0.0),
            24.0,
        );
        let (mx, my) = app.pair_mouse_position();
        let mut cx = strip.x;
        for (kind, label) in sources {
            if cx >= strip.right() {
                break;
            }
            let max_chip_w = 228.0_f32.min((strip.right() - cx).max(0.0));
            if max_chip_w < 44.0 {
                break;
            }
            let shown = ellipsize(
                frame,
                &label,
                app.fonts.ui_small,
                (max_chip_w - 30.0).max(12.0),
            );
            let tw = frame.measure(Font::ui(app.fonts.ui_small), &shown);
            let chip_w = (tw + 30.0).min(max_chip_w).ceil();
            let chip = Rect::new(cx, strip.y, chip_w, 24.0);
            let close_r = Rect::new(chip.right() - 20.0, chip.y + 4.0, 16.0, 16.0);
            let hovered = chip.contains(mx, my);
            let close_hovered = close_r.contains(mx, my);
            let bg = if hovered {
                app.palette.hover
            } else {
                app.palette.editor_bg
            };
            frame.rect_clipped(chip, RADIUS_ROW, bg, strip.intersect(clip));
            ui_text_small(
                frame,
                app,
                chip.x + 8.0,
                chip,
                &shown,
                app.palette.text,
                Rect::new(
                    chip.x + 8.0,
                    chip.y,
                    (close_r.x - chip.x - 10.0).max(0.0),
                    chip.h,
                )
                .intersect(clip),
            );
            record_hit(
                app,
                HitLayer::Panel,
                chip.intersect(clip),
                PairHit::PreviewSource(kind),
            );
            if close_hovered {
                frame.rect_clipped(close_r, close_r.h / 2.0, app.palette.hover, clip);
            }
            icons::close(
                frame,
                center(close_r),
                5.5,
                if close_hovered {
                    app.palette.text
                } else {
                    app.palette.text_dim
                },
                clip,
            );
            record_hit(
                app,
                HitLayer::Panel,
                close_r.intersect(clip),
                PairHit::RemoveSource(kind),
            );
            cx = chip.right() + 6.0;
        }
    }

    // 底部 36px 工具带：顶边 1px 分隔线左右缩 5px，「添加文件」+「GitHub Issue」。
    frame.rect_clipped(
        Rect::new(toolbar.x + 5.0, toolbar.y, (toolbar.w - 10.0).max(0.0), 1.0),
        0.0,
        app.palette.separator,
        clip,
    );
    let (mx, my) = app.pair_mouse_position();
    let btn_y = toolbar.y + 6.0;

    let add_lbl = t!("pair-tool-add-file");
    let add_w = (frame.measure(Font::ui(app.fonts.ui_small), add_lbl) + 30.0).ceil();
    let add_rect = Rect::new(toolbar.x + inset - 4.0, btn_y, add_w, 24.0);
    let add_hov = add_rect.contains(mx, my);
    if add_hov {
        frame.rect_clipped(add_rect, RADIUS_ROW, app.palette.hover, clip);
    }
    let add_col = if add_hov {
        app.palette.text
    } else {
        app.palette.text_muted
    };
    icons::add_file(frame, (add_rect.x + 13.0, add_rect.y + 12.0), add_col, clip);
    ui_text_small(
        frame,
        app,
        add_rect.x + 23.0,
        add_rect,
        add_lbl,
        add_col,
        clip,
    );
    record_hit(
        app,
        HitLayer::Panel,
        add_rect.intersect(clip),
        PairHit::OpenFilePicker,
    );

    let issue_lbl = t!("pair-tool-github-issue");
    let issue_w = (frame.measure(Font::ui(app.fonts.ui_small), issue_lbl) + 30.0).ceil();
    let issue_rect = Rect::new(add_rect.right() + 4.0, btn_y, issue_w, 24.0);
    let issue_hov = issue_rect.contains(mx, my);
    if issue_hov {
        frame.rect_clipped(issue_rect, RADIUS_ROW, app.palette.hover, clip);
    }
    let issue_col = if issue_hov {
        app.palette.text
    } else {
        app.palette.text_muted
    };
    icons::circle_outline(
        frame,
        (issue_rect.x + 12.0, issue_rect.y + 12.0),
        issue_col,
        clip,
    );
    ui_text_small(
        frame,
        app,
        issue_rect.x + 22.0,
        issue_rect,
        issue_lbl,
        issue_col,
        clip,
    );
    record_hit(
        app,
        HitLayer::Panel,
        issue_rect.intersect(clip),
        PairHit::OpenIssuePicker,
    );
}

fn draw_agents_card(
    app: &mut App,
    frame: &mut Frame<'_>,
    card: Rect,
    row_h: f32,
    inset: f32,
    clip: Rect,
) {
    frame.rect_clipped(card, RADIUS_GROUP, app.palette.group_bg, clip);
    let (mx, my) = app.pair_mouse_position();
    let narrow = card.w < 340.0;
    let quota_gap = if narrow { 6.0 } else { 10.0 };

    for (idx, peer) in [PairPeer::AgentA, PairPeer::AgentB].into_iter().enumerate() {
        let row = Rect::new(card.x, card.y + idx as f32 * row_h, card.w, row_h);
        if idx > 0 {
            let line = Rect::new(card.x + inset, row.y, (card.w - 2.0 * inset).max(0.0), 1.0);
            frame.rect_clipped(line, 0.0, app.palette.separator, clip);
        }
        app.pair.agent_slot_rects[idx] = row;
        let hovered = row.contains(mx, my);
        if hovered {
            frame.rect_clipped(row.inset(2.0, 2.0), RADIUS_ROW, app.palette.hover, clip);
        }

        let emp = app.pair.resolve_selected_employee(peer);
        let badge = Rect::new(
            row.x + inset,
            row.y + ((row.h - 24.0) / 2.0).round(),
            24.0,
            24.0,
        );
        draw_employee_badge(app, frame, badge, emp.badge_index, &emp.initial(), clip);

        let right_arrow_x = row.right() - inset - 8.0;
        icons::up_down(
            frame,
            (right_arrow_x, row.y + row.h / 2.0),
            if hovered {
                app.palette.text
            } else {
                app.palette.text_muted
            },
            clip,
        );

        let text_x = badge.right() + 10.0;
        let text_right = row.right() - inset - 20.0;
        let avail = (text_right - text_x).max(40.0);

        let line1_y = row.y + ((row.h - 34.0) / 2.0).max(4.0);
        let line1 = Rect::new(text_x, line1_y, avail, 18.0);
        let line2 = Rect::new(text_x, line1.bottom(), avail, 16.0);

        // 先量短配额，再省略名称，保证额度紧贴名称且永不被裁掉。
        let (quota_text, warn, _) = app.pair.short_quota_summary_with_kind(&emp);
        let qw = if quota_text.is_empty() {
            0.0
        } else {
            frame.measure(Font::ui(app.fonts.ui_small), &quota_text)
        };
        let name_max = if qw > 0.0 {
            (avail - qw - quota_gap).max(24.0)
        } else {
            avail
        };
        let shown_name = ellipsize(frame, emp.display_name(), app.fonts.ui, name_max);
        let name_end = ui_text(
            frame,
            app,
            text_x,
            line1,
            &shown_name,
            app.palette.text,
            clip,
        );
        if qw > 0.0 {
            let qcol = if warn {
                app.palette.warning
            } else {
                app.palette.text_dim
            };
            ui_text_small(
                frame,
                app,
                name_end + quota_gap,
                line1,
                &quota_text,
                qcol,
                clip,
            );
        }

        let summary = app.pair.agent_summary(&emp);
        let shown_summary = ellipsize(frame, &summary, app.fonts.ui_small, avail);
        ui_text_small(
            frame,
            app,
            text_x,
            line2,
            &shown_summary,
            app.palette.text_muted,
            clip,
        );

        record_hit(
            app,
            HitLayer::Panel,
            row.intersect(clip),
            PairHit::OpenAgentSlotDropdown(peer),
        );
    }
}

fn draw_branch_card(
    app: &mut App,
    frame: &mut Frame<'_>,
    card: Rect,
    row_h: f32,
    inset: f32,
    clip: Rect,
) {
    frame.rect_clipped(card, RADIUS_GROUP, app.palette.group_bg, clip);
    let narrow = card.w < 340.0;
    let label_w = if narrow { 52.0 } else { 64.0 };
    let label_gap = if narrow { 5.0 } else { 8.0 };
    let field_inset = if narrow { 5.0 } else { 8.0 };
    let val_x = card.x + inset + label_w + label_gap;
    let val_w = (card.right() - inset - val_x).max(60.0);

    // 行 1：基于（点击打开锚定基线分支选择下拉菜单，支持本地与远程分支）
    let row0 = Rect::new(card.x, card.y, card.w, row_h);
    ui_text_small(
        frame,
        app,
        card.x + inset,
        row0,
        t!("pair-field-base"),
        app.palette.text_muted,
        clip,
    );
    let summary = app.pair_repo_summary();
    let has_repo = summary.is_some();
    let base_text = summary
        .map(|(repo, base)| format!("{repo} · {base}"))
        .unwrap_or_else(|| "—".to_owned());
    let base_rect = Rect::new(val_x, row0.y + ((row0.h - 28.0) / 2.0).round(), val_w, 28.0);
    app.pair.base_branch_rect = base_rect;
    let (mx, my) = app.pair_mouse_position();
    let base_hovered = has_repo
        && (base_rect.intersect(clip).contains(mx, my)
            || app.pair.modal == Some(PairModal::BaseBranchDropdown));
    let shown_base = ellipsize(
        frame,
        &base_text,
        app.fonts.ui_small,
        (val_w - 18.0).max(24.0),
    );
    controls::popup_value(
        app,
        frame,
        base_rect,
        &shown_base,
        !has_repo,
        base_hovered,
        clip,
    );
    if has_repo {
        record_hit(
            app,
            HitLayer::Panel,
            base_rect.intersect(clip),
            PairHit::OpenBaseBranchDropdown,
        );
    }

    // 行 2：分支名称（常态透明右对齐等宽值，悬停铺 editor_bg，聚焦 1.5px accent 环）
    let row1 = Rect::new(card.x, card.y + row_h, card.w, row_h);
    frame.rect_clipped(
        Rect::new(card.x + inset, row1.y, (card.w - 2.0 * inset).max(0.0), 1.0),
        0.0,
        app.palette.separator,
        clip,
    );
    ui_text_small(
        frame,
        app,
        card.x + inset,
        row1,
        t!("pair-field-target-branch"),
        app.palette.text_muted,
        clip,
    );
    let branch_rect = Rect::new(val_x, row1.y + ((row1.h - 28.0) / 2.0).round(), val_w, 28.0);
    draw_resting_mono_field(
        app,
        frame,
        branch_rect,
        PairFieldId::TargetBranch,
        t!("pair-field-target-branch-placeholder"),
        field_inset,
        clip,
        HitLayer::Panel,
    );

    // 行 3：验证命令（常态透明右对齐等宽值）
    let row2 = Rect::new(card.x, card.y + 2.0 * row_h, card.w, row_h);
    frame.rect_clipped(
        Rect::new(card.x + inset, row2.y, (card.w - 2.0 * inset).max(0.0), 1.0),
        0.0,
        app.palette.separator,
        clip,
    );
    ui_text_small(
        frame,
        app,
        card.x + inset,
        row2,
        t!("pair-field-verify-command"),
        app.palette.text_muted,
        clip,
    );
    let verify_rect = Rect::new(val_x, row2.y + ((row2.h - 28.0) / 2.0).round(), val_w, 28.0);
    draw_resting_mono_field(
        app,
        frame,
        verify_rect,
        PairFieldId::VerifyCommand,
        t!("pair-field-verify-placeholder"),
        field_inset,
        clip,
        HitLayer::Panel,
    );
}

fn draw_create_action_band(app: &mut App, frame: &mut Frame<'_>, band: Rect, clip: Rect) {
    let busy = app
        .pair
        .active_tab()
        .is_some_and(|t| t.busy == Some(PairBusy::Starting));
    let label = if busy {
        t!("pair-btn-creating")
    } else {
        t!("pair-btn-create")
    };
    let bw = (frame.measure(Font::ui(app.fonts.ui_small), label) + 24.0)
        .max(84.0)
        .ceil();
    let btn = Rect::new(band.right() - bw, band.y + 10.0, bw, 28.0);
    draw_pair_button(
        app,
        frame,
        btn,
        label,
        true,
        busy,
        clip,
        HitLayer::Panel,
        PairHit::SubmitCreate,
    );

    if let Some(err) = app.pair.active_tab().and_then(|t| t.form.error.clone()) {
        let avail = (btn.x - 8.0 - band.x).max(24.0);
        let shown = ellipsize(frame, &err, app.fonts.ui_small, avail);
        ui_text_small(
            frame,
            app,
            band.x + 2.0,
            Rect::new(band.x, btn.y, avail, 28.0),
            &shown,
            app.palette.warning,
            clip,
        );
    }
}

// ---------------------------------------------------------------------------
// 阶段 2：实时结对（顶部伙伴与同步卡 + 中部折行粘底时间线 + 底部 86px 紧凑输入卡）
// ---------------------------------------------------------------------------

fn draw_live_stage(app: &mut App, frame: &mut Frame<'_>, body: Rect) {
    let (x, d, inset, short) = content_column(body, 624.0);
    let title_h = if short { 28.0 } else { 32.0 };
    let gap = if short { 6.0 } else { 10.0 };
    let bottom_pad = if short { 8.0 } else { 14.0 };
    let peer_row_h = if short { 32.0 } else { 38.0 };
    let sync_row_h = if short { 26.0 } else { 30.0 };
    let peers_card_h = 2.0 * peer_row_h + sync_row_h;

    // 计算紧凑补充要求卡高度 `S`（基于当前宽度下真实折行行数 `2..=5` 与活动选区）。
    let selection = app.pair_active_selection();
    let has_selection = selection.is_some();
    let composer_inner_w = (d - 2.0 * inset).max(40.0);
    let wrapped_lines = measure_composer_wrapped_lines(app, frame, composer_inner_w);
    let steering_h = steering_card_height(wrapped_lines, has_selection);

    let y_top = body.y + 6.0;
    let peers_header = Rect::new(x, y_top, d, title_h);
    let peers_card = Rect::new(x, peers_header.bottom(), d, peers_card_h);

    let z_bottom = body.bottom() - bottom_pad;
    let steering_card = Rect::new(
        x,
        (z_bottom - steering_h).max(peers_card.bottom() + 90.0),
        d,
        steering_h,
    );

    let tl_top = peers_card.bottom() + gap;
    let tl_bottom = (steering_card.y - gap).max(tl_top + 48.0);
    let tl_header = Rect::new(x, tl_top, d, 36.0);
    let tl_viewport = Rect::new(
        x,
        tl_header.bottom(),
        d,
        (tl_bottom - tl_header.bottom()).max(0.0),
    );

    if let Some(tab) = app.pair.active_tab_mut() {
        tab.body_viewport = Rect::default();
        tab.body_content_h = 0.0;
    }

    frame.within(body, |frame| {
        draw_live_peers_card(
            app,
            frame,
            peers_header,
            peers_card,
            peer_row_h,
            sync_row_h,
            inset,
            body,
        );
        draw_live_timeline(app, frame, tl_header, tl_viewport, inset, body);
        draw_live_steering_card(
            app,
            frame,
            steering_card,
            selection.as_ref(),
            wrapped_lines,
            inset,
            body,
        );
    });
}

fn measure_composer_wrapped_lines(app: &mut App, frame: &mut Frame<'_>, width: f32) -> usize {
    let focused =
        app.focus == crate::app::Focus::Pair && app.pair.active_field == PairFieldId::Composer;
    let Some(slot) = app.pair.field_mut(PairFieldId::Composer) else {
        return 1;
    };
    let mut field = std::mem::take(slot);
    let wrap = wrap_area_field(app, frame, width.max(16.0), &mut field, focused);
    let count = wrap.lines().max(1);
    if let Some(slot) = app.pair.field_mut(PairFieldId::Composer) {
        *slot = field;
    }
    count
}

#[allow(clippy::too_many_arguments)]
fn draw_live_peers_card(
    app: &mut App,
    frame: &mut Frame<'_>,
    header: Rect,
    card: Rect,
    peer_row_h: f32,
    sync_row_h: f32,
    inset: f32,
    clip: Rect,
) {
    draw_section_title(
        app,
        frame,
        header.x,
        header.y,
        header.w,
        header.h,
        t!("pair-col-live"),
        clip,
    );
    let req_lbl = t!("pair-col-requirement");
    let rw = (frame.measure(Font::ui(app.fonts.ui_small), req_lbl) + 14.0).ceil();
    draw_ghost_button(
        app,
        frame,
        Rect::new(
            header.right() - rw,
            header.y + ((header.h - 24.0) / 2.0).round(),
            rw,
            24.0,
        ),
        req_lbl,
        app.palette.text_muted,
        clip,
        HitLayer::Panel,
        PairHit::PreviewRequirement,
    );

    frame.rect_clipped(card, RADIUS_GROUP, app.palette.group_bg, clip);
    let Some(snap) = app.pair.active_snapshot().cloned() else {
        return;
    };
    let (mx, my) = app.pair_mouse_position();

    for (idx, (peer, name, badge_idx)) in [
        (PairPeer::AgentA, &snap.agent_a_name, snap.agent_a_badge),
        (PairPeer::AgentB, &snap.agent_b_name, snap.agent_b_badge),
    ]
    .into_iter()
    .enumerate()
    {
        let row = Rect::new(card.x, card.y + idx as f32 * peer_row_h, card.w, peer_row_h);
        if idx > 0 {
            frame.rect_clipped(
                Rect::new(card.x + inset, row.y, (card.w - 2.0 * inset).max(0.0), 1.0),
                0.0,
                app.palette.separator,
                clip,
            );
        }
        let following = app.pair.follow.following() == Some(peer);
        let hovered = row.contains(mx, my);
        if following {
            frame.rect_clipped(
                row.inset(2.0, 2.0),
                RADIUS_ROW,
                app.palette.selected_inactive,
                clip,
            );
        } else if hovered {
            frame.rect_clipped(row.inset(2.0, 2.0), RADIUS_ROW, app.palette.hover, clip);
        }

        let badge = Rect::new(
            row.x + inset,
            row.y + ((row.h - 20.0) / 2.0).round(),
            20.0,
            20.0,
        );
        let initial = name
            .chars()
            .next()
            .map_or_else(|| "A".to_owned(), |c| c.to_uppercase().to_string());
        draw_employee_badge(app, frame, badge, badge_idx, &initial, clip);

        let sub = if following {
            t!("pair-following-badge", peer = name.as_str())
        } else {
            snap.presences
                .iter()
                .find(|p| p.peer == peer)
                .and_then(|p| {
                    p.active_file.as_ref().map(|file| match p.caret {
                        Some((line, _)) => format!("{}:{line}", file.display()),
                        None => file.display().to_string(),
                    })
                })
                .or_else(|| {
                    snap.dual_track
                        .edit_for(peer)
                        .filter(|a| a.active)
                        .or_else(|| snap.dual_track.thought_for(peer).filter(|a| a.active))
                        .map(|a| a.summary.clone())
                })
                .unwrap_or_else(|| t!("pair-track-idle").to_owned())
        };

        let tx = badge.right() + 8.0;
        let right_edge = row.right() - inset;
        let sub_col = if following {
            app.palette.accent
        } else {
            app.palette.text_muted
        };
        let name_w = frame.measure(Font::ui(app.fonts.ui), name);
        let avail_total = (right_edge - tx).max(40.0);
        let max_name = (avail_total * 0.45).max(52.0);
        let shown_name = ellipsize(frame, name, app.fonts.ui, max_name);
        let name_end = ui_text(frame, app, tx, row, &shown_name, app.palette.text, clip);

        let sub_avail = (right_edge - name_end - 10.0).max(24.0);
        let shown_sub = ellipsize(frame, &sub, app.fonts.ui_small, sub_avail);
        let sw = frame.measure(Font::ui(app.fonts.ui_small), &shown_sub);
        let sub_x = if card.w >= 488.0 {
            (tx + name_w.min(max_name) + 12.0).min(right_edge - sw)
        } else {
            (right_edge - sw).max(name_end + 8.0)
        };
        ui_text_small(frame, app, sub_x, row, &shown_sub, sub_col, clip);

        record_hit(
            app,
            HitLayer::Panel,
            row.intersect(clip),
            PairHit::ToggleFollowPeer(peer),
        );
    }

    // 底部 30px 可点击「✓ 已同步」行 -> 打开只读「同步状态」弹窗。
    let sync_row = Rect::new(card.x, card.y + 2.0 * peer_row_h, card.w, sync_row_h);
    frame.rect_clipped(
        Rect::new(
            card.x + inset,
            sync_row.y,
            (card.w - 2.0 * inset).max(0.0),
            1.0,
        ),
        0.0,
        app.palette.separator,
        clip,
    );
    let sync_hovered = sync_row.contains(mx, my);
    if sync_hovered {
        frame.rect_clipped(
            sync_row.inset(2.0, 2.0),
            RADIUS_ROW,
            app.palette.hover,
            clip,
        );
    }
    icons::check(
        frame,
        (sync_row.x + inset + 6.0, sync_row.y + sync_row.h / 2.0),
        9.0,
        app.palette.git_added,
        clip,
    );
    ui_text_small(
        frame,
        app,
        sync_row.x + inset + 18.0,
        sync_row,
        t!("pair-sync-ok"),
        if sync_hovered {
            app.palette.text
        } else {
            app.palette.text_muted
        },
        clip,
    );
    icons::chevron(
        frame,
        (
            sync_row.right() - inset - 4.0,
            sync_row.y + sync_row.h / 2.0,
        ),
        6.0,
        icons::Direction::Right,
        app.palette.text_dim,
        clip,
    );
    record_hit(
        app,
        HitLayer::Panel,
        sync_row.intersect(clip),
        PairHit::OpenSyncStatus,
    );
}

fn draw_live_timeline(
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

    let Some(snap) = app.pair.active_snapshot().cloned() else {
        return;
    };
    let entries: Vec<TimelineEntry> = snap
        .timeline
        .iter()
        .filter(|e| crate::app::pair::PairState::matches_timeline_filter(filter, &e.kind))
        .cloned()
        .collect();

    if entries.is_empty() {
        if let Some(tab) = app.pair.active_tab_mut() {
            tab.timeline_viewport = viewport;
            tab.timeline_content_h = 0.0;
            tab.timeline_rows.clear();
            tab.reconcile_timeline_scroll();
        }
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
        return;
    }

    // 为右侧 12px 快速滚动条轨道预留恒定宽度，避免跨过溢出临界点时文本反复重新折行。
    let list_w = (viewport.w - SCROLLBAR_HIT - 2.0).max(80.0);
    let text_w = (list_w - inset).max(60.0);

    // 逐条按真实折行测量高度，写入 `tab.timeline_rows` 并同步粘底/锚点滚动位置。
    let mut measured: Vec<(TimelineEntry, Vec<String>, f32, f32)> =
        Vec::with_capacity(entries.len());
    let mut cursor_y = 4.0_f32;
    let mut row_index: Vec<(u64, f32, f32)> = Vec::with_capacity(entries.len());
    for entry in entries {
        let wrapped = wrap_ui_lines(frame, &entry.content, app.fonts.ui, text_w);
        let body_h = wrapped.len().max(1) as f32 * 19.0;
        let row_h = (7.0 + 18.0 + 2.0 + body_h + 7.0).ceil();
        row_index.push((entry.seq, cursor_y, row_h));
        measured.push((entry, wrapped, cursor_y, row_h));
        cursor_y += row_h;
    }
    let content_h = cursor_y + 4.0;

    let (scroll, owner) = if let Some(tab) = app.pair.active_tab_mut() {
        tab.timeline_viewport = viewport;
        tab.timeline_content_h = content_h;
        tab.timeline_rows = row_index;
        tab.reconcile_timeline_scroll();
        let owner = (tab.id << 2) | (crate::app::pair::PairTaskTab::filter_index(filter) as u64);
        (tab.timeline_state().scroll, owner)
    } else {
        (0.0, 0)
    };

    let (mx, my) = app.pair_mouse_position();
    let show_loc = viewport.w >= 360.0;

    frame.within(viewport, |frame| {
        for (entry, lines, top_y, row_h) in &measured {
            let y = (viewport.y + *top_y - scroll).round();
            let row = Rect::new(viewport.x, y, list_w, *row_h);
            if row.bottom() < viewport.y || row.y > viewport.bottom() {
                continue;
            }
            let clickable = entry.jump_target.is_some();
            if clickable && row.contains(mx, my) {
                frame.rect_clipped(row, RADIUS_ROW, app.palette.hover, viewport);
            }

            // 上行（18px）：伙伴色点 + 名称 + 事件类别标签 + 可选文件位置。
            let top_row = Rect::new(row.x + 4.0, row.y + 7.0, (row.w - 8.0).max(40.0), 18.0);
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

            if show_loc && let Some(loc) = &entry.jump_target {
                let loc_text = format!("{}:{}", loc.rel_path.display(), loc.line);
                let avail_loc = (top_row.right() - rx).max(0.0);
                if avail_loc >= 48.0 {
                    let shown = ellipsize(frame, &loc_text, app.fonts.ui_small, avail_loc);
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

            // 下行（13px 正文，19px 行距，多行折行）。
            let mut ly = top_row.bottom() + 2.0;
            for line in lines {
                let lrect = Rect::new(row.x + 15.0, ly, (row.w - 19.0).max(20.0), 19.0);
                ui_text(frame, app, lrect.x, lrect, line, app.palette.text, viewport);
                ly += 19.0;
            }

            if let Some(jump) = &entry.jump_target {
                record_hit(
                    app,
                    HitLayer::Panel,
                    row.intersect(viewport),
                    PairHit::Jump(jump.clone()),
                );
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
}

/// 将单段文案按当前 UI 字体折行为不超过 `max_w` 的若干行（支持中英文混排与显式换行）。
fn wrap_ui_lines(frame: &mut Frame<'_>, text: &str, size: f32, max_w: f32) -> Vec<String> {
    let font = Font::ui(size);
    let mut out = Vec::new();
    for raw_line in text.split('\n') {
        if raw_line.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut current = String::new();
        for ch in raw_line.chars() {
            current.push(ch);
            if frame.measure(font, &current) > max_w && current.chars().count() > 1 {
                current.pop();
                out.push(std::mem::take(&mut current));
                current.push(ch);
            }
        }
        if !current.is_empty() {
            out.push(current);
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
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

/// 阶段 2 · 底部 `86px` 无标题紧凑「补充要求」输入卡（可选 28px 选区行 + 2..5 行自适应输入 + 36px 动作带）。
#[allow(clippy::too_many_arguments)]
fn draw_live_steering_card(
    app: &mut App,
    frame: &mut Frame<'_>,
    card: Rect,
    selection: Option<&wincco_pair::SelectionContext>,
    _wrapped_lines: usize,
    inset: f32,
    clip: Rect,
) {
    let focused =
        app.focus == crate::app::Focus::Pair && app.pair.active_field == PairFieldId::Composer;
    if focused {
        frame.rect_clipped(
            card.inset(-1.5, -1.5),
            RADIUS_GROUP + 1.5,
            app.palette.accent,
            clip,
        );
    }
    frame.rect_clipped(card, RADIUS_GROUP, app.palette.group_bg, clip);

    let (mx, my) = app.pair_mouse_position();
    let mut y = card.y;

    // 1. 可选 28px 活动编辑器选区芯片行（4px 上留白 + 24px 芯片）。
    if let Some(sel) = selection {
        let chip = Rect::new(card.x + 8.0, y + 4.0, (card.w - 16.0).max(40.0), 24.0);
        frame.rect_clipped(chip, RADIUS_ROW, app.palette.editor_bg, clip);
        let label = format!(
            "{}:{}-{}",
            sel.rel_path.display(),
            sel.start_line,
            sel.end_line
        );
        let close_r = Rect::new(chip.right() - 20.0, chip.y + 4.0, 16.0, 16.0);
        let shown = ellipsize(
            frame,
            &label,
            app.fonts.ui_small,
            (close_r.x - chip.x - 12.0).max(16.0),
        );
        ui_text_small(
            frame,
            app,
            chip.x + 8.0,
            chip,
            &shown,
            app.palette.accent,
            clip,
        );
        record_hit(
            app,
            HitLayer::Panel,
            chip.intersect(clip),
            PairHit::Jump(wincco_pair::JumpLocation {
                rel_path: sel.rel_path.clone(),
                line: sel.start_line,
            }),
        );
        let close_hov = close_r.contains(mx, my);
        if close_hov {
            frame.rect_clipped(close_r, close_r.h / 2.0, app.palette.hover, clip);
        }
        icons::close(
            frame,
            center(close_r),
            5.5,
            if close_hov {
                app.palette.text
            } else {
                app.palette.text_dim
            },
            clip,
        );
        record_hit(
            app,
            HitLayer::Panel,
            close_r.intersect(clip),
            PairHit::DismissSelectionChip,
        );
        y += 28.0;
    }

    // 2. 中部 `M = 50..=104px` 多行自适应输入区（上下内缩 7px，第 6 行起内部纵向滚动）。
    let action_h = 36.0;
    let action_bar = Rect::new(card.x, card.bottom() - action_h, card.w, action_h);
    let input_rect = Rect::new(card.x, y, card.w, (action_bar.y - y).max(24.0));
    app.pair.composer_rect = input_rect;

    if let Some(slot) = app.pair.field_mut(PairFieldId::Composer) {
        let mut field = std::mem::take(slot);
        let area = Rect::new(
            input_rect.x + inset,
            input_rect.y + 7.0,
            (input_rect.w - 2.0 * inset).max(16.0),
            (input_rect.h - 14.0).max(16.0),
        )
        .intersect(clip);
        let wrap = wrap_area_field(app, frame, area.w.max(16.0), &mut field, focused);
        let caret = draw_area_field(
            app,
            frame,
            area,
            &mut field,
            wrap,
            t!("pair-composer-placeholder"),
            focused,
        );
        if let Some(slot) = app.pair.field_mut(PairFieldId::Composer) {
            *slot = field;
        }
        if let Some(caret) = caret {
            app.ime.cursor = Some(caret);
        }
        record_hit(
            app,
            HitLayer::Panel,
            input_rect.intersect(clip),
            PairHit::Field(PairFieldId::Composer),
        );
    }

    // 3. 底部 36px 动作带（顶边 1px 细线左右内缩 8px，接收人 `双方 ⌄` + `发送` + `完成开发`）。
    frame.rect_clipped(
        Rect::new(
            action_bar.x + 8.0,
            action_bar.y,
            (action_bar.w - 16.0).max(0.0),
            1.0,
        ),
        0.0,
        app.palette.separator,
        clip,
    );

    let has_text = app
        .pair
        .active_tab()
        .is_some_and(|t| !t.composer.text().trim().is_empty());
    let busy_finishing = app
        .pair
        .active_tab()
        .is_some_and(|t| t.busy == Some(PairBusy::Finishing));

    let finish_lbl = if busy_finishing {
        t!("pair-btn-finishing")
    } else {
        t!("pair-btn-finish")
    };
    let send_lbl = t!("pair-composer-send");
    let finish_w = (frame.measure(Font::ui(app.fonts.ui_small), finish_lbl) + 18.0)
        .max(68.0)
        .ceil();
    let send_w = (frame.measure(Font::ui(app.fonts.ui_small), send_lbl) + 18.0)
        .max(48.0)
        .ceil();
    let btn_y = action_bar.y + 5.0;
    let finish_rect = Rect::new(action_bar.right() - 8.0 - finish_w, btn_y, finish_w, 26.0);
    let send_rect = Rect::new(finish_rect.x - 6.0 - send_w, btn_y, send_w, 26.0);

    let target = app
        .pair
        .active_tab()
        .map_or(TargetPeer::Both, |t| t.composer_target);
    let rec_lbl = recipient_display_label(app, target);
    let avail_rec = (send_rect.x - 10.0 - (action_bar.x + 8.0)).max(0.0);
    let rec_pad = recipient_popup_padding();
    let shown_rec = truncate_end(
        frame,
        &rec_lbl,
        app.fonts.ui,
        (avail_rec - rec_pad).max(0.0),
    );
    let rec_w = recipient_popup_width(frame.measure(Font::ui(app.fonts.ui), &shown_rec), avail_rec);
    let rec_x = if card.w >= 520.0 {
        (send_rect.x - 10.0 - rec_w).max(action_bar.x + 8.0)
    } else {
        action_bar.x + 8.0
    };
    let rec_rect = Rect::new(rec_x, btn_y, rec_w, 26.0);
    app.pair.recipient_rect = rec_rect;
    controls::popup_value(
        app,
        frame,
        rec_rect,
        &shown_rec,
        false,
        rec_rect.contains(mx, my),
        clip,
    );
    record_hit(
        app,
        HitLayer::Panel,
        rec_rect.intersect(clip),
        PairHit::OpenRecipientDropdown,
    );

    draw_pair_button(
        app,
        frame,
        send_rect,
        send_lbl,
        false,
        !has_text,
        clip,
        HitLayer::Panel,
        PairHit::SendComposer,
    );
    draw_pair_button(
        app,
        frame,
        finish_rect,
        finish_lbl,
        true,
        busy_finishing,
        clip,
        HitLayer::Panel,
        PairHit::RequestFinish,
    );
}

// ---------------------------------------------------------------------------
// 阶段 3 / 4：交付与已交付（更改的文件 -> 验证输出 -> 交付信息 + 动作）
// ---------------------------------------------------------------------------

fn draw_delivery_stage(app: &mut App, frame: &mut Frame<'_>, body: Rect) {
    let (x, d, inset, short) = content_column(body, 624.0);
    let title_h = if short { 28.0 } else { 32.0 };
    let gap = if short { 6.0 } else { 10.0 };
    let row_h = if short { 32.0 } else { 36.0 };

    let delivered = app.pair.active_tab().and_then(|t| t.delivered.clone());
    let is_delivered = delivered.is_some();
    let files_count = app
        .pair
        .active_snapshot()
        .and_then(|s| s.preview.as_ref())
        .map_or(0, |p| p.changed_files.len());
    let files_max_h = if short {
        84.0
    } else {
        (0.23 * body.h).clamp(64.0, 226.0)
    };
    let files_h = if files_count == 0 {
        40.0
    } else {
        (8.0 + 28.0 * files_count as f32).min(files_max_h).round()
    };

    let delivery_rows = if is_delivered { 3.0 } else { 4.0 };
    let delivery_card_h = delivery_rows * row_h;
    let delivery_block_h = title_h + delivery_card_h + 38.0;

    let k = (body.h - 20.0).clamp(370.0, 680.0);
    let y_top = body.y + 6.0;
    let z_bottom = (y_top + k).min(body.bottom() - 8.0);

    let files_header = Rect::new(x, y_top, d, title_h);
    let files_card = Rect::new(x, files_header.bottom(), d, files_h);

    let delivery_top =
        (z_bottom - delivery_block_h).max(files_card.bottom() + gap + title_h + 64.0 + gap);
    let out_header = Rect::new(x, files_card.bottom() + gap, d, title_h);
    let out_card = Rect::new(
        x,
        out_header.bottom(),
        d,
        (delivery_top - gap - out_header.bottom()).max(64.0),
    );
    let delivery_header = Rect::new(x, delivery_top, d, title_h);
    let delivery_card = Rect::new(x, delivery_header.bottom(), d, delivery_card_h);
    let action_band = Rect::new(x, delivery_card.bottom(), d, 38.0);

    let total_h = (action_band.bottom() - body.y + 16.0).max(0.0);
    if let Some(tab) = app.pair.active_tab_mut() {
        tab.body_viewport = body;
        tab.body_content_h = total_h;
        let max_scroll = (total_h - body.h).max(0.0);
        tab.body_scroll = tab.body_scroll.clamp(0.0, max_scroll);
    }
    let scroll = app.pair.active_tab().map_or(0.0, |t| t.body_scroll);
    let shift = |r: Rect| Rect::new(r.x, (r.y - scroll).round(), r.w, r.h);

    frame.within(body, |frame| {
        draw_delivery_files_card(
            app,
            frame,
            shift(files_header),
            shift(files_card),
            inset,
            body,
        );
        draw_delivery_output_card(
            app,
            frame,
            shift(out_header),
            shift(out_card),
            is_delivered,
            inset,
            body,
        );
        draw_delivery_actions_card(
            app,
            frame,
            shift(delivery_header),
            shift(delivery_card),
            shift(action_band),
            delivered.as_ref(),
            row_h,
            inset,
            body,
        );
    });
}

fn draw_delivery_files_card(
    app: &mut App,
    frame: &mut Frame<'_>,
    header: Rect,
    card: Rect,
    inset: f32,
    clip: Rect,
) {
    draw_section_title(
        app,
        frame,
        header.x,
        header.y,
        header.w,
        header.h,
        t!("pair-col-changed-files"),
        clip,
    );
    let req_lbl = t!("pair-col-requirement");
    let rw = (frame.measure(Font::ui(app.fonts.ui_small), req_lbl) + 14.0).ceil();
    draw_ghost_button(
        app,
        frame,
        Rect::new(
            header.right() - rw,
            header.y + ((header.h - 24.0) / 2.0).round(),
            rw,
            24.0,
        ),
        req_lbl,
        app.palette.text_muted,
        clip,
        HitLayer::Panel,
        PairHit::PreviewRequirement,
    );

    frame.rect_clipped(card, RADIUS_GROUP, app.palette.group_bg, clip);
    let preview = app.pair.active_snapshot().and_then(|s| s.preview.clone());
    let Some(preview) = preview else {
        ui_text_small(
            frame,
            app,
            card.x + inset,
            card,
            t!("pair-delivery-no-changes"),
            app.palette.text_muted,
            clip,
        );
        return;
    };
    if preview.changed_files.is_empty() {
        ui_text_small(
            frame,
            app,
            card.x + inset,
            card,
            t!("pair-delivery-no-changes"),
            app.palette.text_muted,
            clip,
        );
        return;
    }

    let content_h = 8.0 + 28.0 * preview.changed_files.len() as f32;
    if let Some(tab) = app.pair.active_tab_mut() {
        tab.files_viewport = card;
        tab.files_content_h = content_h;
        tab.files_scroll = tab.files_scroll.clamp(0.0, (content_h - card.h).max(0.0));
    }
    let scroll = app.pair.active_tab().map_or(0.0, |t| t.files_scroll);
    let (mx, my) = app.pair_mouse_position();

    frame.within(card.intersect(clip), |frame| {
        let mut y = card.y + 4.0 - scroll;
        for file in &preview.changed_files {
            let row = Rect::new(card.x + 4.0, y, (card.w - 8.0).max(40.0), 26.0);
            if row.bottom() >= card.y && row.y <= card.bottom() {
                if row.contains(mx, my) {
                    frame.rect_clipped(row, RADIUS_ROW, app.palette.hover, card);
                }
                let (badge, col_kind) = match file.kind {
                    ChangedFileKind::Added => ("A", app.palette.git_added),
                    ChangedFileKind::Modified => ("M", app.palette.git_modified),
                    ChangedFileKind::Deleted => ("D", app.palette.error),
                    ChangedFileKind::Renamed => ("R", app.palette.accent),
                };
                ui_text_small(frame, app, row.x + inset - 4.0, row, badge, col_kind, card);
                let path_str = file.path.display().to_string();
                let avail = (row.right() - inset - (row.x + inset + 14.0)).max(24.0);
                let shown = ellipsize(frame, &path_str, app.fonts.ui_small, avail);
                ui_text_small(
                    frame,
                    app,
                    row.x + inset + 14.0,
                    row,
                    &shown,
                    app.palette.text,
                    card,
                );
                record_hit(
                    app,
                    HitLayer::Panel,
                    row.intersect(card).intersect(clip),
                    PairHit::DeliveryOpenFile(file.path.clone()),
                );
            }
            y += 28.0;
        }
    });
}

fn draw_delivery_output_card(
    app: &mut App,
    frame: &mut Frame<'_>,
    header: Rect,
    card: Rect,
    is_delivered: bool,
    inset: f32,
    clip: Rect,
) {
    draw_section_title(
        app,
        frame,
        header.x,
        header.y,
        header.w,
        header.h,
        t!("pair-col-verify-output"),
        clip,
    );
    if !is_delivered {
        let rev_lbl = t!("pair-btn-reverify");
        let rw = (frame.measure(Font::ui(app.fonts.ui_small), rev_lbl) + 16.0).ceil();
        draw_ghost_button(
            app,
            frame,
            Rect::new(
                header.right() - rw,
                header.y + ((header.h - 24.0) / 2.0).round(),
                rw,
                24.0,
            ),
            rev_lbl,
            app.palette.text_muted,
            clip,
            HitLayer::Panel,
            PairHit::Reverify,
        );
    }

    frame.rect_clipped(card, RADIUS_GROUP, app.palette.group_bg, clip);
    let output = app
        .pair
        .active_snapshot()
        .and_then(|s| s.preview.as_ref())
        .and_then(|p| p.test_result.as_ref())
        .map(|run| {
            let mut txt = String::new();
            if !run.stdout.trim().is_empty() {
                txt.push_str(run.stdout.trim_end());
            }
            if !run.stderr.trim().is_empty() {
                if !txt.is_empty() {
                    txt.push('\n');
                }
                txt.push_str(run.stderr.trim_end());
            }
            txt
        })
        .unwrap_or_default();

    if output.is_empty() {
        ui_text_small(
            frame,
            app,
            card.x + inset,
            Rect::new(
                card.x + inset,
                card.y + 10.0,
                (card.w - 2.0 * inset).max(20.0),
                20.0,
            ),
            t!("pair-delivery-test-none"),
            app.palette.text_muted,
            card.intersect(clip),
        );
        return;
    }

    let line_h = 18.0;
    let line_count = output.lines().count();
    let content_h = 20.0 + line_count as f32 * line_h;
    if let Some(tab) = app.pair.active_tab_mut() {
        tab.output_viewport = card;
        tab.output_content_h = content_h;
        tab.output_scroll = tab.output_scroll.clamp(0.0, (content_h - card.h).max(0.0));
    }
    let scroll = app.pair.active_tab().map_or(0.0, |t| t.output_scroll);

    frame.within(card.intersect(clip), |frame| {
        let mut y = card.y + 10.0 - scroll;
        for line in output.lines() {
            let row = Rect::new(card.x + inset, y, (card.w - 2.0 * inset).max(20.0), line_h);
            if row.bottom() >= card.y && row.y <= card.bottom() {
                mono_label(
                    frame,
                    app,
                    app.fonts.ui_small,
                    (row.x, row),
                    line,
                    app.palette.text,
                    card,
                );
            }
            y += line_h;
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn draw_delivery_actions_card(
    app: &mut App,
    frame: &mut Frame<'_>,
    header: Rect,
    card: Rect,
    band: Rect,
    delivered: Option<&DeliveredBranch>,
    row_h: f32,
    inset: f32,
    clip: Rect,
) {
    draw_section_title(
        app,
        frame,
        header.x,
        header.y,
        header.w,
        header.h,
        t!("pair-col-delivery"),
        clip,
    );
    frame.rect_clipped(card, RADIUS_GROUP, app.palette.group_bg, clip);

    let narrow = card.w < 340.0;
    let label_w = if narrow { 54.0 } else { 64.0 };
    let label_gap = if narrow { 6.0 } else { 8.0 };
    let field_inset = if narrow { 5.0 } else { 8.0 };
    let val_x = card.x + inset + label_w + label_gap;
    let val_w = (card.right() - inset - val_x).max(60.0);

    if let Some(delivered) = delivered {
        let sha = delivered.commit_oid.chars().take(7).collect::<String>();
        let rows = [
            (
                t!("pair-delivery-field-status"),
                t!("pair-delivered-title").to_owned(),
                app.palette.git_added,
            ),
            (
                t!("pair-delivery-field-branch"),
                delivered.target_branch.clone(),
                app.palette.text,
            ),
            (t!("pair-delivery-field-base"), sha, app.palette.text_muted),
        ];
        for (idx, (lbl, val, col)) in rows.into_iter().enumerate() {
            let row = Rect::new(card.x, card.y + idx as f32 * row_h, card.w, row_h);
            if idx > 0 {
                frame.rect_clipped(
                    Rect::new(card.x + inset, row.y, (card.w - 2.0 * inset).max(0.0), 1.0),
                    0.0,
                    app.palette.separator,
                    clip,
                );
            }
            ui_text_small(
                frame,
                app,
                card.x + inset,
                row,
                lbl,
                app.palette.text_muted,
                clip,
            );
            let shown = ellipsize(frame, &val, app.fonts.ui_small, val_w);
            let w = frame
                .measure(Font::mono(app.fonts.ui_small), &shown)
                .min(val_w);
            mono_label(
                frame,
                app,
                app.fonts.ui_small,
                ((val_x + val_w - w).max(val_x), row),
                &shown,
                col,
                clip,
            );
        }

        let new_lbl = t!("pair-btn-new-pair");
        let loc_lbl = t!("pair-btn-locate-branch");
        let nw = (frame.measure(Font::ui(app.fonts.ui_small), new_lbl) + 20.0)
            .max(76.0)
            .ceil();
        let lw = (frame.measure(Font::ui(app.fonts.ui_small), loc_lbl) + 20.0)
            .max(76.0)
            .ceil();
        let new_btn = Rect::new(band.right() - nw, band.y + 10.0, nw, 28.0);
        let loc_btn = Rect::new(new_btn.x - 6.0 - lw, band.y + 10.0, lw, 28.0);
        draw_pair_button(
            app,
            frame,
            loc_btn,
            loc_lbl,
            false,
            false,
            clip,
            HitLayer::Panel,
            PairHit::LocateDeliveredBranch,
        );
        draw_pair_button(
            app,
            frame,
            new_btn,
            new_lbl,
            true,
            false,
            clip,
            HitLayer::Panel,
            PairHit::NewTab,
        );
        return;
    }

    let snap = app.pair.active_snapshot().cloned();
    // 行 0：验证状态
    let row0 = Rect::new(card.x, card.y, card.w, row_h);
    ui_text_small(
        frame,
        app,
        card.x + inset,
        row0,
        t!("pair-delivery-field-status"),
        app.palette.text_muted,
        clip,
    );
    let (status_text, status_col) = match snap
        .as_ref()
        .and_then(|s| s.preview.as_ref())
        .and_then(|p| p.test_result.as_ref())
    {
        Some(run) if run.timed_out => (
            t!("pair-delivery-test-timeout").to_owned(),
            app.palette.warning,
        ),
        Some(run) if run.passed => (
            t!(
                "pair-delivery-test-passed",
                code = run.exit_code.unwrap_or(0)
            ),
            app.palette.git_added,
        ),
        Some(run) => (
            t!(
                "pair-delivery-test-failed",
                code = run.exit_code.unwrap_or(-1)
            ),
            app.palette.error,
        ),
        None => (
            t!("pair-delivery-test-none").to_owned(),
            app.palette.text_muted,
        ),
    };
    let shown_status = ellipsize(frame, &status_text, app.fonts.ui_small, val_w);
    let sw = frame
        .measure(Font::ui(app.fonts.ui_small), &shown_status)
        .min(val_w);
    ui_text_small(
        frame,
        app,
        (val_x + val_w - sw).max(val_x),
        row0,
        &shown_status,
        status_col,
        clip,
    );

    // 行 1：可编辑目标分支（`PairFieldId::DeliveryBranch`）
    let row1 = Rect::new(card.x, card.y + row_h, card.w, row_h);
    frame.rect_clipped(
        Rect::new(card.x + inset, row1.y, (card.w - 2.0 * inset).max(0.0), 1.0),
        0.0,
        app.palette.separator,
        clip,
    );
    ui_text_small(
        frame,
        app,
        card.x + inset,
        row1,
        t!("pair-delivery-field-branch"),
        app.palette.text_muted,
        clip,
    );
    let branch_rect = Rect::new(val_x, row1.y + ((row1.h - 26.0) / 2.0).round(), val_w, 26.0);
    draw_resting_mono_field(
        app,
        frame,
        branch_rect,
        PairFieldId::DeliveryBranch,
        t!("pair-field-target-branch-placeholder"),
        field_inset,
        clip,
        HitLayer::Panel,
    );

    // 行 2：基线提交（只读短 OID）
    let row2 = Rect::new(card.x, card.y + 2.0 * row_h, card.w, row_h);
    frame.rect_clipped(
        Rect::new(card.x + inset, row2.y, (card.w - 2.0 * inset).max(0.0), 1.0),
        0.0,
        app.palette.separator,
        clip,
    );
    ui_text_small(
        frame,
        app,
        card.x + inset,
        row2,
        t!("pair-delivery-field-base"),
        app.palette.text_muted,
        clip,
    );
    let base_sha: String = snap
        .as_ref()
        .map(|s| s.base_oid.chars().take(7).collect())
        .unwrap_or_else(|| "—".to_owned());
    let bw = frame
        .measure(Font::mono(app.fonts.ui_small), &base_sha)
        .min(val_w);
    mono_label(
        frame,
        app,
        app.fonts.ui_small,
        ((val_x + val_w - bw).max(val_x), row2),
        &base_sha,
        app.palette.text_muted,
        clip,
    );

    // 行 3：提交说明（`PairFieldId::CommitMessage`）
    let row3 = Rect::new(card.x, card.y + 3.0 * row_h, card.w, row_h);
    frame.rect_clipped(
        Rect::new(card.x + inset, row3.y, (card.w - 2.0 * inset).max(0.0), 1.0),
        0.0,
        app.palette.separator,
        clip,
    );
    ui_text_small(
        frame,
        app,
        card.x + inset,
        row3,
        t!("pair-delivery-field-commit"),
        app.palette.text_muted,
        clip,
    );
    let commit_rect = Rect::new(val_x, row3.y + ((row3.h - 26.0) / 2.0).round(), val_w, 26.0);
    draw_pair_input(
        app,
        frame,
        commit_rect,
        app.palette.editor_bg,
        PairFieldId::CommitMessage,
        t!("pair-delivery-commit-placeholder"),
        false,
        clip,
        HitLayer::Panel,
    );

    // 底部动作带：左显示交付错误，右为「继续开发」「创建本地分支」。
    let busy = app.pair.active_tab().is_some_and(|t| t.busy.is_some());
    let deliver_lbl = if app
        .pair
        .active_tab()
        .is_some_and(|t| t.busy == Some(PairBusy::Delivering))
    {
        t!("pair-delivery-btn-delivering")
    } else {
        t!("pair-delivery-btn-deliver")
    };
    let resume_lbl = t!("pair-delivery-btn-resume");
    let dw = (frame.measure(Font::ui(app.fonts.ui_small), deliver_lbl) + 20.0)
        .max(88.0)
        .ceil();
    let rw = (frame.measure(Font::ui(app.fonts.ui_small), resume_lbl) + 18.0)
        .max(68.0)
        .ceil();
    let deliver_btn = Rect::new(band.right() - dw, band.y + 10.0, dw, 28.0);
    let resume_btn = Rect::new(deliver_btn.x - 6.0 - rw, band.y + 10.0, rw, 28.0);

    if let Some(err) = app.pair.active_tab().and_then(|t| t.delivery_error.clone()) {
        let avail = (resume_btn.x - 8.0 - band.x).max(24.0);
        let shown = ellipsize(frame, &err, app.fonts.ui_small, avail);
        ui_text_small(
            frame,
            app,
            band.x + 2.0,
            Rect::new(band.x, deliver_btn.y, avail, 28.0),
            &shown,
            app.palette.warning,
            clip,
        );
    }

    draw_pair_button(
        app,
        frame,
        resume_btn,
        resume_lbl,
        false,
        busy,
        clip,
        HitLayer::Panel,
        PairHit::DeliveryResume,
    );
    draw_pair_button(
        app,
        frame,
        deliver_btn,
        deliver_lbl,
        true,
        busy,
        clip,
        HitLayer::Panel,
        PairHit::DeliveryCommit,
    );
}

fn collect_source_chips(app: &App) -> Vec<(SourceKind, String)> {
    let Some(tab) = app.pair.active_tab() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(issue) = &tab.form.selected_issue {
        out.push((
            SourceKind::Issue,
            format!("#{} · {}", issue.number, issue.title),
        ));
    }
    for (idx, file) in tab.form.attached_files.iter().enumerate() {
        out.push((SourceKind::File(idx), file.rel_display.clone()));
    }
    out
}

pub(in crate::view) fn recipient_display_label(app: &App, target: TargetPeer) -> String {
    match target {
        TargetPeer::Both => t!("pair-target-both").to_owned(),
        TargetPeer::AgentA => app.pair.peer_display_name(PairPeer::AgentA),
        TargetPeer::AgentB => app.pair.peer_display_name(PairPeer::AgentB),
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

/// 返回实时结对接收人 `controls::popup_value` 的水平总内边距（左 10 + 箭头与间距 16 + 右侧 `SETTINGS_GLYPH_PAD`），
/// 与 `view/workspace/start.rs::draw_dropdown` 完全对齐。
#[must_use]
pub(in crate::view) fn recipient_popup_padding() -> f32 {
    10.0 + 16.0 + crate::theme::SETTINGS_GLYPH_PAD
}

/// 根据 `Font::ui(app.fonts.ui)` 测得的文本宽度与可用空间，计算接收人 `popup_value` 控件宽度。
#[must_use]
pub(in crate::view) fn recipient_popup_width(text_w: f32, avail_rec: f32) -> f32 {
    (recipient_popup_padding() + text_w).ceil().min(avail_rec)
}
