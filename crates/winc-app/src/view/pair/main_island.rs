//! 主编辑岛（Main Island）Agent 结对配置页面：
//! - `PairMainPage::Create`（「发起结对」）：组合需求输入（多行文本 + 文件 + GitHub Issue）、结对员工、验证与交付；
//! - `PairMainPage::Employee`（「Agent 员工」）：单行设置项（名称、颜色、客户端、模型、推理强度）、真实订阅与用量、单行 `CO-SOUL.md`。
//!
//! 严格遵循去注释味与 Winc 原生词风：无冗余说明段落、无进度条、无伪装 `...` 移除图标。

use cpui_render::{Font, Frame, Rect, Stroke};
use winc_i18n::t;
use wincco_pair::PairPeer;

use super::{
    RADIUS_GROUP, badge_colors, draw_employee_badge, draw_frameless_multiline, draw_ghost_button,
    draw_inline_setting_input, draw_inset_separator, draw_pair_button, draw_pair_tab_icon,
};
use crate::app::App;
use crate::app::pair::{
    AgentPreset, PairBusy, PairFieldId, PairHit, PairMainPage, PairState, SourceKind,
    format_quota_reset_display,
};
use crate::theme::{RADIUS_ROW, RADIUS_TAB, TAB_GAP, TAB_HEIGHT};
use crate::view::{center, ellipsize, icons, label as text_label, ui_text, ui_text_small};

/// 主栏最大内容宽（含两侧 `20px` 内边距）。
const PAPER_MAX_W: f32 = 700.0;
/// 主栏左右内边距。
const PAPER_PAD_X: f32 = 20.0;
/// 单行设置项高度。
const ROW_H: f32 = 40.0;
/// 双行员工选择行高度。
const ROW_TALL_H: f32 = 54.0;
/// 分组标题高度。
const LABEL_H: f32 = 22.0;

/// 在主编辑岛（`top_bar` + `editor`）绘制当前选中的结对配置页。
pub(in crate::view) fn draw(app: &mut App, frame: &mut Frame<'_>) {
    let card = app.editor_card();
    frame.rect(card, app.palette.editor_bg);

    draw_top_tabs(app, frame);

    let editor = app.layout.editor;
    if editor.w <= 16.0 || editor.h <= 16.0 {
        return;
    }
    app.pair.main_viewport = editor;

    match app.pair.main_page {
        PairMainPage::Create => draw_create_page(app, frame, editor),
        PairMainPage::Employee => draw_employee_page(app, frame, editor),
        PairMainPage::Editor => {}
    }
}

/// 绘制主编辑岛顶栏标签：`发起结对` / `Agent 员工`，以及运行中会话的 `返回结对` 快捷按钮。
fn draw_top_tabs(app: &mut App, frame: &mut Frame<'_>) {
    let bar = app.layout.top_bar;
    if bar.w <= 0.0 || bar.h <= 0.0 {
        return;
    }
    let mut left = bar.x + 8.0;
    if app.layout.controls_left.w > 0.0 {
        left = left.max(app.layout.controls_left.right() + 6.0);
    }
    if app.layout.sidebar_button.w > 0.0 && app.layout.sidebar_button.x >= bar.x - 2.0 {
        left = left.max(app.layout.sidebar_button.right() + 6.0);
    }
    let mut right = bar.right() - 8.0;
    if app.layout.controls.w > 0.0 {
        right = right.min(app.layout.controls.x - 8.0);
    }
    let tab_y = bar.y + (bar.h - TAB_HEIGHT) / 2.0;
    let active_page = app.pair.main_page;
    let (mx, my) = app.pair_mouse_position();

    let tabs = [
        (PairMainPage::Create, t!("pair-tab-create")),
        (PairMainPage::Employee, t!("pair-tab-employees")),
    ];

    let mut x = left;
    for (page, title) in tabs {
        let font = Font::ui(app.fonts.ui);
        let tw = frame.measure(font, title);
        let w = (tw + 38.0).clamp(84.0, 180.0);
        if x + w > right {
            break;
        }
        let rect = Rect::new(x, tab_y, w, TAB_HEIGHT);
        let selected = active_page == page;
        let hovered = rect.contains(mx, my);
        let p = &*app.palette;
        if selected {
            frame.rect_clipped(rect, RADIUS_TAB, p.tab_fill, bar);
        } else if hovered {
            frame.rect_clipped(rect, RADIUS_TAB, p.hover, bar);
        }
        let icon_color = if selected { p.text } else { p.text_dim };
        let text_color = if selected || hovered {
            p.text
        } else {
            p.text_muted
        };
        let icon_center = (rect.x + 16.0, rect.y + rect.h / 2.0);
        match page {
            PairMainPage::Create => {
                icons::document(
                    frame,
                    (icon_center.0 - 5.5, icon_center.1 - 6.5),
                    (11.0, 13.0),
                    icon_color,
                    bar,
                );
            }
            PairMainPage::Employee => {
                draw_pair_tab_icon(frame, icon_center, 0.85, icon_color, bar);
            }
            PairMainPage::Editor => {}
        }
        ui_text(
            frame,
            app,
            rect.x + 28.0,
            rect,
            title,
            text_color,
            rect.intersect(bar),
        );
        app.pair
            .push_hit(rect.intersect(bar), PairHit::OpenMainPage(page));
        x = rect.right() + TAB_GAP;
    }

    // 已有运行中的结对会话时，在顶栏右侧放置「返回结对」快捷入口。
    if app.pair.is_active() {
        let back_label = t!("pair-btn-return-live");
        let bw = (frame.measure(Font::ui(app.fonts.ui_small), back_label) + 20.0).ceil();
        if right - bw >= x + 8.0 {
            let rect = Rect::new(right - bw, tab_y + 1.0, bw, TAB_HEIGHT - 2.0);
            draw_ghost_button(
                app,
                frame,
                rect,
                back_label,
                app.palette.accent,
                bar,
                PairHit::ReturnToLivePair,
            );
        }
    }
}

/// 绘制主编辑岛「发起结对」700px 居中页面。
fn draw_create_page(app: &mut App, frame: &mut Frame<'_>, viewport: Rect) {
    let paper_w = viewport.w.min(PAPER_MAX_W);
    let inner_w = (paper_w - PAPER_PAD_X * 2.0).max(200.0);
    let paper_x = viewport.x + ((viewport.w - inner_w) / 2.0).max(12.0);
    let top_pad = (viewport.h * 0.07 - 28.0).clamp(14.0, 44.0);
    let start_y = viewport.y + top_pad - app.pair.main_scroll;
    let mut y = start_y;

    // 1. 标题行：「发起结对」+ 右侧项目名
    let title_h = 32.0;
    let title_rect = Rect::new(paper_x, y, inner_w, title_h);
    let title_size = app.fonts.ui + 7.0;
    text_label(
        frame,
        app,
        title_size,
        (title_rect.x, title_rect),
        t!("pair-title-create"),
        app.palette.text,
        viewport,
    );
    if let Some((repo, _)) = app.pair_repo_summary() {
        let rw = frame.measure(Font::ui(app.fonts.ui_small), &repo);
        let rx = (title_rect.right() - rw).max(title_rect.x + 140.0);
        ui_text_small(
            frame,
            app,
            rx,
            title_rect,
            &repo,
            app.palette.text_muted,
            viewport,
        );
    }
    y += title_h + 18.0;

    // 2. 组合需求框（R12 group_bg：多行输入 + 来源胶囊 + 底部工具条）
    let sources = collect_source_chips(app);
    let req_h = if viewport.h <= 690.0 { 92.0 } else { 116.0 };
    let chips_layout = layout_source_chips(frame, app.fonts.ui_small, &sources, inner_w - 28.0);
    let chips_h = if chips_layout.is_empty() {
        0.0
    } else {
        chips_layout
            .iter()
            .map(|c| c.rel_y + 26.0)
            .fold(0.0_f32, f32::max)
            + 8.0
    };
    let toolbar_h = 34.0;
    let compose_h = 12.0 + req_h + chips_h + 1.0 + toolbar_h + 6.0;
    let compose_rect = Rect::new(paper_x, y, inner_w, compose_h);

    let req_focused = app.focus == crate::app::Focus::Pair
        && app.pair.active_field == PairFieldId::Requirement
        && !app.pair.modal_open();
    if req_focused {
        frame.rect_clipped(compose_rect, RADIUS_GROUP, app.palette.accent, viewport);
        frame.rect_clipped(
            compose_rect.inset(1.5, 1.5),
            (RADIUS_GROUP - 1.5).max(0.0),
            app.palette.group_bg,
            viewport,
        );
    } else {
        frame.rect_clipped(compose_rect, RADIUS_GROUP, app.palette.group_bg, viewport);
    }

    let req_area = Rect::new(
        compose_rect.x + 14.0,
        compose_rect.y + 12.0,
        (compose_rect.w - 28.0).max(20.0),
        req_h,
    );
    app.pair.requirement_rect = req_area.intersect(viewport);
    draw_frameless_multiline(
        app,
        frame,
        req_area,
        PairFieldId::Requirement,
        t!("pair-field-requirement-placeholder"),
        viewport,
    );

    // 已添加的来源胶囊（文件 / Issue）
    let mut cur_y = req_area.bottom() + 6.0;
    if !chips_layout.is_empty() {
        for chip in &chips_layout {
            let chip_rect = Rect::new(
                compose_rect.x + 14.0 + chip.rel_x,
                cur_y + chip.rel_y,
                chip.w,
                26.0,
            );
            let close_rect = Rect::new(chip_rect.right() - 22.0, chip_rect.y + 2.0, 20.0, 22.0);
            let open_rect = Rect::new(
                chip_rect.x,
                chip_rect.y,
                (chip_rect.w - 22.0).max(16.0),
                chip_rect.h,
            );
            let (mx, my) = app.pair_mouse_position();
            let p = &*app.palette;
            frame.rect_clipped(chip_rect, RADIUS_ROW, p.editor_bg, viewport);
            if open_rect.contains(mx, my) {
                frame.rect_clipped(open_rect, RADIUS_ROW, p.hover, viewport);
            }
            if close_rect.contains(mx, my) {
                frame.rect_clipped(close_rect, RADIUS_ROW, p.hover, viewport);
            }

            let icon_c = p.text_muted;
            match chip.kind {
                SourceKind::Issue => {
                    let c = (chip_rect.x + 13.0, chip_rect.y + 13.0);
                    frame.stroke(
                        &[Stroke::Circle(c.0, c.1, 5.2), Stroke::Circle(c.0, c.1, 1.0)],
                        1.2,
                        icon_c,
                        viewport,
                    );
                }
                SourceKind::File(_) => {
                    icons::document(
                        frame,
                        (chip_rect.x + 7.0, chip_rect.y + 6.5),
                        (10.0, 12.0),
                        icon_c,
                        viewport,
                    );
                }
            }
            let text_w = (open_rect.w - 26.0).max(12.0);
            let shown = ellipsize(frame, &chip.label, app.fonts.ui_small, text_w);
            ui_text_small(
                frame,
                app,
                chip_rect.x + 24.0,
                open_rect,
                &shown,
                p.text,
                open_rect.intersect(viewport),
            );
            icons::close(frame, center(close_rect), 6.0, p.text_muted, viewport);

            app.pair.push_hit(
                open_rect.intersect(viewport),
                PairHit::PreviewSource(chip.kind),
            );
            app.pair.push_hit(
                close_rect.intersect(viewport),
                PairHit::RemoveSource(chip.kind),
            );
        }
        cur_y += chips_h;
    }

    // 底部工具栏：仅「添加文件」和「GitHub Issue」两个干净按钮
    draw_inset_separator(&app.palette, frame, compose_rect, cur_y, viewport);
    let tools_y = cur_y + 4.0;
    let add_file_label = t!("pair-tool-add-file");
    let add_file_w = (frame.measure(Font::ui(app.fonts.ui_small), add_file_label) + 32.0).ceil();
    let add_file_rect = Rect::new(compose_rect.x + 10.0, tools_y, add_file_w, 28.0);
    draw_tool_button(
        app,
        frame,
        add_file_rect,
        add_file_label,
        false,
        viewport,
        PairHit::OpenFilePicker,
    );

    let issue_label = t!("pair-tool-github-issue");
    let issue_w = (frame.measure(Font::ui(app.fonts.ui_small), issue_label) + 32.0).ceil();
    let issue_rect = Rect::new(add_file_rect.right() + 4.0, tools_y, issue_w, 28.0);
    draw_tool_button(
        app,
        frame,
        issue_rect,
        issue_label,
        true,
        viewport,
        PairHit::OpenIssuePicker,
    );

    y = compose_rect.bottom() + 16.0;

    // 3. 分组：「结对员工」（右侧「管理员工 ›」）
    let emp_label_rect = Rect::new(paper_x + 2.0, y, inner_w - 4.0, LABEL_H);
    ui_text_small(
        frame,
        app,
        emp_label_rect.x,
        emp_label_rect,
        t!("pair-section-employees"),
        app.palette.text_muted,
        viewport,
    );
    let manage_text = format!("{} ›", t!("pair-btn-manage-employees"));
    let manage_w = (frame.measure(Font::ui(app.fonts.ui_small), &manage_text) + 14.0).ceil();
    let manage_rect = Rect::new(emp_label_rect.right() - manage_w, y - 2.0, manage_w, 24.0);
    draw_ghost_button(
        app,
        frame,
        manage_rect,
        &manage_text,
        app.palette.text_muted,
        viewport,
        PairHit::OpenMainPage(PairMainPage::Employee),
    );
    y += LABEL_H + 7.0;

    let emp_group = Rect::new(paper_x, y, inner_w, ROW_TALL_H * 2.0);
    frame.rect_clipped(emp_group, RADIUS_GROUP, app.palette.group_bg, viewport);
    draw_employee_slot_row(
        app,
        frame,
        Rect::new(emp_group.x, emp_group.y, emp_group.w, ROW_TALL_H),
        PairPeer::AgentA,
        viewport,
    );
    draw_inset_separator(
        &app.palette,
        frame,
        emp_group,
        emp_group.y + ROW_TALL_H,
        viewport,
    );
    draw_employee_slot_row(
        app,
        frame,
        Rect::new(
            emp_group.x,
            emp_group.y + ROW_TALL_H,
            emp_group.w,
            ROW_TALL_H,
        ),
        PairPeer::AgentB,
        viewport,
    );
    y = emp_group.bottom() + 16.0;

    // 4. 分组：「验证与交付」（基于 / 分支名称 / 验证命令）
    let deliv_label = Rect::new(paper_x + 2.0, y, inner_w - 4.0, LABEL_H);
    ui_text_small(
        frame,
        app,
        deliv_label.x,
        deliv_label,
        t!("pair-section-delivery"),
        app.palette.text_muted,
        viewport,
    );
    y += LABEL_H + 7.0;

    let deliv_group = Rect::new(paper_x, y, inner_w, ROW_H * 3.0);
    frame.rect_clipped(deliv_group, RADIUS_GROUP, app.palette.group_bg, viewport);

    // 4a. 基于
    let row0 = Rect::new(deliv_group.x, deliv_group.y, deliv_group.w, ROW_H);
    icons::git(
        frame,
        (row0.x + 22.0, row0.y + row0.h / 2.0),
        0.9,
        app.palette.text_muted,
        viewport,
    );
    ui_text(
        frame,
        app,
        row0.x + 38.0,
        row0,
        t!("pair-field-base"),
        app.palette.text,
        viewport,
    );
    let base_text = app
        .pair_repo_summary()
        .map(|(_, base)| base)
        .unwrap_or_else(|| "—".to_owned());
    let base_w = frame.measure(Font::ui(app.fonts.ui), &base_text);
    ui_text(
        frame,
        app,
        (row0.right() - 14.0 - base_w).max(row0.x + 120.0),
        row0,
        &base_text,
        app.palette.text_muted,
        viewport,
    );

    // 4b. 分支名称
    draw_inset_separator(&app.palette, frame, deliv_group, row0.bottom(), viewport);
    let row1 = Rect::new(deliv_group.x, row0.bottom(), deliv_group.w, ROW_H);
    icons::branch_small(
        frame,
        (row1.x + 22.0, row1.y + row1.h / 2.0),
        app.palette.text_muted,
        viewport,
    );
    ui_text(
        frame,
        app,
        row1.x + 38.0,
        row1,
        t!("pair-field-target-branch"),
        app.palette.text,
        viewport,
    );
    let input_w = (row1.w * 0.56).clamp(120.0, 360.0);
    let branch_rect = Rect::new(row1.right() - 10.0 - input_w, row1.y + 6.0, input_w, 28.0);
    draw_inline_setting_input(
        app,
        frame,
        branch_rect,
        PairFieldId::TargetBranch,
        t!("pair-field-target-branch-placeholder"),
        viewport,
    );

    // 4c. 验证命令
    draw_inset_separator(&app.palette, frame, deliv_group, row1.bottom(), viewport);
    let row2 = Rect::new(deliv_group.x, row1.bottom(), deliv_group.w, ROW_H);
    icons::terminal(
        frame,
        (row2.x + 22.0, row2.y + row2.h / 2.0),
        app.palette.text_muted,
        viewport,
    );
    ui_text(
        frame,
        app,
        row2.x + 38.0,
        row2,
        t!("pair-field-verify-command"),
        app.palette.text,
        viewport,
    );
    let verify_rect = Rect::new(row2.right() - 10.0 - input_w, row2.y + 6.0, input_w, 28.0);
    draw_inline_setting_input(
        app,
        frame,
        verify_rect,
        PairFieldId::VerifyCommand,
        t!("pair-field-verify-placeholder"),
        viewport,
    );

    y = deliv_group.bottom() + 22.0;

    // 5. 底部操作行：左侧仅在出错时显示简短错误（平时留空），右侧唯一主按钮
    let action_row = Rect::new(paper_x, y, inner_w, 30.0);
    let is_busy = app.pair.busy == Some(PairBusy::Starting);
    let is_live = app.pair.is_active();
    let btn_label = if is_live {
        t!("pair-btn-return-session")
    } else if is_busy {
        t!("pair-btn-creating")
    } else {
        t!("pair-btn-create")
    };
    let btn_w = (frame.measure(Font::ui(app.fonts.ui_small), btn_label) + 32.0).max(96.0);
    let btn_rect = Rect::new(action_row.right() - btn_w, action_row.y, btn_w, 30.0);

    if let Some(err) = app.pair.form.error.clone() {
        let max_w = (btn_rect.x - action_row.x - 12.0).max(0.0);
        let shown = ellipsize(frame, &err, app.fonts.ui_small, max_w);
        ui_text_small(
            frame,
            app,
            action_row.x,
            action_row,
            &shown,
            app.palette.warning,
            viewport,
        );
    }

    let hit = if is_live {
        PairHit::ReturnToLivePair
    } else {
        PairHit::SubmitCreate
    };
    draw_pair_button(
        app, frame, btn_rect, btn_label, true, is_busy, viewport, hit,
    );

    y = action_row.bottom() + 28.0;
    app.pair.main_content_h = (y - start_y + top_pad).max(0.0);
}

/// 绘制「发起结对」中的单条 54px 员工选择行。
fn draw_employee_slot_row(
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
    let badge_size = 26.0;
    let badge_rect = Rect::new(
        rect.x + 14.0,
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
        clip,
    );

    // 右侧上下箭头与用量短文本（若短配额已回退为周窗口，不再重复绘制第二次周余量）
    let arrow_c = (rect.right() - 20.0, cy);
    icons::up_down(frame, arrow_c, app.palette.text_dim, clip);
    let mut right_edge = rect.right() - 36.0;

    let (short_text, short_warn, is_weekly_fallback) = app.pair.short_quota_summary_with_kind(&emp);

    if rect.w >= 460.0
        && !is_weekly_fallback
        && let Some((week_text, week_warn)) = app.pair.weekly_quota_summary(&emp)
    {
        let w = frame.measure(Font::ui(app.fonts.ui_small), &week_text);
        let col = if week_warn {
            app.palette.warning
        } else {
            app.palette.text_muted
        };
        ui_text_small(frame, app, right_edge - w, rect, &week_text, col, clip);
        right_edge -= w + 16.0;
    }

    if !short_text.is_empty() {
        let w = frame.measure(Font::ui(app.fonts.ui_small), &short_text);
        let col = if short_warn {
            app.palette.warning
        } else {
            app.palette.text_muted
        };
        ui_text_small(frame, app, right_edge - w, rect, &short_text, col, clip);
        right_edge -= w + 14.0;
    }

    // 中间两行严格以 cy 为中轴居中对齐（36px = 18 + 2 + 16）
    let text_x = badge_rect.right() + 12.0;
    let text_w = (right_edge - text_x).max(60.0);
    let block_top = (cy - 18.0).round();
    let line1 = Rect::new(text_x, block_top, text_w, 18.0);
    let line2 = Rect::new(text_x, block_top + 20.0, text_w, 16.0);
    let name_shown = ellipsize(frame, emp.display_name(), app.fonts.ui, text_w);
    ui_text(
        frame,
        app,
        line1.x,
        line1,
        &name_shown,
        app.palette.text,
        line1.intersect(clip),
    );
    let model_name = app
        .pair
        .model_display_name(emp.harness, emp.model.as_deref());
    let meta = match emp
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(effort) => format!(
            "{} · {} · {}",
            emp.harness.client_label(),
            model_name,
            effort
        ),
        None => format!("{} · {}", emp.harness.client_label(), model_name),
    };
    let meta_shown = ellipsize(frame, &meta, app.fonts.ui_small, text_w);
    ui_text_small(
        frame,
        app,
        line2.x,
        line2,
        &meta_shown,
        app.palette.text_muted,
        line2.intersect(clip),
    );

    app.pair
        .push_hit(rect.intersect(clip), PairHit::OpenEmployeePicker(peer));
}

/// 绘制主编辑岛「Agent 员工」详情 / 招募 700px 居中页面。
fn draw_employee_page(app: &mut App, frame: &mut Frame<'_>, viewport: Rect) {
    let paper_w = viewport.w.min(PAPER_MAX_W);
    let inner_w = (paper_w - PAPER_PAD_X * 2.0).max(200.0);
    let paper_x = viewport.x + ((viewport.w - inner_w) / 2.0).max(12.0);
    let top_pad = (viewport.h * 0.07 - 28.0).clamp(14.0, 44.0);
    let start_y = viewport.y + top_pad - app.pair.main_scroll;
    let mut y = start_y;

    let is_existing = app.pair.employee_draft.editing_id.is_some();
    let preview = app.pair.employee_draft.preview_employee();
    let heading = if is_existing {
        let raw = app.pair.employee_draft.name.text().trim();
        if raw.is_empty() {
            t!("pair-tab-employees").to_owned()
        } else {
            raw.to_owned()
        }
    } else {
        t!("pair-title-recruit").to_owned()
    };

    // 1. 标题行：Agent 名称 + 右侧明确的「移除」文字按钮（仅已有 Agent，绝不用 `...` 图标）
    let title_h = 32.0;
    let title_rect = Rect::new(paper_x, y, inner_w, title_h);
    let title_size = app.fonts.ui + 7.0;
    text_label(
        frame,
        app,
        title_size,
        (title_rect.x, title_rect),
        &heading,
        app.palette.text,
        viewport,
    );
    if is_existing && app.pair.roster.len() > 1 {
        let remove_label = t!("pair-btn-remove-employee");
        let rw = (frame.measure(Font::ui(app.fonts.ui_small), remove_label) + 18.0).ceil();
        let remove_rect = Rect::new(title_rect.right() - rw, title_rect.y + 3.0, rw, 26.0);
        draw_ghost_button(
            app,
            frame,
            remove_rect,
            remove_label,
            app.palette.text_muted,
            viewport,
            PairHit::AskRemoveEmployee,
        );
    }
    y += title_h + 18.0;

    // 2. 第一组：5 行单行 40px 设置项（名称 / 颜色 / 客户端 / 模型 / 推理强度）
    let g1 = Rect::new(paper_x, y, inner_w, ROW_H * 5.0);
    frame.rect_clipped(g1, RADIUS_GROUP, app.palette.group_bg, viewport);

    // 2a. 名称
    let r0 = Rect::new(g1.x, g1.y, g1.w, ROW_H);
    let badge_rect = Rect::new(r0.x + 14.0, r0.y + 10.0, 20.0, 20.0);
    draw_employee_badge(
        app,
        frame,
        badge_rect,
        preview.badge_index,
        &preview.initial(),
        viewport,
    );
    ui_text(
        frame,
        app,
        r0.x + 44.0,
        r0,
        t!("pair-emp-field-name"),
        app.palette.text,
        viewport,
    );
    let name_w = (r0.w * 0.56).clamp(120.0, 360.0);
    let name_rect = Rect::new(r0.right() - 10.0 - name_w, r0.y + 6.0, name_w, 28.0);
    draw_inline_setting_input(
        app,
        frame,
        name_rect,
        PairFieldId::EmployeeName,
        t!("pair-emp-field-name"),
        viewport,
    );

    // 2b. 颜色（10 色圆点）
    draw_inset_separator(&app.palette, frame, g1, r0.bottom(), viewport);
    let r1 = Rect::new(g1.x, r0.bottom(), g1.w, ROW_H);
    ui_text(
        frame,
        app,
        r1.x + 14.0,
        r1,
        t!("pair-emp-field-color"),
        app.palette.text,
        viewport,
    );
    let swatch_count = winc_config::BADGE_COLORS;
    let swatch_cell = 24.0;
    let swatches_w = swatch_count as f32 * swatch_cell;
    let mut sx = r1.right() - 12.0 - swatches_w;
    let active_badge = app.pair.employee_draft.badge_index % swatch_count;
    let (swatch_mx, swatch_my) = app.pair_mouse_position();
    for idx in 0..swatch_count {
        let cell = Rect::new(sx, r1.y + 7.0, swatch_cell, 26.0);
        if cell.contains(swatch_mx, swatch_my) {
            frame.rect_clipped(cell, RADIUS_ROW, app.palette.hover, viewport);
        }
        let (dot_color, _) = badge_colors(&app.palette, idx);
        let dot_r = 7.0;
        let dot = Rect::new(
            cell.x + (cell.w - dot_r * 2.0) / 2.0,
            cell.y + (cell.h - dot_r * 2.0) / 2.0,
            dot_r * 2.0,
            dot_r * 2.0,
        );
        if idx == active_badge {
            let (cx, cy) = center(dot);
            frame.stroke(
                &[Stroke::Circle(cx, cy, dot_r + 2.5)],
                1.2,
                dot_color,
                viewport,
            );
        }
        frame.rect_clipped(dot, dot_r, dot_color, viewport);
        app.pair
            .push_hit(cell.intersect(viewport), PairHit::SetEmployeeBadge(idx));
        sx += swatch_cell;
    }

    // 2c. 客户端（Codex / Antigravity）
    draw_inset_separator(&app.palette, frame, g1, r1.bottom(), viewport);
    let r2 = Rect::new(g1.x, r1.bottom(), g1.w, ROW_H);
    app.pair.client_row_rect = r2;
    draw_picker_setting_row(
        app,
        frame,
        r2,
        t!("pair-emp-field-client"),
        app.pair.employee_draft.harness.client_label(),
        viewport,
        PairHit::OpenClientPicker,
    );

    // 2d. 模型
    draw_inset_separator(&app.palette, frame, g1, r2.bottom(), viewport);
    let r3 = Rect::new(g1.x, r2.bottom(), g1.w, ROW_H);
    app.pair.model_row_rect = r3;
    let model_name = app.pair.model_display_name(
        app.pair.employee_draft.harness,
        app.pair.employee_draft.model.as_deref(),
    );
    draw_picker_setting_row(
        app,
        frame,
        r3,
        t!("pair-emp-field-model"),
        &model_name,
        viewport,
        PairHit::OpenModelPicker,
    );

    // 2e. 推理强度（客户端原生英文标识，点击展开选择列表）
    draw_inset_separator(&app.palette, frame, g1, r3.bottom(), viewport);
    let r4 = Rect::new(g1.x, r3.bottom(), g1.w, ROW_H);
    app.pair.effort_row_rect = r4;
    let effort_name = PairState::effort_label(app.pair.employee_draft.effort.as_deref());
    draw_picker_setting_row(
        app,
        frame,
        r4,
        t!("pair-emp-field-effort"),
        &effort_name,
        viewport,
        PairHit::OpenEffortPicker,
    );

    y = g1.bottom() + 16.0;

    // 3. 第二组：「订阅与用量」（标题右侧只放一个干净的刷新图标按钮，无时间戳，无进度条，无底部注释）
    let quota_label_rect = Rect::new(paper_x + 2.0, y, inner_w - 4.0, LABEL_H);
    ui_text_small(
        frame,
        app,
        quota_label_rect.x,
        quota_label_rect,
        t!("pair-section-usage"),
        app.palette.text_muted,
        viewport,
    );
    let refresh_rect = Rect::new(quota_label_rect.right() - 24.0, y - 2.0, 24.0, 24.0);
    let (mx, my) = app.pair_mouse_position();
    if refresh_rect.contains(mx, my) {
        frame.rect_clipped(refresh_rect, RADIUS_ROW, app.palette.hover, viewport);
    }
    let refresh_color = if app.pair.telemetry_loading {
        app.palette.accent
    } else if refresh_rect.contains(mx, my) {
        app.palette.text
    } else {
        app.palette.text_muted
    };
    icons::refresh(frame, center(refresh_rect), refresh_color, viewport);
    app.pair
        .push_hit(refresh_rect.intersect(viewport), PairHit::RefreshTelemetry);
    y += LABEL_H + 7.0;

    let harness = app.pair.employee_draft.harness;
    let tele = app.pair.telemetry_for(harness).cloned();
    let loading = app.pair.telemetry_loading;

    let quota_rows = build_usage_rows(harness, tele.as_ref(), loading);
    let g2_h = (quota_rows.len().max(1) as f32) * ROW_H;
    let g2 = Rect::new(paper_x, y, inner_w, g2_h);
    frame.rect_clipped(g2, RADIUS_GROUP, app.palette.group_bg, viewport);
    for (idx, row) in quota_rows.iter().enumerate() {
        let rr = Rect::new(g2.x, g2.y + idx as f32 * ROW_H, g2.w, ROW_H);
        if idx > 0 {
            draw_inset_separator(&app.palette, frame, g2, rr.y, viewport);
        }
        draw_usage_row(app, frame, rr, row, viewport);
    }
    y = g2.bottom() + 16.0;

    // 4. 第三组：「提示词」—— 干净的 40px 单行 `CO-SOUL.md`（右侧 `编辑 ›`），无副标题，无下方说明
    let prompt_label = Rect::new(paper_x + 2.0, y, inner_w - 4.0, LABEL_H);
    ui_text_small(
        frame,
        app,
        prompt_label.x,
        prompt_label,
        t!("pair-section-prompt"),
        app.palette.text_muted,
        viewport,
    );
    y += LABEL_H + 7.0;

    let g3 = Rect::new(paper_x, y, inner_w, ROW_H);
    frame.rect_clipped(g3, RADIUS_GROUP, app.palette.group_bg, viewport);
    if g3.contains(mx, my) {
        frame.rect_clipped(g3, RADIUS_GROUP, app.palette.hover, viewport);
    }
    icons::document(
        frame,
        (g3.x + 15.0, g3.y + 13.0),
        (11.5, 14.0),
        app.palette.text_muted,
        viewport,
    );
    ui_text(
        frame,
        app,
        g3.x + 38.0,
        g3,
        "CO-SOUL.md",
        app.palette.text,
        viewport,
    );
    let edit_text = t!("pair-btn-edit-soul");
    let ew = frame.measure(Font::ui(app.fonts.ui_small), edit_text);
    ui_text_small(
        frame,
        app,
        g3.right() - 28.0 - ew,
        g3,
        edit_text,
        app.palette.text_muted,
        viewport,
    );
    icons::chevron(
        frame,
        (g3.right() - 16.0, g3.y + g3.h / 2.0),
        6.0,
        icons::Direction::Right,
        app.palette.text_dim,
        viewport,
    );
    app.pair
        .push_hit(g3.intersect(viewport), PairHit::OpenEmployeeSoul);
    y = g3.bottom() + 22.0;

    // 5. 底部操作行：左侧错误提示（仅出错时显示），右侧「取消」+「保存 / 招募」
    let action_row = Rect::new(paper_x, y, inner_w, 30.0);
    let live_err = app
        .pair
        .employee_draft
        .error
        .clone()
        .or_else(|| app.pair.validate_employee_draft());
    let save_label = if is_existing {
        t!("pair-btn-save")
    } else {
        t!("pair-btn-recruit")
    };
    let save_w = (frame.measure(Font::ui(app.fonts.ui_small), save_label) + 32.0).max(76.0);
    let save_rect = Rect::new(action_row.right() - save_w, action_row.y, save_w, 30.0);

    let cancel_label = t!("pair-btn-cancel");
    let cancel_w = (frame.measure(Font::ui(app.fonts.ui_small), cancel_label) + 24.0).max(64.0);
    let cancel_rect = Rect::new(save_rect.x - 10.0 - cancel_w, action_row.y, cancel_w, 30.0);

    if let Some(err) = &live_err {
        let max_w = (cancel_rect.x - action_row.x - 10.0).max(0.0);
        let shown = ellipsize(frame, err, app.fonts.ui_small, max_w);
        ui_text_small(
            frame,
            app,
            action_row.x,
            action_row,
            &shown,
            app.palette.warning,
            viewport,
        );
    }

    draw_ghost_button(
        app,
        frame,
        cancel_rect,
        cancel_label,
        app.palette.text_muted,
        viewport,
        PairHit::CancelEmployee,
    );
    draw_pair_button(
        app,
        frame,
        save_rect,
        save_label,
        true,
        live_err.is_some(),
        viewport,
        PairHit::SaveEmployee,
    );

    y = action_row.bottom() + 28.0;
    app.pair.main_content_h = (y - start_y + top_pad).max(0.0);
}

/// 绘制单行右对齐选择器设置行（整行热区，右侧值 + 上下双箭头）。
fn draw_picker_setting_row(
    app: &mut App,
    frame: &mut Frame<'_>,
    rect: Rect,
    label: &str,
    value: &str,
    clip: Rect,
    hit: PairHit,
) {
    let (mx, my) = app.pair_mouse_position();
    if rect.contains(mx, my) {
        frame.rect_clipped(rect, RADIUS_ROW, app.palette.hover, clip);
    }
    ui_text(
        frame,
        app,
        rect.x + 14.0,
        rect,
        label,
        app.palette.text,
        clip,
    );
    let arrow_c = (rect.right() - 18.0, rect.y + rect.h / 2.0);
    icons::up_down(frame, arrow_c, app.palette.text_dim, clip);
    let max_val_w = (rect.w * 0.58).max(80.0);
    let shown = ellipsize(frame, value, app.fonts.ui, max_val_w);
    let vw = frame.measure(Font::ui(app.fonts.ui), &shown);
    ui_text(
        frame,
        app,
        (rect.right() - 32.0 - vw).max(rect.x + 110.0),
        rect,
        &shown,
        app.palette.text_muted,
        clip,
    );
    app.pair.push_hit(rect.intersect(clip), hit);
}

/// 组合需求框底部的轻量工具按钮（带小图标）。
fn draw_tool_button(
    app: &mut App,
    frame: &mut Frame<'_>,
    rect: Rect,
    label: &str,
    is_issue: bool,
    clip: Rect,
    hit: PairHit,
) {
    let (mx, my) = app.pair_mouse_position();
    let hovered = rect.contains(mx, my);
    let p = &*app.palette;
    if hovered {
        frame.rect_clipped(rect, RADIUS_ROW, p.hover, clip);
    }
    let col = if hovered { p.text } else { p.text_muted };
    if is_issue {
        let c = (rect.x + 14.0, rect.y + rect.h / 2.0);
        frame.stroke(
            &[Stroke::Circle(c.0, c.1, 5.2), Stroke::Circle(c.0, c.1, 1.0)],
            1.2,
            col,
            clip,
        );
    } else {
        icons::document(
            frame,
            (rect.x + 8.0, rect.y + (rect.h - 13.0) / 2.0),
            (11.0, 13.0),
            col,
            clip,
        );
    }
    ui_text_small(
        frame,
        app,
        rect.x + 25.0,
        rect,
        label,
        col,
        rect.intersect(clip),
    );
    app.pair.push_hit(rect.intersect(clip), hit);
}

struct UsageRowData {
    left: String,
    middle: Option<(String, bool)>,
    right: String,
    right_warn: bool,
}

/// 将实时遥测快照整理为「订阅与用量」分组的纯数据行（无进度条、无解释性废话）。
fn build_usage_rows(
    harness: AgentPreset,
    tele: Option<&wincco_agent::HarnessTelemetry>,
    loading: bool,
) -> Vec<UsageRowData> {
    let mut rows = Vec::new();
    let Some(tele) = tele else {
        rows.push(UsageRowData {
            left: harness.client_label().to_owned(),
            middle: None,
            right: if loading {
                t!("pair-usage-loading").to_owned()
            } else {
                t!("pair-usage-unknown").to_owned()
            },
            right_warn: false,
        });
        return rows;
    };

    // 第 1 行：账号与登录状态
    let account_left = match harness {
        AgentPreset::Codex => {
            let plan = tele.plan_label.as_deref().unwrap_or("Codex");
            match tele.account_email.as_deref() {
                Some(email) if !email.is_empty() => format!("{plan} · {email}"),
                _ => plan.to_owned(),
            }
        }
        AgentPreset::Agy => match tele.account_email.as_deref() {
            Some(email) if !email.is_empty() => format!("Antigravity · {email}"),
            _ => "Antigravity".to_owned(),
        },
    };
    let (account_right, account_warn) = if !tele.installed || !tele.signed_in {
        (t!("pair-quota-signed-out").to_owned(), true)
    } else if let Some(credits) = &tele.credits_label {
        (credits.clone(), false)
    } else {
        (t!("pair-quota-signed-in").to_owned(), false)
    };
    rows.push(UsageRowData {
        left: account_left,
        middle: None,
        right: account_right,
        right_warn: account_warn,
    });

    // 后续行：每个配额窗口的「剩余 xx%」与本地重置时刻
    if tele.installed && tele.signed_in {
        if tele.quotas.is_empty() {
            rows.push(UsageRowData {
                left: t!("pair-usage-no-quota").to_owned(),
                middle: None,
                right: String::new(),
                right_warn: false,
            });
        } else {
            for q in &tele.quotas {
                let pct = q.remaining_percent.round() as u32;
                let pct_text = t!("pair-quota-remaining", pct = pct);
                let reset_text = format_quota_reset_display(q);
                rows.push(UsageRowData {
                    left: normalize_window_label(&q.label),
                    middle: Some((pct_text, pct <= 10)),
                    right: reset_text,
                    right_warn: false,
                });
            }
        }
    }
    rows
}

fn normalize_window_label(raw: &str) -> String {
    raw.replace("5h 配额", t!("pair-window-5h"))
        .replace("周配额", t!("pair-window-week"))
        .replace("· 5h", &format!("· {}", t!("pair-window-5h")))
        .replace("· 周", &format!("· {}", t!("pair-window-week")))
}

fn draw_usage_row(app: &App, frame: &mut Frame<'_>, rect: Rect, row: &UsageRowData, clip: Rect) {
    let p = &*app.palette;
    let mut right_x = rect.right() - 14.0;

    if !row.right.is_empty() {
        let rw = frame.measure(Font::ui(app.fonts.ui_small), &row.right);
        let rc = if row.right_warn {
            p.warning
        } else {
            p.text_muted
        };
        ui_text_small(frame, app, right_x - rw, rect, &row.right, rc, clip);
        right_x -= rw.max(116.0) + 14.0;
    }

    if let Some((mid, warn)) = &row.middle {
        let mw = frame.measure(Font::ui(app.fonts.ui_small), mid);
        let mc = if *warn { p.warning } else { p.text };
        ui_text_small(frame, app, right_x - mw, rect, mid, mc, clip);
        right_x -= mw + 12.0;
    }

    let left_avail = (right_x - (rect.x + 14.0)).max(40.0);
    let left_shown = ellipsize(frame, &row.left, app.fonts.ui, left_avail);
    ui_text(frame, app, rect.x + 14.0, rect, &left_shown, p.text, clip);
}

struct SourceChipItem {
    kind: SourceKind,
    label: String,
}

struct SourceChipLayout {
    kind: SourceKind,
    label: String,
    rel_x: f32,
    rel_y: f32,
    w: f32,
}

fn collect_source_chips(app: &App) -> Vec<SourceChipItem> {
    let mut out = Vec::new();
    if let Some(issue) = &app.pair.form.selected_issue {
        out.push(SourceChipItem {
            kind: SourceKind::Issue,
            label: format!("#{} · {}", issue.number, issue.title),
        });
    }
    for (idx, file) in app.pair.form.attached_files.iter().enumerate() {
        out.push(SourceChipItem {
            kind: SourceKind::File(idx),
            label: file.rel_display.clone(),
        });
    }
    out
}

fn layout_source_chips(
    frame: &mut Frame<'_>,
    font_size: f32,
    items: &[SourceChipItem],
    max_w: f32,
) -> Vec<SourceChipLayout> {
    let mut out = Vec::with_capacity(items.len());
    let mut cx = 0.0_f32;
    let mut cy = 0.0_f32;
    for item in items {
        let tw = frame.measure(Font::ui(font_size), &item.label);
        let w = (tw + 52.0).min(max_w.max(80.0));
        if cx > 0.0 && cx + w > max_w {
            cx = 0.0;
            cy += 32.0;
        }
        out.push(SourceChipLayout {
            kind: item.kind,
            label: item.label.clone(),
            rel_x: cx,
            rel_y: cy,
            w,
        });
        cx += w + 6.0;
    }
    out
}
