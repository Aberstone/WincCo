//! 原生「设置 › Agent 结对」页面与详情子页绘制（位于 Winc `800×560` 设置卡片内）。
//!
//! 严格遵循 Winc 原生设置几何与控件规范：
//! - 主页（`设置 › Agent 结对`）：`Agent` 列表组（点击整行进入详情，`+ 新建 Agent`）+ `订阅与用量` 组
//!   （标题行右侧 `24×24` 圆形刷新图标，忙时以 `icons::refresh_turned` 60fps 顺时针匀速旋转，完成同帧归零）；
//! - 详情子页（`设置 › Agent 结对 › <Name>` / `新建 Agent`）：可点击面包屑返回主列表，右侧明确「移除」
//!   按钮（原位确认），统一使用 `controls::popup_value` 打开带 `✓` 的锚定下拉菜单；
//! - `速度`（Codex `Fast` / `service_tier`）仅在客户端为 `Codex` 且所选模型声明非空 `service_tiers` 时显示。

use cpui_render::{Font, Frame, Rect, Stroke};
use winc_i18n::t;

use super::super::pair::{
    HitLayer, RADIUS_GROUP, badge_colors, draw_employee_badge, draw_ghost_button,
    draw_inline_setting_input, draw_inset_separator, draw_pair_button, record_hit,
};
use super::super::*;
use super::{SettingsLayout, SettingsPage, SettingsPart};
use crate::app::pair::{
    AgentPreset, PairFieldId, PairHit, PairState, SettingsAgentView, format_quota_reset_display,
};
use crate::theme::SETTINGS_PAD;

/// 单行设置项高度（逻辑像素，与原生设置一致）。
const ROW_H: f32 = 40.0;
/// 双行 Agent 列表项高度（逻辑像素）。
const AGENT_ROW_H: f32 = 54.0;
/// 组小标题行高度。
const GROUP_TITLE_H: f32 = 24.0;

/// 若当前处于「设置 › Agent 结对」且未搜索，绘制专属标题栏与右上角关闭按钮并返回 `true`。
pub(super) fn draw_settings_header(
    app: &mut App,
    frame: &mut Frame<'_>,
    layout: &SettingsLayout,
) -> bool {
    if layout.page != SettingsPage::Pair || layout.searching {
        return false;
    }
    let header = layout.header;
    let content_header = Rect::new(
        header.x + SETTINGS_PAD,
        header.y,
        (layout.close.x - (header.x + SETTINGS_PAD) - 12.0).max(40.0),
        header.h,
    );
    draw_header(app, frame, content_header);
    let p = &*app.palette;
    let close = layout.close;
    let hovered = app.settings.hover == Some(SettingsPart::Close);
    draw_button(frame, p, close, layout.card, hovered, false);
    icons::close(frame, center(close), 7.0, p.text_muted, close);
    true
}

/// 绘制搜索结果中指向「Agent 结对」管理页的操作按钮。
pub(super) fn draw_settings_button(
    app: &App,
    frame: &mut Frame<'_>,
    control: Rect,
    hovered: bool,
) -> Option<Rect> {
    let label = t!("pair-btn-manage-employees");
    super::draw_action_button(
        app,
        frame,
        control,
        label,
        super::ButtonRole::Normal,
        true,
        hovered,
    );
    None
}

/// 绘制「设置 › Agent 结对」顶部标题栏：主列表显示页名，详情子页显示可点击面包屑与右侧「移除」原位确认。
pub(super) fn draw_header(app: &mut App, frame: &mut Frame<'_>, header: Rect) {
    let text_col = app.palette.text;
    let text_muted = app.palette.text_muted;
    let text_dim = app.palette.text_dim;
    let hover_col = app.palette.hover;
    let err_col = app.palette.error;
    let Some(detail) = app.pair.settings_detail.clone() else {
        label(
            frame,
            app,
            app.fonts.ui + 4.0,
            (header.x, header),
            t!("pair-sidebar-tab"),
            text_col,
            header,
        );
        return;
    };

    let (mx, my) = app.pair_mouse_position();
    let root_text = t!("pair-sidebar-tab");
    let title_size = app.fonts.ui + 3.0;
    let rw = frame.measure(Font::ui(title_size), root_text);
    let back_rect = Rect::new(header.x - 6.0, header.y + 10.0, rw + 12.0, 32.0);
    let back_hovered = back_rect.contains(mx, my);
    if back_hovered {
        frame.rect_clipped(back_rect, RADIUS_ROW, hover_col, header);
    }
    label(
        frame,
        app,
        title_size,
        (header.x, header),
        root_text,
        if back_hovered { text_col } else { text_muted },
        header,
    );
    record_hit(
        app,
        HitLayer::Settings,
        back_rect.intersect(header),
        PairHit::SettingsBackToList,
    );

    let sep_x = header.x + rw + 10.0;
    icons::chevron(
        frame,
        (sep_x, header.y + header.h / 2.0),
        6.0,
        icons::Direction::Right,
        text_dim,
        header,
    );

    let leaf = match detail {
        SettingsAgentView::Existing(_) => {
            let trimmed = app.pair.employee_draft.name.text().trim();
            if trimmed.is_empty() {
                t!("pair-sidebar-tab").to_owned()
            } else {
                trimmed.to_owned()
            }
        }
        SettingsAgentView::New => t!("pair-title-recruit").to_owned(),
    };

    // 右侧明确「移除」按钮（仅已有 Agent 且花名册 > 1，支持原位确认，绝不使用 `...` 图标）。
    let mut right_limit = header.right();
    if matches!(detail, SettingsAgentView::Existing(_)) && app.pair.roster.len() > 1 {
        if app.pair.settings_confirm_remove {
            let confirm_lbl = t!("pair-btn-confirm-remove");
            let cancel_lbl = t!("pair-btn-cancel");
            let cw = (frame.measure(Font::ui(app.fonts.ui_small), confirm_lbl) + 18.0).ceil();
            let cancel_w = (frame.measure(Font::ui(app.fonts.ui_small), cancel_lbl) + 16.0).ceil();
            let confirm_rect = Rect::new(header.right() - cw, header.y + 13.0, cw, 26.0);
            let cancel_rect = Rect::new(
                confirm_rect.x - 6.0 - cancel_w,
                header.y + 13.0,
                cancel_w,
                26.0,
            );
            draw_ghost_button(
                app,
                frame,
                cancel_rect,
                cancel_lbl,
                text_muted,
                header,
                HitLayer::Settings,
                PairHit::CancelRemoveEmployee,
            );
            draw_ghost_button(
                app,
                frame,
                confirm_rect,
                confirm_lbl,
                err_col,
                header,
                HitLayer::Settings,
                PairHit::ConfirmRemoveEmployee,
            );
            right_limit = cancel_rect.x - 8.0;
        } else {
            let rm_lbl = t!("pair-btn-remove-employee");
            let rw = (frame.measure(Font::ui(app.fonts.ui_small), rm_lbl) + 18.0).ceil();
            let rm_rect = Rect::new(header.right() - rw, header.y + 13.0, rw, 26.0);
            draw_ghost_button(
                app,
                frame,
                rm_rect,
                rm_lbl,
                text_muted,
                header,
                HitLayer::Settings,
                PairHit::AskRemoveEmployee,
            );
            right_limit = rm_rect.x - 8.0;
        }
    }

    let leaf_x = sep_x + 12.0;
    let leaf_avail = (right_limit - leaf_x).max(40.0);
    let shown_leaf = ellipsize(frame, &leaf, title_size, leaf_avail);
    label(
        frame,
        app,
        title_size,
        (leaf_x, header),
        &shown_leaf,
        text_col,
        header,
    );
}

/// 绘制「设置 › Agent 结对」可滚动正文区，返回激活文本输入框的 IME 光标矩形（若有）。
pub(super) fn draw(app: &mut App, frame: &mut Frame<'_>, body: Rect) -> Option<Rect> {
    app.pair_ensure_roster();
    let caret = if app.pair.settings_detail.is_some() {
        frame.within(body, |frame| draw_detail_body(app, frame, body))
    } else {
        frame.within(body, |frame| {
            draw_master_body(app, frame, body);
            None
        })
    };

    // 复用 Winc 原生设置右侧滚动条。
    let max_scroll = (app.pair.settings_content_h - body.h).max(0.0);
    let scroll = app.settings.scroll.clamp(0.0, max_scroll);
    if let Some(thumb) = crate::layout::settings_thumb(body, scroll, max_scroll) {
        let look = app.scrollbar_look(ScrollArea::Settings, 0, scroll, Some(body));
        let color = look.color(app.palette.scrollbar, app.palette.scrollbar_active);
        frame.rounded(thumb, 2.0, color);
    }
    caret
}

/// 主页正文：`Agent` 列表组 + `订阅与用量` 组（Codex 与 Antigravity 实时账号与配额）。
fn draw_master_body(app: &mut App, frame: &mut Frame<'_>, body: Rect) {
    let pad = SETTINGS_PAD;
    let x = body.x + pad;
    let w = (body.w - pad * 2.0).max(160.0);
    let max_scroll = (app.pair.settings_content_h - body.h).max(0.0);
    let scroll = app.settings.scroll.clamp(0.0, max_scroll);
    let start_y = body.y - scroll;
    let mut y = start_y;

    // 1. Agent 列表分组
    ui_text_small(
        frame,
        app,
        x + 2.0,
        Rect::new(x + 2.0, y, w, GROUP_TITLE_H),
        t!("pair-settings-group-agents"),
        app.palette.text_muted,
        body,
    );
    y += GROUP_TITLE_H + 4.0;

    let roster = app.pair.roster.clone();
    let group_h = roster.len() as f32 * AGENT_ROW_H + ROW_H;
    let group = Rect::new(x, y, w, group_h);
    frame.rect_clipped(group, RADIUS_GROUP, app.palette.group_bg, body);
    let (mx, my) = app.pair_mouse_position();

    for (idx, emp) in roster.iter().enumerate() {
        let row = Rect::new(group.x, y, group.w, AGENT_ROW_H);
        if idx > 0 {
            draw_inset_separator(&app.palette, frame, group, row.y, body);
        }
        if row.contains(mx, my) {
            frame.rect_clipped(row, RADIUS_ROW, app.palette.hover, body);
        }
        let cy = row.y + row.h / 2.0;
        let badge = Rect::new(row.x + 14.0, (cy - 13.0).round(), 26.0, 26.0);
        draw_employee_badge(app, frame, badge, emp.badge_index, &emp.initial(), body);

        icons::chevron(
            frame,
            (row.right() - 16.0, cy),
            6.0,
            icons::Direction::Right,
            app.palette.text_dim,
            body,
        );
        let mut right_edge = row.right() - 28.0;
        let (quota, warn) = app.pair.short_quota_summary(emp);
        if !quota.is_empty() {
            let qw = frame.measure(Font::ui(app.fonts.ui_small), &quota);
            let col = if warn {
                app.palette.warning
            } else {
                app.palette.text_muted
            };
            ui_text_small(frame, app, right_edge - qw, row, &quota, col, body);
            right_edge -= qw + 12.0;
        }

        let tx = badge.right() + 12.0;
        let avail = (right_edge - tx).max(40.0);
        let block_top = (cy - 17.0).round();
        let name_shown = ellipsize(frame, emp.display_name(), app.fonts.ui, avail);
        ui_text(
            frame,
            app,
            tx,
            Rect::new(tx, block_top, avail, 18.0),
            &name_shown,
            app.palette.text,
            body,
        );
        let summary = app.pair.agent_summary(emp);
        let sub_shown = ellipsize(frame, &summary, app.fonts.ui_small, avail);
        ui_text_small(
            frame,
            app,
            tx,
            Rect::new(tx, block_top + 19.0, avail, 16.0),
            &sub_shown,
            app.palette.text_muted,
            body,
        );

        record_hit(
            app,
            HitLayer::Settings,
            row.intersect(body),
            PairHit::SettingsSelectAgent(emp.id.clone()),
        );
        y += AGENT_ROW_H;
    }

    // 组尾「+ 新建 Agent」行
    if !roster.is_empty() {
        draw_inset_separator(&app.palette, frame, group, y, body);
    }
    let add_row = Rect::new(group.x, y, group.w, ROW_H);
    if add_row.contains(mx, my) {
        frame.rect_clipped(add_row, RADIUS_ROW, app.palette.hover, body);
    }
    icons::plus(
        frame,
        (add_row.x + 24.0, add_row.y + add_row.h / 2.0),
        8.0,
        app.palette.accent,
        body,
    );
    ui_text(
        frame,
        app,
        add_row.x + 42.0,
        add_row,
        t!("pair-title-recruit"),
        app.palette.accent,
        body,
    );
    record_hit(
        app,
        HitLayer::Settings,
        add_row.intersect(body),
        PairHit::OpenNewAgentInSettings(None),
    );
    y = group.bottom() + 18.0;

    // 2. 订阅与用量分组（Codex + Antigravity，标题行右侧 24×24 动画刷新按钮）
    y = draw_usage_section(app, frame, x, y, w, None, body);
    app.pair.settings_content_h = (y - start_y + 20.0).max(0.0);
}

/// 详情子页正文：名称、颜色、客户端、模型、推理强度、[速度]、CO-SOUL.md + 该客户端的订阅与用量 + 底部保存按钮。
fn draw_detail_body(app: &mut App, frame: &mut Frame<'_>, body: Rect) -> Option<Rect> {
    let pad = SETTINGS_PAD;
    let x = body.x + pad;
    let w = (body.w - pad * 2.0).max(160.0);
    let max_scroll = (app.pair.settings_content_h - body.h).max(0.0);
    let scroll = app.settings.scroll.clamp(0.0, max_scroll);
    let start_y = body.y - scroll;
    let mut y = start_y;

    let preview = app.pair.employee_draft.preview_employee();
    let harness = app.pair.employee_draft.harness;
    let model = app.pair.employee_draft.model.clone();
    let service_tiers = app.pair.service_tier_options_for(harness, model.as_deref());
    let show_speed = harness == AgentPreset::Codex && !service_tiers.is_empty();

    // 第 1 组：名称 / 颜色 / 客户端 / 模型 / 推理强度 / [速度] / CO-SOUL.md
    let row_count = 6 + usize::from(show_speed);
    let g1 = Rect::new(x, y, w, ROW_H * row_count as f32);
    frame.rect_clipped(g1, RADIUS_GROUP, app.palette.group_bg, body);
    let (mx, my) = app.pair_mouse_position();

    // 1. 名称
    let r_name = Rect::new(g1.x, y, g1.w, ROW_H);
    let badge = Rect::new(r_name.x + 14.0, r_name.y + 10.0, 20.0, 20.0);
    draw_employee_badge(
        app,
        frame,
        badge,
        preview.badge_index,
        &preview.initial(),
        body,
    );
    ui_text(
        frame,
        app,
        r_name.x + 44.0,
        r_name,
        t!("pair-emp-field-name"),
        app.palette.text,
        body,
    );
    let name_w = (r_name.w * 0.56).clamp(120.0, 300.0);
    let name_rect = Rect::new(r_name.right() - 10.0 - name_w, r_name.y + 6.0, name_w, 28.0);
    let caret = draw_inline_setting_input(
        app,
        frame,
        name_rect,
        PairFieldId::EmployeeName,
        t!("pair-emp-field-name"),
        body,
        HitLayer::Settings,
    );
    y += ROW_H;

    // 2. 颜色（10 色圆点）
    draw_inset_separator(&app.palette, frame, g1, y, body);
    let r_color = Rect::new(g1.x, y, g1.w, ROW_H);
    ui_text(
        frame,
        app,
        r_color.x + 14.0,
        r_color,
        t!("pair-emp-field-color"),
        app.palette.text,
        body,
    );
    let swatch_count = winc_config::BADGE_COLORS;
    let swatch_cell = 24.0;
    let mut sx = r_color.right() - 12.0 - swatch_count as f32 * swatch_cell;
    let active_badge = app.pair.employee_draft.badge_index % swatch_count;
    for idx in 0..swatch_count {
        let cell = Rect::new(sx, r_color.y + 7.0, swatch_cell, 26.0);
        if cell.contains(mx, my) {
            frame.rect_clipped(cell, RADIUS_ROW, app.palette.hover, body);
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
            frame.stroke(&[Stroke::Circle(cx, cy, dot_r + 2.5)], 1.2, dot_color, body);
        }
        frame.rect_clipped(dot, dot_r, dot_color, body);
        record_hit(
            app,
            HitLayer::Settings,
            cell.intersect(body),
            PairHit::SetEmployeeBadge(idx),
        );
        sx += swatch_cell;
    }
    y += ROW_H;

    // 3. 客户端（controls::popup_value）
    draw_inset_separator(&app.palette, frame, g1, y, body);
    let r_client = Rect::new(g1.x, y, g1.w, ROW_H);
    app.pair.client_row_rect = draw_settings_popup_row(
        app,
        frame,
        r_client,
        t!("pair-emp-field-client"),
        harness.client_label(),
        body,
        PairHit::OpenClientPicker,
    );
    y += ROW_H;

    // 4. 模型（controls::popup_value）
    draw_inset_separator(&app.palette, frame, g1, y, body);
    let r_model = Rect::new(g1.x, y, g1.w, ROW_H);
    let model_name = app.pair.model_display_name(harness, model.as_deref());
    app.pair.model_row_rect = draw_settings_popup_row(
        app,
        frame,
        r_model,
        t!("pair-emp-field-model"),
        &model_name,
        body,
        PairHit::OpenModelPicker,
    );
    y += ROW_H;

    // 5. 推理强度（客户端原生英文标识，controls::popup_value）
    draw_inset_separator(&app.palette, frame, g1, y, body);
    let r_effort = Rect::new(g1.x, y, g1.w, ROW_H);
    let effort_name = PairState::effort_label(app.pair.employee_draft.effort.as_deref());
    app.pair.effort_row_rect = draw_settings_popup_row(
        app,
        frame,
        r_effort,
        t!("pair-emp-field-effort"),
        &effort_name,
        body,
        PairHit::OpenEffortPicker,
    );
    y += ROW_H;

    // 6. 速度（仅 Codex 且所选模型有 service_tiers 时显示，如 Fast -> priority）
    if show_speed {
        draw_inset_separator(&app.palette, frame, g1, y, body);
        let r_speed = Rect::new(g1.x, y, g1.w, ROW_H);
        let speed_val = app
            .pair
            .service_tier_display_name(
                harness,
                model.as_deref(),
                app.pair.employee_draft.service_tier.as_deref(),
            )
            .unwrap_or_else(|| t!("pair-model-default").to_owned());
        app.pair.service_tier_row_rect = draw_settings_popup_row(
            app,
            frame,
            r_speed,
            t!("pair-emp-field-speed"),
            &speed_val,
            body,
            PairHit::OpenServiceTierPicker,
        );
        y += ROW_H;
    }

    // 7. CO-SOUL.md 提示词行
    draw_inset_separator(&app.palette, frame, g1, y, body);
    let r_soul = Rect::new(g1.x, y, g1.w, ROW_H);
    if r_soul.contains(mx, my) {
        frame.rect_clipped(r_soul, RADIUS_ROW, app.palette.hover, body);
    }
    icons::document(
        frame,
        (r_soul.x + 15.0, r_soul.y + 13.0),
        (11.5, 14.0),
        app.palette.text_muted,
        body,
    );
    ui_text(
        frame,
        app,
        r_soul.x + 36.0,
        r_soul,
        "CO-SOUL.md",
        app.palette.text,
        body,
    );
    let edit_text = t!("pair-btn-edit-soul");
    let ew = frame.measure(Font::ui(app.fonts.ui_small), edit_text);
    ui_text_small(
        frame,
        app,
        r_soul.right() - 26.0 - ew,
        r_soul,
        edit_text,
        app.palette.text_muted,
        body,
    );
    icons::chevron(
        frame,
        (r_soul.right() - 14.0, r_soul.y + r_soul.h / 2.0),
        6.0,
        icons::Direction::Right,
        app.palette.text_dim,
        body,
    );
    record_hit(
        app,
        HitLayer::Settings,
        r_soul.intersect(body),
        PairHit::OpenEmployeeSoul,
    );
    y = g1.bottom() + 18.0;

    // 第 2 组：当前客户端的「订阅与用量」（含 60fps 旋转刷新按钮）
    y = draw_usage_section(app, frame, x, y, w, Some(harness), body);
    y += 14.0;

    // 底部保存 / 添加 / 取消操作行
    let is_new = matches!(app.pair.settings_detail, Some(SettingsAgentView::New));
    let action_row = Rect::new(x, y, w, 30.0);
    let live_err = app
        .pair
        .employee_draft
        .error
        .clone()
        .or_else(|| app.pair.validate_employee_draft());
    let save_label = if is_new {
        t!("pair-btn-add")
    } else {
        t!("pair-btn-save")
    };
    let cancel_label = t!("pair-btn-cancel");
    let sw = (frame.measure(Font::ui(app.fonts.ui_small), save_label) + 28.0).max(74.0);
    let cw = (frame.measure(Font::ui(app.fonts.ui_small), cancel_label) + 22.0).max(64.0);
    let save_rect = Rect::new(action_row.right() - sw, action_row.y, sw, 30.0);
    let cancel_rect = Rect::new(save_rect.x - 8.0 - cw, action_row.y, cw, 30.0);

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
            body,
        );
    }

    draw_ghost_button(
        app,
        frame,
        cancel_rect,
        cancel_label,
        app.palette.text_muted,
        body,
        HitLayer::Settings,
        PairHit::CancelEmployee,
    );
    draw_pair_button(
        app,
        frame,
        save_rect,
        save_label,
        true,
        live_err.is_some(),
        body,
        HitLayer::Settings,
        PairHit::SaveEmployee,
    );

    y = action_row.bottom() + 20.0;
    app.pair.settings_content_h = (y - start_y).max(0.0);
    caret
}

/// 绘制单行 `controls::popup_value` 设置行，返回下拉锚点矩形。
fn draw_settings_popup_row(
    app: &mut App,
    frame: &mut Frame<'_>,
    row: Rect,
    title: &str,
    value: &str,
    clip: Rect,
    hit: PairHit,
) -> Rect {
    let (mx, my) = app.pair_mouse_position();
    ui_text(frame, app, row.x + 14.0, row, title, app.palette.text, clip);
    let val_w = (row.w * 0.56).clamp(120.0, 280.0);
    let val_rect = Rect::new(row.right() - 8.0 - val_w, row.y + 5.0, val_w, row.h - 10.0);
    let hovered = val_rect.contains(mx, my);
    controls::popup_value(app, frame, val_rect, value, false, hovered, clip);
    record_hit(app, HitLayer::Settings, val_rect.intersect(clip), hit);
    val_rect
}

struct UsageRowData {
    left: String,
    middle: Option<(String, bool)>,
    right: String,
    right_warn: bool,
}

/// 绘制「订阅与用量」分组（标题右侧 `24×24` 动画旋转刷新按钮 + 实时账号/配额数据行），返回新的 `y`。
fn draw_usage_section(
    app: &mut App,
    frame: &mut Frame<'_>,
    x: f32,
    mut y: f32,
    w: f32,
    target: Option<AgentPreset>,
    clip: Rect,
) -> f32 {
    let header = Rect::new(x + 2.0, y, w - 4.0, GROUP_TITLE_H);
    ui_text_small(
        frame,
        app,
        header.x,
        header,
        t!("pair-section-usage"),
        app.palette.text_muted,
        clip,
    );

    // 24×24 圆形刷新按钮：忙时以 `icons::refresh_turned` 60fps 顺时针旋转，完成后同帧恢复 0° 静态箭头。
    let refresh_rect = Rect::new(header.right() - 24.0, y, 24.0, 24.0);
    let (mx, my) = app.pair_mouse_position();
    let hovered = refresh_rect.contains(mx, my);
    let turn = app.pair.refresh_turn(target);
    if hovered && turn.is_none() {
        frame.rect_clipped(refresh_rect, RADIUS_ROW, app.palette.hover, clip);
    }
    let icon_color = if turn.is_some() {
        app.palette.accent
    } else if hovered {
        app.palette.text
    } else {
        app.palette.text_muted
    };
    if let Some(turn) = turn {
        icons::refresh_turned(frame, center(refresh_rect), turn, icon_color, clip);
    } else {
        icons::refresh(frame, center(refresh_rect), icon_color, clip);
    }
    record_hit(
        app,
        HitLayer::Settings,
        refresh_rect.intersect(clip),
        PairHit::RefreshTelemetryUsage(target),
    );
    y += GROUP_TITLE_H + 4.0;

    let presets: &[AgentPreset] = match target {
        Some(AgentPreset::Codex) => &[AgentPreset::Codex],
        Some(AgentPreset::Agy) => &[AgentPreset::Agy],
        None => &[AgentPreset::Codex, AgentPreset::Agy],
    };

    for (p_idx, &harness) in presets.iter().enumerate() {
        if p_idx > 0 {
            y += 10.0;
        }
        let tele = app.pair.telemetry_for(harness).cloned();
        let loading = app.pair.is_telemetry_loading(Some(harness));
        let rows = build_usage_rows(harness, tele.as_ref(), loading);
        let group = Rect::new(x, y, w, (rows.len().max(1) as f32) * ROW_H);
        frame.rect_clipped(group, RADIUS_GROUP, app.palette.group_bg, clip);
        for (idx, row) in rows.iter().enumerate() {
            let rr = Rect::new(group.x, group.y + idx as f32 * ROW_H, group.w, ROW_H);
            if idx > 0 {
                draw_inset_separator(&app.palette, frame, group, rr.y, clip);
            }
            draw_usage_row(app, frame, rr, row, clip);
        }
        y = group.bottom();
    }
    y
}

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
        right_x -= rw.max(112.0) + 12.0;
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
