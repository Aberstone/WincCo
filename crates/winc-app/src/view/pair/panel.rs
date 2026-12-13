//! Agent 结对底部停靠多标签面板绘制（V3 统一控件规范）。
//!
//! 参照 `view/git/panel.rs`、`view/git/log.rs`、`view/git/commit.rs` 与 `view/controls.rs`：
//! - 顶栏 `32px`（底边 1px `p.separator`）：左侧为可关闭多标签 `[新建结对 ×]` / `[<branch> ×]` 与 `+` 新建按钮，
//!   右侧仅保留「最大化/还原」与「隐藏」两个 `24×24` 按钮（无齿轮图标、无游离状态文本）；
//! - 栏底直接三栏水平划分（连续 1px `p.separator` 竖线），每栏自有 `32px` 栏头（1px 下边线）与独立滚动正文；
//! - 窄窗（`<= 680px`）自动切换为单列纵排并在面板内滚动，不撑宽窗口。

use cpui_render::{Color, Font, Frame, Rect};
use winc_i18n::t;
use wincco_pair::{
    ChangedFileKind, DeliveredBranch, DeliveryPreview, PairPeer, PeerIntentKind, TargetPeer,
    TimelineActor, TimelineEntry, TimelineEventKind,
};

use super::{
    HitLayer, draw_employee_badge, draw_ghost_button, draw_pair_button, draw_pair_input,
    draw_pill_tag, peer_colors, record_hit,
};
use crate::app::App;
use crate::app::pair::{
    PAIR_PANEL_HEADER, PairBusy, PairFieldId, PairHit, PairTaskStage, PairTimelineFilter,
    SourceKind,
};
use crate::theme::{RADIUS_ROW, RADIUS_TAB};
use crate::view::{
    center, controls, draw_button, ellipsize, icons, mono_label, ui_text, ui_text_small,
};

/// 标题行按钮边长（逻辑像素，与 Git 面板一致）。
const HEADER_BTN: f32 = 24.0;
/// 标签与按钮间距。
const HEADER_GAP: f32 = 4.0;
/// 标签内文字左缩进。
const TAB_PAD: f32 = 10.0;
/// 标签内 `×` 关闭热区宽度（16×16）。
const TAB_CLOSE: f32 = 16.0;
/// 文字与关闭盒、关闭盒与标签右缘的间距。
const TAB_INNER: f32 = 4.0;
/// 单个标签最大宽度。
const TAB_MAX: f32 = 220.0;
/// 三栏各自独立的栏头高度。
const COL_HEADER_H: f32 = 32.0;

/// 绘制 Agent 结对底部面板（面板打开或展开/收起过渡期间绘制）。
pub(in crate::view) fn draw_pair_panel(app: &mut App, frame: &mut Frame<'_>) {
    if !app.pair_enabled() || app.layout.pair_panel.h <= 0.0 || app.pair.tabs.is_empty() {
        return;
    }
    let card = app.layout.pair_panel;
    frame.surface(card, app.palette.editor_bg);

    let header = Rect::new(card.x, card.y, card.w, PAIR_PANEL_HEADER);
    let shown = app.pair_panel_shown();

    let buttons_left = draw_header_buttons(app, frame, header, shown);
    draw_header_tabs(
        app,
        frame,
        Rect::new(
            header.x,
            header.y,
            (buttons_left - header.x).max(0.0),
            header.h,
        ),
        shown,
    );
    frame.rect(
        Rect::new(card.x, header.bottom() - 1.0, card.w, 1.0),
        app.palette.separator,
    );

    let body = Rect::new(
        card.x,
        header.bottom(),
        card.w,
        (card.h - PAIR_PANEL_HEADER).max(0.0),
    );
    if body.h <= 4.0 {
        return;
    }

    let kept_hits = (!shown).then(|| std::mem::take(&mut app.pair.panel_hits));
    let Some(stage) = app.pair.active_tab().map(|t| t.stage()) else {
        return;
    };

    if body.w <= 680.0 {
        draw_stacked_body(app, frame, body, stage);
    } else {
        draw_three_column_body(app, frame, body, stage);
    }

    if let Some(kept) = kept_hits {
        app.pair.panel_hits = kept;
    }
}

/// 绘制标题行右侧仅有的两个按钮：隐藏（`⤓`）与最大化/还原（`⤢`/`⤡`），返回最左按钮左边缘横坐标。
fn draw_header_buttons(app: &mut App, frame: &mut Frame<'_>, header: Rect, record: bool) -> f32 {
    let (mx, my) = app.pair_mouse_position();
    let y = header.y + (header.h - HEADER_BTN) / 2.0;
    let slot = |i: usize| {
        let x = header.right() - 8.0 - (i + 1) as f32 * HEADER_BTN - i as f32 * HEADER_GAP;
        Rect::new(x, y, HEADER_BTN, HEADER_BTN)
    };
    let items = [PairHit::HidePanel, PairHit::MaximizePanel];
    for (i, hit) in items.iter().enumerate() {
        let rect = slot(i);
        let hovered = record && rect.contains(mx, my);
        let text_col = app.palette.text;
        let muted_col = app.palette.text_muted;
        draw_button(frame, &app.palette, rect, header, hovered, false);
        let color = if hovered { text_col } else { muted_col };
        let c = center(rect);
        match hit {
            PairHit::HidePanel => icons::collapse(frame, c, icons::Direction::Down, color, header),
            PairHit::MaximizePanel if app.pair.panel_full => icons::shrink(frame, c, color, header),
            PairHit::MaximizePanel => icons::expand(frame, c, color, header),
            _ => {}
        }
        if record {
            record_hit(app, HitLayer::Panel, rect.intersect(header), hit.clone());
        }
    }
    slot(items.len() - 1).x - HEADER_GAP
}

/// 绘制标题行左侧可关闭多标签与紧随其后的 `24×24` `+` 新建按钮。
fn draw_header_tabs(app: &mut App, frame: &mut Frame<'_>, area: Rect, record: bool) {
    let size = app.fonts.ui_small;
    let y = area.y + (area.h - HEADER_BTN) / 2.0;
    let chrome = TAB_PAD + 2.0 * TAB_INNER + TAB_CLOSE;
    let (mx, my) = app.pair_mouse_position();
    let selected_inactive = app.palette.selected_inactive;
    let hover_col = app.palette.hover;
    let text_col = app.palette.text;
    let muted_col = app.palette.text_muted;
    let dim_col = app.palette.text_dim;

    let tab_infos: Vec<(u64, String, f32)> = app
        .pair
        .tabs
        .iter()
        .map(|tab| {
            let title = tab.tab_title();
            let shown = ellipsize(frame, &title, size, TAB_MAX - chrome).into_owned();
            let w = (frame.measure(Font::ui(size), &shown) + chrome).min(TAB_MAX);
            (tab.id, shown, w)
        })
        .collect();

    let active_id = app.pair.active_tab_id;
    let active_idx = tab_infos
        .iter()
        .position(|(id, _, _)| *id == active_id)
        .unwrap_or(0);

    // 先为紧邻标签组末尾的 `24×24` `+` 按钮留出位置，避免标签过多时挤掉 `+` 按钮。
    let tabs_room = (area.w - 8.0 - HEADER_BTN - HEADER_GAP).max(0.0);
    let mut start = active_idx;
    let mut used = tab_infos.get(start).map_or(0.0, |(_, _, w)| *w);
    while start > 0 && used + HEADER_GAP + tab_infos[start - 1].2 <= tabs_room {
        start -= 1;
        used += HEADER_GAP + tab_infos[start].2;
    }

    let tabs_clip = Rect::new(area.x + 8.0, area.y, tabs_room, area.h);
    let mut x = tabs_clip.x;
    for (idx, (id, text, w)) in tab_infos.iter().enumerate().skip(start) {
        if x + *w > tabs_clip.right() && idx != active_idx {
            break;
        }
        let tab_rect = Rect::new(x, y, (*w).min((tabs_clip.right() - x).max(0.0)), HEADER_BTN);
        let close_rect = Rect::new(
            tab_rect.right() - TAB_INNER - TAB_CLOSE,
            y + (HEADER_BTN - TAB_CLOSE) / 2.0,
            TAB_CLOSE,
            TAB_CLOSE,
        );
        let is_active = *id == active_id;
        let tab_hovered = record && tab_rect.contains(mx, my);
        let close_hovered = record && close_rect.contains(mx, my);

        let fill = if is_active {
            Some(selected_inactive)
        } else if tab_hovered {
            Some(hover_col)
        } else {
            None
        };
        if let Some(fill) = fill {
            frame.rect_clipped(tab_rect, RADIUS_ROW, fill, tabs_clip);
        }
        let text_color = if is_active || tab_hovered {
            text_col
        } else {
            muted_col
        };
        ui_text_small(
            frame,
            app,
            tab_rect.x + TAB_PAD,
            tab_rect,
            text,
            text_color,
            tabs_clip,
        );

        // 先记录 Tab 命中，再记录 CloseTab 命中（反序查找保证 16×16 关闭热区始终优先于标签切换）。
        if record {
            record_hit(
                app,
                HitLayer::Panel,
                tab_rect.intersect(tabs_clip),
                PairHit::Tab(*id),
            );
        }

        if is_active || tab_hovered {
            if close_hovered {
                frame.rect_clipped(close_rect, RADIUS_ROW, hover_col, tabs_clip);
            }
            let close_color = if close_hovered { text_col } else { dim_col };
            icons::close(frame, center(close_rect), 6.5, close_color, tabs_clip);
            if record {
                record_hit(
                    app,
                    HitLayer::Panel,
                    close_rect.intersect(tabs_clip),
                    PairHit::CloseTab(*id),
                );
            }
        }
        x = tab_rect.right() + HEADER_GAP;
    }

    // 紧随标签列表末尾的 `24×24` `+` 新建按钮。
    let plus_rect = Rect::new(
        x.min((area.right() - HEADER_BTN).max(area.x + 8.0)),
        y,
        HEADER_BTN,
        HEADER_BTN,
    );
    let plus_hovered = record && plus_rect.contains(mx, my);
    draw_button(frame, &app.palette, plus_rect, area, plus_hovered, false);
    icons::plus(
        frame,
        center(plus_rect),
        9.0,
        if plus_hovered { text_col } else { muted_col },
        area,
    );
    if record {
        record_hit(
            app,
            HitLayer::Panel,
            plus_rect.intersect(area),
            PairHit::NewTab,
        );
    }
}

/// 常规宽度（`> 680px`）：三栏并排，栏间以连续 1px `p.separator` 竖线直贯栏底。
fn draw_three_column_body(app: &mut App, frame: &mut Frame<'_>, body: Rect, stage: PairTaskStage) {
    let widths = compute_column_widths(body.w, stage);
    let c0 = Rect::new(body.x, body.y, widths[0], body.h);
    let c1 = Rect::new(c0.right() + 1.0, body.y, widths[1], body.h);
    let c2 = Rect::new(c1.right() + 1.0, body.y, widths[2], body.h);

    let sep = app.palette.separator;
    frame.rect(Rect::new(c0.right(), body.y, 1.0, body.h), sep);
    frame.rect(Rect::new(c1.right(), body.y, 1.0, body.h), sep);

    match stage {
        PairTaskStage::Create => {
            draw_create_col_requirement(app, frame, c0, 0);
            draw_create_col_agents(app, frame, c1, 1);
            draw_create_col_branch(app, frame, c2, 2);
        }
        PairTaskStage::Live => {
            draw_live_col_peers(app, frame, c0, 0);
            draw_live_col_timeline(app, frame, c1, 1);
            draw_live_col_composer(app, frame, c2, 2);
        }
        PairTaskStage::Delivery | PairTaskStage::Delivered => {
            draw_delivery_col_files(app, frame, c0, 0);
            draw_delivery_col_output(app, frame, c1, 1);
            draw_delivery_col_actions(app, frame, c2, 2);
        }
    }
}

/// 窄窗（`<= 680px`）：按左/中/右原序纵向排布，在面板内部滚动。
fn draw_stacked_body(app: &mut App, frame: &mut Frame<'_>, body: Rect, stage: PairTaskStage) {
    if let Some(tab) = app.pair.active_tab_mut() {
        tab.body_viewport = body;
    }
    let scroll = app.pair.active_tab().map_or(0.0, |t| t.body_scroll);
    let section_h = 196.0;
    let total_h = section_h * 3.0 + 2.0;
    if let Some(tab) = app.pair.active_tab_mut() {
        tab.body_content_h = total_h;
    }
    let sep = app.palette.separator;
    let y0 = body.y - scroll;
    let r0 = Rect::new(body.x, y0, body.w, section_h);
    let r1 = Rect::new(body.x, r0.bottom() + 1.0, body.w, section_h);
    let r2 = Rect::new(body.x, r1.bottom() + 1.0, body.w, section_h);

    frame.within(body, |frame| match stage {
        PairTaskStage::Create => {
            draw_create_col_requirement(app, frame, r0, 0);
            frame.rect_clipped(Rect::new(body.x, r0.bottom(), body.w, 1.0), 0.0, sep, body);
            draw_create_col_agents(app, frame, r1, 1);
            frame.rect_clipped(Rect::new(body.x, r1.bottom(), body.w, 1.0), 0.0, sep, body);
            draw_create_col_branch(app, frame, r2, 2);
        }
        PairTaskStage::Live => {
            draw_live_col_peers(app, frame, r0, 0);
            frame.rect_clipped(Rect::new(body.x, r0.bottom(), body.w, 1.0), 0.0, sep, body);
            draw_live_col_timeline(app, frame, r1, 1);
            frame.rect_clipped(Rect::new(body.x, r1.bottom(), body.w, 1.0), 0.0, sep, body);
            draw_live_col_composer(app, frame, r2, 2);
        }
        PairTaskStage::Delivery | PairTaskStage::Delivered => {
            draw_delivery_col_files(app, frame, r0, 0);
            frame.rect_clipped(Rect::new(body.x, r0.bottom(), body.w, 1.0), 0.0, sep, body);
            draw_delivery_col_output(app, frame, r1, 1);
            frame.rect_clipped(Rect::new(body.x, r1.bottom(), body.w, 1.0), 0.0, sep, body);
            draw_delivery_col_actions(app, frame, r2, 2);
        }
    });
}

/// 按当前阶段和可用总宽度计算三栏宽度（减去两条 1px 竖线）。
fn compute_column_widths(total_w: f32, stage: PairTaskStage) -> [f32; 3] {
    let avail = (total_w - 2.0).max(300.0);
    match stage {
        PairTaskStage::Create => {
            // 1.4 : 1 : 1，窄窗时平滑收紧后两栏。
            let (min1, min2) = if total_w <= 850.0 {
                (210.0, 210.0)
            } else {
                (260.0, 264.0)
            };
            let w1 = (avail / 3.4).max(min1).min(avail * 0.34).round();
            let w2 = (avail / 3.4).max(min2).min(avail * 0.34).round();
            let w0 = (avail - w1 - w2).max(160.0);
            [w0, w1, (avail - w0 - w1).max(120.0)]
        }
        PairTaskStage::Live => {
            // 18% : 1fr : 30%
            let (min_l, min_r) = if total_w <= 850.0 {
                (134.0, 244.0)
            } else {
                (146.0, 260.0)
            };
            let w0 = (avail * 0.18).clamp(min_l, 276.0).round();
            let w2 = (avail * 0.30).clamp(min_r, 520.0).round();
            let w1 = (avail - w0 - w2).max(180.0);
            [w0, w1, (avail - w0 - w1).max(160.0)]
        }
        PairTaskStage::Delivery | PairTaskStage::Delivered => {
            // 24% : 1fr : 30%
            let w0 = (avail * 0.24).clamp(168.0, 320.0).round();
            let w2 = (avail * 0.30).clamp(240.0, 420.0).round();
            let w1 = (avail - w0 - w2).max(180.0);
            [w0, w1, (avail - w0 - w1).max(160.0)]
        }
    }
}

/// 绘制单个分栏的 `32px` 标题栏与 1px 底边线，返回 `(header_rect, body_viewport)`。
fn draw_column_header(app: &App, frame: &mut Frame<'_>, col: Rect, title: &str) -> (Rect, Rect) {
    let header = Rect::new(col.x, col.y, col.w, COL_HEADER_H);
    ui_text_small(
        frame,
        app,
        header.x + 12.0,
        header,
        title,
        app.palette.text_muted,
        header,
    );
    frame.rect_clipped(
        Rect::new(col.x, header.bottom() - 1.0, col.w, 1.0),
        0.0,
        app.palette.separator,
        col,
    );
    let body = Rect::new(
        col.x,
        header.bottom(),
        col.w,
        (col.h - COL_HEADER_H).max(0.0),
    );
    (header, body)
}

/// 阶段 1 · 左栏「需求」：多行需求输入 + 可预览/移除的来源芯片 + 底部「添加文件」「GitHub Issue」。
fn draw_create_col_requirement(app: &mut App, frame: &mut Frame<'_>, col: Rect, col_idx: usize) {
    let (_header, body) = draw_column_header(app, frame, col, t!("pair-col-requirement"));
    if let Some(tab) = app.pair.active_tab_mut() {
        tab.col_viewport[col_idx] = body;
    }

    let pad_x = 12.0;
    let footer_h = 34.0;
    let footer = Rect::new(body.x, body.bottom() - footer_h, body.w, footer_h);
    let content = Rect::new(body.x, body.y, body.w, (body.h - footer_h).max(0.0));

    frame.within(content, |frame| {
        let chips = collect_source_chips(app);
        let chips_h = if chips.is_empty() { 0.0 } else { 30.0 };
        let input_h = (content.h - 16.0 - chips_h).clamp(64.0, 260.0);
        let input_rect = Rect::new(
            content.x + pad_x,
            content.y + 8.0,
            (content.w - pad_x * 2.0).max(60.0),
            input_h,
        );
        app.pair.requirement_rect = input_rect;
        let base = app.palette.group_bg;
        draw_pair_input(
            app,
            frame,
            input_rect,
            base,
            PairFieldId::Requirement,
            t!("pair-field-requirement-placeholder"),
            false,
            content,
            HitLayer::Panel,
        );

        if !chips.is_empty() {
            let mut cx = input_rect.x;
            let cy = input_rect.bottom() + 6.0;
            let (mx, my) = app.pair_mouse_position();
            for (kind, label) in chips {
                let tw = frame.measure(Font::ui(app.fonts.ui_small), &label);
                let cw = (tw + 32.0).min((input_rect.right() - cx).max(60.0));
                if cx + cw > input_rect.right() + 1.0 {
                    break;
                }
                let chip = Rect::new(cx, cy, cw, 22.0);
                let hovered = chip.contains(mx, my);
                frame.rect_clipped(
                    chip,
                    RADIUS_ROW,
                    if hovered {
                        app.palette.hover
                    } else {
                        app.palette.group_bg
                    },
                    content,
                );
                let shown = ellipsize(frame, &label, app.fonts.ui_small, (cw - 26.0).max(20.0));
                ui_text_small(
                    frame,
                    app,
                    chip.x + 8.0,
                    chip,
                    &shown,
                    app.palette.text,
                    chip.intersect(content),
                );
                record_hit(
                    app,
                    HitLayer::Panel,
                    chip.intersect(content),
                    PairHit::PreviewSource(kind),
                );
                let rm = Rect::new(chip.right() - 18.0, chip.y + 3.0, 16.0, 16.0);
                let rm_on = rm.contains(mx, my);
                icons::close(
                    frame,
                    center(rm),
                    5.5,
                    if rm_on {
                        app.palette.text
                    } else {
                        app.palette.text_dim
                    },
                    content,
                );
                record_hit(
                    app,
                    HitLayer::Panel,
                    rm.intersect(content),
                    PairHit::RemoveSource(kind),
                );
                cx = chip.right() + 6.0;
            }
        }
    });

    // 底部工具条：添加文件 + GitHub Issue
    frame.rect_clipped(
        Rect::new(body.x, footer.y, body.w, 1.0),
        0.0,
        app.palette.separator,
        body,
    );
    let file_label = t!("pair-tool-add-file");
    let issue_label = t!("pair-tool-github-issue");
    let fw = (frame.measure(Font::ui(app.fonts.ui_small), file_label) + 18.0).ceil();
    let iw = (frame.measure(Font::ui(app.fonts.ui_small), issue_label) + 18.0).ceil();
    let f_rect = Rect::new(footer.x + pad_x, footer.y + 5.0, fw, 24.0);
    let i_rect = Rect::new(f_rect.right() + 6.0, footer.y + 5.0, iw, 24.0);
    draw_ghost_button(
        app,
        frame,
        f_rect,
        file_label,
        app.palette.text_muted,
        footer,
        HitLayer::Panel,
        PairHit::OpenFilePicker,
    );
    draw_ghost_button(
        app,
        frame,
        i_rect,
        issue_label,
        app.palette.text_muted,
        footer,
        HitLayer::Panel,
        PairHit::OpenIssuePicker,
    );
}

/// 阶段 1 · 中栏「结对 Agent」：标题右侧「管理 ›」直达原生设置 + 两席 48px Agent 下拉选择行。
fn draw_create_col_agents(app: &mut App, frame: &mut Frame<'_>, col: Rect, col_idx: usize) {
    let (header, body) = draw_column_header(app, frame, col, t!("pair-section-employees"));
    let manage_label = format!("{} ›", t!("pair-btn-manage-employees"));
    let mw = (frame.measure(Font::ui(app.fonts.ui_small), &manage_label) + 14.0).ceil();
    let manage_rect = Rect::new(header.right() - 8.0 - mw, header.y + 4.0, mw, 24.0);
    draw_ghost_button(
        app,
        frame,
        manage_rect,
        &manage_label,
        app.palette.text_muted,
        header,
        HitLayer::Panel,
        PairHit::OpenPairSettings,
    );

    if let Some(tab) = app.pair.active_tab_mut() {
        tab.col_viewport[col_idx] = body;
    }
    let scroll = app.pair.active_tab().map_or(0.0, |t| t.col_scroll[col_idx]);

    frame.within(body, |frame| {
        let mut y = body.y + 10.0 - scroll;
        let card_x = body.x + 12.0;
        let card_w = (body.w - 24.0).max(80.0);
        let group = Rect::new(card_x, y, card_w, 96.0 + 1.0);
        frame.rect_clipped(group, RADIUS_TAB, app.palette.group_bg, body);

        for (idx, peer) in [PairPeer::AgentA, PairPeer::AgentB].into_iter().enumerate() {
            if idx > 0 {
                frame.rect_clipped(
                    Rect::new(group.x + 12.0, y, (group.w - 24.0).max(0.0), 1.0),
                    0.0,
                    app.palette.separator,
                    body,
                );
                y += 1.0;
            }
            let row = Rect::new(group.x, y, group.w, 48.0);
            app.pair.agent_slot_rects[idx] = row;
            draw_agent_slot_row(app, frame, row, peer, body);
            y += row.h;
        }
        if let Some(tab) = app.pair.active_tab_mut() {
            tab.col_content_h[col_idx] = (y - (body.y - scroll) + 12.0).max(0.0);
        }
    });
}

/// 绘制「发起结对」中的单条 48px Agent 选择行（点击弹出带 `✓` 与 `+ 新建 Agent` 的锚定下拉菜单）。
fn draw_agent_slot_row(
    app: &mut App,
    frame: &mut Frame<'_>,
    rect: Rect,
    peer: PairPeer,
    clip: Rect,
) {
    let emp = app.pair.resolve_selected_employee(peer);
    let (mx, my) = app.pair_mouse_position();
    if rect.contains(mx, my) {
        frame.rect_clipped(rect, RADIUS_ROW, app.palette.hover, clip);
    }

    let cy = rect.y + rect.h / 2.0;
    let badge = Rect::new(rect.x + 10.0, (cy - 12.0).round(), 24.0, 24.0);
    draw_employee_badge(app, frame, badge, emp.badge_index, &emp.initial(), clip);

    icons::up_down(frame, (rect.right() - 14.0, cy), app.palette.text_dim, clip);
    let right_limit = rect.right() - 26.0;

    let (quota, quota_warn) = app.pair.short_quota_summary(&emp);
    let quota_w = if quota.is_empty() {
        0.0
    } else {
        frame.measure(Font::ui(app.fonts.ui_small), &quota) + 8.0
    };

    let tx = badge.right() + 10.0;
    let block_top = (cy - 16.0).round();
    let line1 = Rect::new(tx, block_top, (right_limit - tx - quota_w).max(40.0), 17.0);
    let line2 = Rect::new(tx, block_top + 17.0, (right_limit - tx).max(40.0), 15.0);

    let name_shown = ellipsize(frame, emp.display_name(), app.fonts.ui, line1.w);
    ui_text(
        frame,
        app,
        line1.x,
        line1,
        &name_shown,
        app.palette.text,
        line1.intersect(clip),
    );

    if !quota.is_empty() {
        let qx = right_limit - (quota_w - 8.0);
        let q_col = if quota_warn {
            app.palette.warning
        } else {
            app.palette.text_muted
        };
        ui_text_small(
            frame,
            app,
            qx,
            Rect::new(qx, block_top, quota_w, 17.0),
            &quota,
            q_col,
            clip,
        );
    }

    let summary = app.pair.agent_summary(&emp);
    let summary_shown = ellipsize(frame, &summary, app.fonts.ui_small, line2.w);
    ui_text_small(
        frame,
        app,
        line2.x,
        line2,
        &summary_shown,
        app.palette.text_muted,
        line2.intersect(clip),
    );

    record_hit(
        app,
        HitLayer::Panel,
        rect.intersect(clip),
        PairHit::OpenAgentSlotDropdown(peer),
    );
}

/// 阶段 1 · 右栏「分支与验证」：基于 + 分支名称 + 验证命令 + 底部「创建结对」主按钮。
fn draw_create_col_branch(app: &mut App, frame: &mut Frame<'_>, col: Rect, col_idx: usize) {
    let (_header, body) = draw_column_header(app, frame, col, t!("pair-col-branch-verify"));
    if let Some(tab) = app.pair.active_tab_mut() {
        tab.col_viewport[col_idx] = body;
    }

    let footer_h = 38.0;
    let footer = Rect::new(body.x, body.bottom() - footer_h, body.w, footer_h);
    let content = Rect::new(body.x, body.y, body.w, (body.h - footer_h).max(0.0));
    let scroll = app.pair.active_tab().map_or(0.0, |t| t.col_scroll[col_idx]);

    frame.within(content, |frame| {
        let pad_x = 12.0;
        let w = (content.w - pad_x * 2.0).max(80.0);
        let mut y = content.y + 8.0 - scroll;

        // 基于行（仓库 · 基线分支）
        let base_row = Rect::new(content.x + pad_x, y, w, 26.0);
        ui_text_small(
            frame,
            app,
            base_row.x,
            base_row,
            t!("pair-field-base"),
            app.palette.text_muted,
            content,
        );
        let base_val = match app.pair_repo_summary() {
            Some((repo, base)) => format!("{repo} · {base}"),
            None => t!("pair-no-folder").to_owned(),
        };
        let label_w = frame.measure(Font::ui(app.fonts.ui_small), t!("pair-field-base")) + 12.0;
        let val_avail = (base_row.w - label_w).max(40.0);
        let shown = ellipsize(frame, &base_val, app.fonts.ui_small, val_avail);
        let vw = frame.measure(Font::ui(app.fonts.ui_small), &shown);
        ui_text_small(
            frame,
            app,
            base_row.right() - vw,
            base_row,
            &shown,
            app.palette.text,
            content,
        );
        y = base_row.bottom() + 6.0;

        // 分支名称
        let branch_row = Rect::new(content.x + pad_x, y, w, 28.0);
        let field_w = (w * 0.66).clamp(110.0, 260.0);
        ui_text_small(
            frame,
            app,
            branch_row.x,
            branch_row,
            t!("pair-field-target-branch"),
            app.palette.text_muted,
            content,
        );
        let branch_rect = Rect::new(branch_row.right() - field_w, branch_row.y, field_w, 28.0);
        let base_bg = app.palette.group_bg;
        draw_pair_input(
            app,
            frame,
            branch_rect,
            base_bg,
            PairFieldId::TargetBranch,
            t!("pair-field-target-branch-placeholder"),
            false,
            content,
            HitLayer::Panel,
        );
        y = branch_row.bottom() + 8.0;

        // 验证命令
        let verify_row = Rect::new(content.x + pad_x, y, w, 28.0);
        ui_text_small(
            frame,
            app,
            verify_row.x,
            verify_row,
            t!("pair-field-verify-command"),
            app.palette.text_muted,
            content,
        );
        let verify_rect = Rect::new(verify_row.right() - field_w, verify_row.y, field_w, 28.0);
        draw_pair_input(
            app,
            frame,
            verify_rect,
            base_bg,
            PairFieldId::VerifyCommand,
            t!("pair-field-verify-placeholder"),
            false,
            content,
            HitLayer::Panel,
        );
        y = verify_row.bottom() + 8.0;

        if let Some(tab) = app.pair.active_tab_mut() {
            tab.col_content_h[col_idx] = (y - (content.y - scroll)).max(0.0);
        }
    });

    // 底部操作栏：错误提示 + 主动作「创建结对」
    frame.rect_clipped(
        Rect::new(body.x, footer.y, body.w, 1.0),
        0.0,
        app.palette.separator,
        body,
    );
    let busy = app
        .pair
        .active_tab()
        .is_some_and(|t| t.busy == Some(PairBusy::Starting));
    let btn_label = if busy {
        t!("pair-btn-creating")
    } else {
        t!("pair-btn-create")
    };
    let bw = (frame.measure(Font::ui(app.fonts.ui_small), btn_label) + 24.0).max(84.0);
    let btn_rect = Rect::new(footer.right() - 12.0 - bw, footer.y + 6.0, bw, 26.0);

    if let Some(err) = app.pair.active_tab().and_then(|t| t.form.error.clone()) {
        let max_w = (btn_rect.x - footer.x - 20.0).max(0.0);
        let shown = ellipsize(frame, &err, app.fonts.ui_small, max_w);
        ui_text_small(
            frame,
            app,
            footer.x + 12.0,
            footer,
            &shown,
            app.palette.warning,
            footer,
        );
    }

    draw_pair_button(
        app,
        frame,
        btn_rect,
        btn_label,
        true,
        busy,
        footer,
        HitLayer::Panel,
        PairHit::SubmitCreate,
    );
}

/// 阶段 2 · 左栏「实时结对」：两位可点击跟随的伙伴行 + 底部 CRDT 同步/冲突状态。
fn draw_live_col_peers(app: &mut App, frame: &mut Frame<'_>, col: Rect, col_idx: usize) {
    let (header, body) = draw_column_header(app, frame, col, t!("pair-col-live"));
    let req_label = t!("pair-col-requirement");
    let rw = (frame.measure(Font::ui(app.fonts.ui_small), req_label) + 14.0).ceil();
    draw_ghost_button(
        app,
        frame,
        Rect::new(header.right() - 6.0 - rw, header.y + 4.0, rw, 24.0),
        req_label,
        app.palette.text_muted,
        header,
        HitLayer::Panel,
        PairHit::PreviewRequirement,
    );

    if let Some(tab) = app.pair.active_tab_mut() {
        tab.col_viewport[col_idx] = body;
    }
    let Some(snap) = app.pair.active_snapshot().cloned() else {
        return;
    };
    let (mx, my) = app.pair_mouse_position();

    frame.within(body, |frame| {
        let mut y = body.y + 8.0;
        let pad_x = 8.0;
        let w = (body.w - pad_x * 2.0).max(40.0);

        for (peer, name, badge_idx) in [
            (PairPeer::AgentA, &snap.agent_a_name, snap.agent_a_badge),
            (PairPeer::AgentB, &snap.agent_b_name, snap.agent_b_badge),
        ] {
            let row = Rect::new(body.x + pad_x, y, w, 36.0);
            let following = app.pair.follow.following() == Some(peer);
            let hovered = row.contains(mx, my);
            if following {
                frame.rect_clipped(row, RADIUS_ROW, app.palette.selected_inactive, body);
            } else if hovered {
                frame.rect_clipped(row, RADIUS_ROW, app.palette.hover, body);
            }
            let badge = Rect::new(row.x + 6.0, row.y + 8.0, 20.0, 20.0);
            let initial = name
                .chars()
                .next()
                .map_or_else(|| "A".to_owned(), |c| c.to_uppercase().to_string());
            draw_employee_badge(app, frame, badge, badge_idx, &initial, body);

            let tx = badge.right() + 8.0;
            let avail = (row.right() - 6.0 - tx).max(20.0);
            let shown_name = ellipsize(frame, name, app.fonts.ui_small, avail);
            ui_text_small(
                frame,
                app,
                tx,
                Rect::new(tx, row.y + 3.0, avail, 15.0),
                &shown_name,
                app.palette.text,
                body,
            );
            let sub = if following {
                t!("pair-following-badge", peer = name.as_str())
            } else {
                snap.presences
                    .iter()
                    .find(|p| p.peer == peer)
                    .and_then(|p| p.active_file.as_ref())
                    .map(|p| p.display().to_string())
                    .or_else(|| {
                        snap.dual_track
                            .edit_for(peer)
                            .filter(|a| a.active)
                            .or_else(|| snap.dual_track.thought_for(peer).filter(|a| a.active))
                            .map(|a| a.summary.clone())
                    })
                    .unwrap_or_else(|| t!("pair-track-idle").to_owned())
            };
            let shown_sub = ellipsize(frame, &sub, app.fonts.ui_small, avail);
            ui_text_small(
                frame,
                app,
                tx,
                Rect::new(tx, row.y + 18.0, avail, 14.0),
                &shown_sub,
                if following {
                    app.palette.accent
                } else {
                    app.palette.text_muted
                },
                body,
            );
            record_hit(
                app,
                HitLayer::Panel,
                row.intersect(body),
                PairHit::ToggleFollowPeer(peer),
            );
            y += row.h + 4.0;
        }

        // 底部 CRDT 同步状态 / 冲突入口
        let sync_row = Rect::new(body.x + pad_x, (body.bottom() - 32.0).max(y + 4.0), w, 26.0);
        if let Some(first_conflict) = snap.conflicts.first().cloned() {
            let label = t!("pair-sync-conflicts", count = snap.conflicts.len());
            draw_ghost_button(
                app,
                frame,
                sync_row,
                &label,
                app.palette.warning,
                body,
                HitLayer::Panel,
                PairHit::OpenConflict(first_conflict),
            );
        } else {
            ui_text_small(
                frame,
                app,
                sync_row.x + 6.0,
                sync_row,
                t!("pair-sync-ok"),
                app.palette.text_dim,
                body,
            );
        }
    });
}

/// 阶段 2 · 中栏「时间线」：栏头右侧使用 `controls::segment_track`（窄于 300px 自动切换为 `controls::popup_value`）。
fn draw_live_col_timeline(app: &mut App, frame: &mut Frame<'_>, col: Rect, col_idx: usize) {
    let (header, body) = draw_column_header(app, frame, col, t!("pair-col-timeline"));
    let filter = app
        .pair
        .active_tab()
        .map_or(PairTimelineFilter::All, |t| t.timeline_filter);

    if header.w <= 300.0 {
        let label = timeline_filter_label(filter);
        let pw = (frame.measure(Font::ui(app.fonts.ui), label) + 34.0).clamp(90.0, 150.0);
        let rect = Rect::new(header.right() - 8.0 - pw, header.y + 4.0, pw, 24.0);
        app.pair.timeline_filter_rect = rect;
        let (mx, my) = app.pair_mouse_position();
        controls::popup_value(
            app,
            frame,
            rect,
            label,
            false,
            rect.contains(mx, my),
            header,
        );
        record_hit(
            app,
            HitLayer::Panel,
            rect.intersect(header),
            PairHit::OpenTimelineFilterDropdown,
        );
    } else {
        draw_timeline_segment(app, frame, header, filter);
    }

    if let Some(tab) = app.pair.active_tab_mut() {
        tab.col_viewport[col_idx] = body;
    }
    let Some(snap) = app.pair.active_snapshot().cloned() else {
        return;
    };
    let scroll = app.pair.active_tab().map_or(0.0, |t| t.col_scroll[col_idx]);
    let (mx, my) = app.pair_mouse_position();

    let entries: Vec<TimelineEntry> = snap
        .timeline
        .iter()
        .filter(|e| crate::app::pair::PairState::matches_timeline_filter(filter, &e.kind))
        .cloned()
        .collect();

    frame.within(body, |frame| {
        if entries.is_empty() {
            ui_text_small(
                frame,
                app,
                body.x + 12.0,
                Rect::new(body.x + 12.0, body.y + 12.0, body.w - 24.0, 20.0),
                t!("pair-timeline-empty"),
                app.palette.text_muted,
                body,
            );
            if let Some(tab) = app.pair.active_tab_mut() {
                tab.col_content_h[col_idx] = 0.0;
            }
            return;
        }

        let start_y = body.y + 4.0 - scroll;
        let mut y = start_y;
        for entry in &entries {
            let row = Rect::new(body.x + 6.0, y, (body.w - 12.0).max(40.0), 26.0);
            if row.bottom() >= body.y && row.y <= body.bottom() {
                let clickable = entry.jump_target.is_some();
                if clickable && row.contains(mx, my) {
                    frame.rect_clipped(row, RADIUS_ROW, app.palette.hover, body);
                }
                let (tag, tag_bg, tag_fg) = timeline_tag(&app.palette, &entry.kind);
                let mut rx = draw_pill_tag(
                    app,
                    frame,
                    row.x + 6.0,
                    row.y + 4.0,
                    18.0,
                    tag,
                    tag_bg,
                    tag_fg,
                    body,
                ) + 8.0;

                let actor = match entry.actor {
                    TimelineActor::Peer(PairPeer::AgentA) => snap.agent_a_name.as_str(),
                    TimelineActor::Peer(PairPeer::AgentB) => snap.agent_b_name.as_str(),
                    TimelineActor::User => t!("pair-speaker-user"),
                    TimelineActor::System => "System",
                };
                let actor_col = match entry.actor {
                    TimelineActor::Peer(PairPeer::AgentA) => peer_colors(app, PairPeer::AgentA).0,
                    TimelineActor::Peer(PairPeer::AgentB) => peer_colors(app, PairPeer::AgentB).0,
                    _ => app.palette.text_muted,
                };
                rx = ui_text_small(frame, app, rx, row, actor, actor_col, body) + 8.0;

                let mut right_edge = row.right() - 8.0;
                if let Some(loc) = &entry.jump_target
                    && row.w >= 340.0
                {
                    let loc_text = format!("{}:{}", loc.rel_path.display(), loc.line);
                    let lw = frame
                        .measure(Font::ui(app.fonts.ui_small), &loc_text)
                        .min(140.0);
                    let shown_loc = ellipsize(frame, &loc_text, app.fonts.ui_small, lw);
                    let actual_w = frame.measure(Font::ui(app.fonts.ui_small), &shown_loc);
                    ui_text_small(
                        frame,
                        app,
                        right_edge - actual_w,
                        row,
                        &shown_loc,
                        app.palette.text_dim,
                        body,
                    );
                    right_edge -= actual_w + 10.0;
                }

                let avail = (right_edge - rx).max(30.0);
                let summary = ellipsize(frame, &entry.content, app.fonts.ui_small, avail);
                ui_text_small(frame, app, rx, row, &summary, app.palette.text, body);

                if let Some(jump) = &entry.jump_target {
                    record_hit(
                        app,
                        HitLayer::Panel,
                        row.intersect(body),
                        PairHit::Jump(jump.clone()),
                    );
                }
            }
            y += 28.0;
        }
        if let Some(tab) = app.pair.active_tab_mut() {
            tab.col_content_h[col_idx] = (y - start_y + 8.0).max(0.0);
        }
    });
}

/// 在时间线栏头右侧绘制 `view/controls.rs::segment_track`（24px 高、纯文本三段筛选）。
fn draw_timeline_segment(
    app: &mut App,
    frame: &mut Frame<'_>,
    header: Rect,
    current: PairTimelineFilter,
) {
    let options = [
        (PairTimelineFilter::All, t!("pair-filter-all")),
        (PairTimelineFilter::Thought, t!("pair-track-thought")),
        (PairTimelineFilter::Edit, t!("pair-filter-edit")),
    ];
    let pad_each = 14.0;
    let widths: Vec<f32> = options
        .iter()
        .map(|(_, label)| (frame.measure(Font::ui(app.fonts.ui_small), label) + pad_each).ceil())
        .collect();
    let total_w: f32 = widths.iter().sum::<f32>() + 4.0;
    let track = Rect::new(
        header.right() - 8.0 - total_w,
        header.y + 4.0,
        total_w,
        24.0,
    );

    let mut seg_rects = Vec::with_capacity(3);
    let mut sx = track.x + 2.0;
    for w in &widths {
        seg_rects.push(Rect::new(sx, track.y + 2.0, *w, 20.0));
        sx += *w;
    }
    let active_idx = options.iter().position(|(f, _)| *f == current).unwrap_or(0);
    controls::segment_track(
        frame,
        &app.palette,
        track,
        app.palette.editor_bg,
        Some(seg_rects[active_idx]),
        header,
    );
    for (idx, (filter, label)) in options.into_iter().enumerate() {
        let r = seg_rects[idx];
        let tw = frame.measure(Font::ui(app.fonts.ui_small), label);
        let col = if filter == current {
            app.palette.text
        } else {
            app.palette.text_muted
        };
        ui_text_small(
            frame,
            app,
            r.x + ((r.w - tw) / 2.0).max(2.0),
            r,
            label,
            col,
            header,
        );
        record_hit(
            app,
            HitLayer::Panel,
            r.intersect(header),
            PairHit::SetTimelineFilter(filter),
        );
    }
}

/// 阶段 2 · 右栏「补充要求」：可移除选区芯片 + R6 多行输入 + 1px 分隔线 + 38px 操作栏（接收人下拉 + 发送 + 完成开发）。
fn draw_live_col_composer(app: &mut App, frame: &mut Frame<'_>, col: Rect, col_idx: usize) {
    let (_header, body) = draw_column_header(app, frame, col, t!("pair-col-composer"));
    if let Some(tab) = app.pair.active_tab_mut() {
        tab.col_viewport[col_idx] = body;
    }

    let action_h = 38.0;
    let action_bar = Rect::new(body.x, body.bottom() - action_h, body.w, action_h);
    let content = Rect::new(body.x, body.y, body.w, (body.h - action_h).max(0.0));

    let selection = app.pair_active_selection();
    let pad_x = 12.0;
    let (mx, my) = app.pair_mouse_position();

    frame.within(content, |frame| {
        let mut y = content.y + 8.0;
        let w = (content.w - pad_x * 2.0).max(60.0);

        if let Some(sel) = &selection {
            let chip = Rect::new(content.x + pad_x, y, w, 22.0);
            frame.rect_clipped(chip, RADIUS_ROW, app.palette.group_bg, content);
            let text = format!(
                "{}:{}-{}",
                sel.rel_path.display(),
                sel.start_line,
                sel.end_line
            );
            let shown = ellipsize(frame, &text, app.fonts.ui_small, (w - 28.0).max(20.0));
            ui_text_small(
                frame,
                app,
                chip.x + 8.0,
                chip,
                &shown,
                app.palette.text,
                content,
            );
            let rm = Rect::new(chip.right() - 18.0, chip.y + 3.0, 16.0, 16.0);
            icons::close(
                frame,
                center(rm),
                5.5,
                if rm.contains(mx, my) {
                    app.palette.text
                } else {
                    app.palette.text_dim
                },
                content,
            );
            record_hit(
                app,
                HitLayer::Panel,
                rm.intersect(content),
                PairHit::DismissSelectionChip,
            );
            y = chip.bottom() + 6.0;
        }

        let box_h = (content.bottom() - y - 8.0).max(40.0);
        let box_rect = Rect::new(content.x + pad_x, y, w, box_h);
        app.pair.composer_rect = box_rect;
        let base_bg = app.palette.group_bg;
        draw_pair_input(
            app,
            frame,
            box_rect,
            base_bg,
            PairFieldId::Composer,
            t!("pair-composer-placeholder"),
            false,
            content,
            HitLayer::Panel,
        );
    });

    // 底部 38px 操作栏：左侧接收人 `popup_value`，右侧 `发送` 与 `完成开发`。
    frame.rect_clipped(
        Rect::new(body.x, action_bar.y, body.w, 1.0),
        0.0,
        app.palette.separator,
        body,
    );
    let has_conflicts = app
        .pair
        .active_snapshot()
        .is_some_and(|s| !s.conflicts.is_empty());
    let has_text = app
        .pair
        .active_tab()
        .is_some_and(|t| !t.composer.text().trim().is_empty());
    let busy_finishing = app
        .pair
        .active_tab()
        .is_some_and(|t| t.busy == Some(PairBusy::Finishing));

    let finish_label = if busy_finishing {
        t!("pair-btn-finishing")
    } else {
        t!("pair-btn-finish")
    };
    let send_label = t!("pair-composer-send");
    let finish_w = (frame.measure(Font::ui(app.fonts.ui_small), finish_label) + 18.0).max(68.0);
    let send_w = (frame.measure(Font::ui(app.fonts.ui_small), send_label) + 18.0).max(48.0);
    let finish_rect = Rect::new(
        action_bar.right() - pad_x - finish_w,
        action_bar.y + 6.0,
        finish_w,
        26.0,
    );
    let send_rect = Rect::new(
        finish_rect.x - 6.0 - send_w,
        action_bar.y + 6.0,
        send_w,
        26.0,
    );

    let target = app
        .pair
        .active_tab()
        .map_or(TargetPeer::Both, |t| t.composer_target);
    let recipient_label = recipient_display_label(app, target);
    let avail_rec = (send_rect.x - action_bar.x - pad_x - 6.0).clamp(56.0, 140.0);
    let rec_rect = Rect::new(action_bar.x + 4.0, action_bar.y + 6.0, avail_rec, 26.0);
    app.pair.recipient_rect = rec_rect;
    controls::popup_value(
        app,
        frame,
        rec_rect,
        &recipient_label,
        false,
        rec_rect.contains(mx, my),
        action_bar,
    );
    record_hit(
        app,
        HitLayer::Panel,
        rec_rect.intersect(action_bar),
        PairHit::OpenRecipientDropdown,
    );

    draw_pair_button(
        app,
        frame,
        send_rect,
        send_label,
        false,
        !has_text || has_conflicts,
        action_bar,
        HitLayer::Panel,
        PairHit::SendComposer,
    );
    draw_pair_button(
        app,
        frame,
        finish_rect,
        finish_label,
        true,
        busy_finishing || has_conflicts,
        action_bar,
        HitLayer::Panel,
        PairHit::RequestFinish,
    );
}

/// 阶段 3/4 · 左栏「更改的文件」：变更列表与 `+add / -del` 计数（点击在上方主编辑器打开）。
fn draw_delivery_col_files(app: &mut App, frame: &mut Frame<'_>, col: Rect, col_idx: usize) {
    let (header, body) = draw_column_header(app, frame, col, t!("pair-col-changed-files"));
    let req_label = t!("pair-col-requirement");
    let rw = (frame.measure(Font::ui(app.fonts.ui_small), req_label) + 14.0).ceil();
    draw_ghost_button(
        app,
        frame,
        Rect::new(header.right() - 6.0 - rw, header.y + 4.0, rw, 24.0),
        req_label,
        app.palette.text_muted,
        header,
        HitLayer::Panel,
        PairHit::PreviewRequirement,
    );
    if let Some(tab) = app.pair.active_tab_mut() {
        tab.col_viewport[col_idx] = body;
    }

    let preview: Option<DeliveryPreview> =
        app.pair.active_snapshot().and_then(|s| s.preview.clone());
    let scroll = app.pair.active_tab().map_or(0.0, |t| t.col_scroll[col_idx]);
    let (mx, my) = app.pair_mouse_position();

    frame.within(body, |frame| {
        let Some(preview) = preview else {
            ui_text_small(
                frame,
                app,
                body.x + 12.0,
                Rect::new(body.x + 12.0, body.y + 12.0, body.w - 24.0, 20.0),
                t!("pair-delivery-no-changes"),
                app.palette.text_muted,
                body,
            );
            return;
        };
        if preview.changed_files.is_empty() {
            ui_text_small(
                frame,
                app,
                body.x + 12.0,
                Rect::new(body.x + 12.0, body.y + 12.0, body.w - 24.0, 20.0),
                t!("pair-delivery-no-changes"),
                app.palette.text_muted,
                body,
            );
            return;
        }
        let start_y = body.y + 4.0 - scroll;
        let mut y = start_y;
        for file in &preview.changed_files {
            let row = Rect::new(body.x + 6.0, y, (body.w - 12.0).max(40.0), 26.0);
            if row.bottom() >= body.y && row.y <= body.bottom() {
                if row.contains(mx, my) {
                    frame.rect_clipped(row, RADIUS_ROW, app.palette.hover, body);
                }
                let (badge, col_kind) = match file.kind {
                    ChangedFileKind::Added => ("A", app.palette.git_added),
                    ChangedFileKind::Modified => ("M", app.palette.git_modified),
                    ChangedFileKind::Deleted => ("D", app.palette.error),
                    ChangedFileKind::Renamed => ("R", app.palette.accent),
                };
                ui_text_small(frame, app, row.x + 6.0, row, badge, col_kind, body);
                let avail = (row.right() - 8.0 - (row.x + 22.0)).max(24.0);
                let path_str = file.path.display().to_string();
                let name = ellipsize(frame, &path_str, app.fonts.ui_small, avail);
                ui_text_small(frame, app, row.x + 22.0, row, &name, app.palette.text, body);
                record_hit(
                    app,
                    HitLayer::Panel,
                    row.intersect(body),
                    PairHit::DeliveryOpenFile(file.path.clone()),
                );
            }
            y += 28.0;
        }
        if let Some(tab) = app.pair.active_tab_mut() {
            tab.col_content_h[col_idx] = (y - start_y + 8.0).max(0.0);
        }
    });
}

/// 阶段 3/4 · 中栏「验证输出」：验证命令日志 + 栏头右侧「重新验证」。
fn draw_delivery_col_output(app: &mut App, frame: &mut Frame<'_>, col: Rect, col_idx: usize) {
    let (header, body) = draw_column_header(app, frame, col, t!("pair-col-verify-output"));
    let is_delivered = app.pair.active_tab().is_some_and(|t| t.delivered.is_some());
    if !is_delivered {
        let rev_label = t!("pair-btn-reverify");
        let rw = (frame.measure(Font::ui(app.fonts.ui_small), rev_label) + 16.0).ceil();
        draw_ghost_button(
            app,
            frame,
            Rect::new(header.right() - 6.0 - rw, header.y + 4.0, rw, 24.0),
            rev_label,
            app.palette.text_muted,
            header,
            HitLayer::Panel,
            PairHit::Reverify,
        );
    }
    if let Some(tab) = app.pair.active_tab_mut() {
        tab.col_viewport[col_idx] = body;
    }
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
    let scroll = app.pair.active_tab().map_or(0.0, |t| t.col_scroll[col_idx]);

    frame.within(body, |frame| {
        if output.is_empty() {
            ui_text_small(
                frame,
                app,
                body.x + 12.0,
                Rect::new(body.x + 12.0, body.y + 12.0, body.w - 24.0, 20.0),
                t!("pair-delivery-test-none"),
                app.palette.text_muted,
                body,
            );
            return;
        }
        let start_y = body.y + 8.0 - scroll;
        let mut y = start_y;
        let line_h = 18.0;
        for line in output.lines() {
            let row = Rect::new(body.x + 12.0, y, (body.w - 24.0).max(40.0), line_h);
            if row.bottom() >= body.y && row.y <= body.bottom() {
                mono_label(
                    frame,
                    app,
                    app.fonts.ui_small,
                    (row.x, row),
                    line,
                    app.palette.text,
                    body,
                );
            }
            y += line_h;
        }
        if let Some(tab) = app.pair.active_tab_mut() {
            tab.col_content_h[col_idx] = (y - start_y + 12.0).max(0.0);
        }
    });
}

/// 阶段 3/4 · 右栏「交付」：验证状态、分支/基线、提交信息、「继续开发」「创建本地分支」（已交付后显示「定位分支」「新建结对」）。
fn draw_delivery_col_actions(app: &mut App, frame: &mut Frame<'_>, col: Rect, col_idx: usize) {
    let (_header, body) = draw_column_header(app, frame, col, t!("pair-col-delivery"));
    if let Some(tab) = app.pair.active_tab_mut() {
        tab.col_viewport[col_idx] = body;
    }

    let pad_x = 12.0;
    let footer_h = 38.0;
    let footer = Rect::new(body.x, body.bottom() - footer_h, body.w, footer_h);
    let content = Rect::new(body.x, body.y, body.w, (body.h - footer_h).max(0.0));

    let delivered: Option<DeliveredBranch> =
        app.pair.active_tab().and_then(|t| t.delivered.clone());
    if let Some(delivered) = delivered {
        frame.within(content, |frame| {
            let mut y = content.y + 10.0;
            let w = (content.w - pad_x * 2.0).max(60.0);
            ui_text(
                frame,
                app,
                content.x + pad_x,
                Rect::new(content.x + pad_x, y, w, 20.0),
                t!("pair-delivered-title"),
                app.palette.git_added,
                content,
            );
            y += 24.0;
            let sha = delivered.commit_oid.chars().take(7).collect::<String>();
            let info = format!("{} @ {}", delivered.target_branch, sha);
            let shown = ellipsize(frame, &info, app.fonts.ui_small, w);
            ui_text_small(
                frame,
                app,
                content.x + pad_x,
                Rect::new(content.x + pad_x, y, w, 18.0),
                &shown,
                app.palette.text,
                content,
            );
        });
        frame.rect_clipped(
            Rect::new(body.x, footer.y, body.w, 1.0),
            0.0,
            app.palette.separator,
            body,
        );
        let new_label = t!("pair-btn-new-pair");
        let loc_label = t!("pair-btn-locate-branch");
        let nw = (frame.measure(Font::ui(app.fonts.ui_small), new_label) + 20.0).max(74.0);
        let lw = (frame.measure(Font::ui(app.fonts.ui_small), loc_label) + 20.0).max(74.0);
        let new_rect = Rect::new(footer.right() - pad_x - nw, footer.y + 6.0, nw, 26.0);
        let loc_rect = Rect::new(new_rect.x - 6.0 - lw, footer.y + 6.0, lw, 26.0);
        draw_pair_button(
            app,
            frame,
            loc_rect,
            loc_label,
            false,
            false,
            footer,
            HitLayer::Panel,
            PairHit::LocateDeliveredBranch,
        );
        draw_pair_button(
            app,
            frame,
            new_rect,
            new_label,
            true,
            false,
            footer,
            HitLayer::Panel,
            PairHit::NewTab,
        );
        return;
    }

    let snap = app.pair.active_snapshot().cloned();
    frame.within(content, |frame| {
        let mut y = content.y + 8.0;
        let w = (content.w - pad_x * 2.0).max(60.0);
        if let Some(snap) = &snap {
            let (status_text, status_col) =
                match snap.preview.as_ref().and_then(|p| p.test_result.as_ref()) {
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
            ui_text_small(
                frame,
                app,
                content.x + pad_x,
                Rect::new(content.x + pad_x, y, w, 18.0),
                &status_text,
                status_col,
                content,
            );
            y += 22.0;

            let branch_info = format!(
                "{} · {}",
                snap.target_branch,
                snap.base_oid.chars().take(7).collect::<String>()
            );
            let shown = ellipsize(frame, &branch_info, app.fonts.ui_small, w);
            ui_text_small(
                frame,
                app,
                content.x + pad_x,
                Rect::new(content.x + pad_x, y, w, 18.0),
                &shown,
                app.palette.text_muted,
                content,
            );
            y += 24.0;
        }

        let commit_rect = Rect::new(content.x + pad_x, y, w, 28.0);
        let base_bg = app.palette.group_bg;
        draw_pair_input(
            app,
            frame,
            commit_rect,
            base_bg,
            PairFieldId::CommitMessage,
            t!("pair-delivery-commit-placeholder"),
            false,
            content,
            HitLayer::Panel,
        );
        if let Some(err) = app.pair.active_tab().and_then(|t| t.delivery_error.clone()) {
            let shown = ellipsize(frame, &err, app.fonts.ui_small, w);
            ui_text_small(
                frame,
                app,
                content.x + pad_x,
                Rect::new(content.x + pad_x, commit_rect.bottom() + 6.0, w, 18.0),
                &shown,
                app.palette.warning,
                content,
            );
        }
    });

    frame.rect_clipped(
        Rect::new(body.x, footer.y, body.w, 1.0),
        0.0,
        app.palette.separator,
        body,
    );
    let busy = app.pair.active_tab().is_some_and(|t| t.busy.is_some());
    let deliver_label = if app
        .pair
        .active_tab()
        .is_some_and(|t| t.busy == Some(PairBusy::Delivering))
    {
        t!("pair-delivery-btn-delivering")
    } else {
        t!("pair-delivery-btn-deliver")
    };
    let resume_label = t!("pair-delivery-btn-resume");
    let dw = (frame.measure(Font::ui(app.fonts.ui_small), deliver_label) + 18.0).max(86.0);
    let rw = (frame.measure(Font::ui(app.fonts.ui_small), resume_label) + 18.0).max(68.0);
    let deliver_rect = Rect::new(footer.right() - pad_x - dw, footer.y + 6.0, dw, 26.0);
    let resume_rect = Rect::new(deliver_rect.x - 6.0 - rw, footer.y + 6.0, rw, 26.0);
    draw_pair_button(
        app,
        frame,
        resume_rect,
        resume_label,
        false,
        busy,
        footer,
        HitLayer::Panel,
        PairHit::DeliveryResume,
    );
    draw_pair_button(
        app,
        frame,
        deliver_rect,
        deliver_label,
        true,
        busy,
        footer,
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

pub(in crate::view) fn timeline_filter_label(filter: PairTimelineFilter) -> &'static str {
    match filter {
        PairTimelineFilter::All => t!("pair-filter-all"),
        PairTimelineFilter::Thought => t!("pair-track-thought"),
        PairTimelineFilter::Edit => t!("pair-filter-edit"),
    }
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
        TimelineEventKind::SyncConflict { .. } => {
            (t!("pair-tag-conflict"), p.selected_inactive, p.error)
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
