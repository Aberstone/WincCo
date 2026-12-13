//! 结对编程轻量模态对话框与选择器绘制：
//! - `EmployeePicker` (`460px`)：为槽位 A/B 选择员工或发起招募；
//! - `ModelPicker` (`460px`)：为员工选择探测到的真实可用模型或客户端默认；
//! - `FilePicker` (`560px`)：按「打开的标签 / 项目文件 / 本地文件」关联需求文件；
//! - `IssuePicker` (`560px`)：检索或选择仓库开放的 GitHub Issue；
//! - `SourcePreview` (`560px`)：只读预览已关联的文件或 Issue 正文；
//! - `ConfirmRemoveEmployee` (`460px`)：显式确认移除员工；
//! - `Delivery`：完成开发 · 交付分支预览（无验证命令时无需强制勾选确认即可创建分支）。

use cpui_render::{Color, Font, Frame, Rect};
use winc_i18n::t;
use wincco_pair::{ChangedFileKind, DeliveryPreview, PairPeer};

use super::{
    RADIUS_GROUP, draw_employee_badge, draw_ghost_button, draw_pair_button, draw_pair_input,
    draw_pill_tag,
};
use crate::app::App;
use crate::app::pair::{
    AgentPreset, FilePickerTab, PairBusy, PairFieldId, PairHit, PairModal, PairState, SourceKind,
};
use crate::layout::pair::{PAIR_BUTTON_H, layout_delivery_modal};
use crate::theme::{RADIUS_POPUP, RADIUS_ROW, RADIUS_TAB};
use crate::view::{
    center, draw_card, ellipsize, icons, label as text_label, mono_label, ui_text, ui_text_small,
};

/// 绘制当前打开中的结对模态对话框或锚定下拉选择菜单（若有）。
pub(in crate::view) fn draw(app: &mut App, frame: &mut Frame<'_>) {
    let Some(modal) = app.pair.modal.clone() else {
        return;
    };
    let window = app.layout.window;

    // 客户端 / 模型 / 推理强度三行使用 Winc 原生贴合设置行的弹出浮层菜单（不压暗全屏）。
    match modal {
        PairModal::ClientPicker => {
            app.pair.push_hit(window, PairHit::ModalScrim);
            draw_client_dropdown(app, frame, window);
            return;
        }
        PairModal::ModelPicker => {
            app.pair.push_hit(window, PairHit::ModalScrim);
            draw_model_dropdown(app, frame, window);
            return;
        }
        PairModal::EffortPicker => {
            app.pair.push_hit(window, PairHit::ModalScrim);
            draw_effort_dropdown(app, frame, window);
            return;
        }
        _ => {}
    }

    frame.rect(window, app.palette.scrim_strong);
    app.pair.push_hit(window, PairHit::ModalScrim);

    match modal {
        PairModal::EmployeePicker(peer) => draw_employee_picker(app, frame, window, peer),
        PairModal::FilePicker => draw_file_picker(app, frame, window),
        PairModal::IssuePicker => draw_issue_picker(app, frame, window),
        PairModal::SourcePreview(kind) => draw_source_preview(app, frame, window, kind),
        PairModal::ConfirmRemoveEmployee { name, .. } => {
            draw_confirm_remove_modal(app, frame, window, &name);
        }
        PairModal::Delivery => draw_delivery_modal(app, frame, window),
        PairModal::ClientPicker | PairModal::ModelPicker | PairModal::EffortPicker => {}
    }
}

/// 居中对话框外壳：返回 `(card, content_rect)`，并绘制标题行与右上角关闭按钮。
fn draw_dialog_shell(
    app: &mut App,
    frame: &mut Frame<'_>,
    window: Rect,
    max_w: f32,
    max_h: f32,
    title: &str,
) -> (Rect, Rect) {
    let w = max_w.min((window.w - 32.0).max(280.0));
    let h = max_h.min((window.h - 48.0).max(200.0));
    let card = Rect::new(
        window.x + ((window.w - w) / 2.0).round(),
        window.y + ((window.h - h) / 2.0).round(),
        w,
        h,
    );
    let p = &*app.palette;
    frame.rect_clipped(card, RADIUS_GROUP, p.popup_border, window);
    frame.rect_clipped(
        card.inset(1.0, 1.0),
        (RADIUS_GROUP - 1.0).max(0.0),
        p.editor_bg,
        window,
    );
    app.pair.push_hit(card, PairHit::ModalSurface);

    let title_row = Rect::new(card.x + 20.0, card.y + 12.0, card.w - 68.0, 28.0);
    let shown = ellipsize(frame, title, app.fonts.ui + 2.0, title_row.w);
    text_label(
        frame,
        app,
        app.fonts.ui + 2.0,
        (title_row.x, title_row),
        &shown,
        p.text,
        card,
    );

    let close_rect = Rect::new(card.right() - 44.0, card.y + 12.0, 28.0, 28.0);
    let (mx, my) = app.pair_mouse_position();
    if close_rect.contains(mx, my) {
        frame.rect_clipped(close_rect, RADIUS_ROW, p.hover, card);
    }
    icons::close(frame, center(close_rect), 7.5, p.text_muted, card);
    app.pair.push_hit(close_rect, PairHit::CloseModal);

    let content = Rect::new(
        card.x + 20.0,
        card.y + 50.0,
        (card.w - 40.0).max(40.0),
        (card.h - 68.0).max(40.0),
    );
    (card, content)
}

/// `460px` 结对员工选择器。
fn draw_employee_picker(app: &mut App, frame: &mut Frame<'_>, window: Rect, peer: PairPeer) {
    let roster = app.pair.roster.clone();
    let desired_h = (52.0 + roster.len() as f32 * 50.0 + 54.0).clamp(210.0, 460.0);
    let (_card, content) = draw_dialog_shell(
        app,
        frame,
        window,
        460.0,
        desired_h,
        t!("pair-dialog-select-employee"),
    );
    app.pair.modal_viewport = content;

    let current_id = match peer {
        PairPeer::AgentA => app.pair.form.selected_employee_a.clone(),
        PairPeer::AgentB => app.pair.form.selected_employee_b.clone(),
    };
    let other_id = match peer {
        PairPeer::AgentA => app.pair.form.selected_employee_b.clone(),
        PairPeer::AgentB => app.pair.form.selected_employee_a.clone(),
    };

    let start_y = content.y - app.pair.modal_scroll;
    let mut y = start_y;
    let (mx, my) = app.pair_mouse_position();

    for emp in &roster {
        let row = Rect::new(content.x, y, content.w, 46.0);
        let is_current = emp.id == current_id;
        let is_other = emp.id == other_id && roster.len() >= 2;

        if !is_other && row.contains(mx, my) {
            frame.rect_clipped(row, RADIUS_TAB, app.palette.hover, content);
        }

        let cy = row.y + row.h / 2.0;
        let badge = Rect::new(row.x + 8.0, (cy - 11.0).round(), 22.0, 22.0);
        draw_employee_badge(app, frame, badge, emp.badge_index, &emp.initial(), content);

        let right_edge = if is_other {
            let txt = t!("pair-emp-other-selected");
            let tw = frame.measure(Font::ui(app.fonts.ui_small), txt);
            ui_text_small(
                frame,
                app,
                row.right() - 8.0 - tw,
                row,
                txt,
                app.palette.text_dim,
                content,
            );
            row.right() - 16.0 - tw
        } else if is_current {
            icons::check(
                frame,
                (row.right() - 16.0, row.y + row.h / 2.0),
                10.0,
                app.palette.accent,
                content,
            );
            row.right() - 32.0
        } else {
            row.right() - 10.0
        };

        let tx = badge.right() + 10.0;
        let avail = (right_edge - tx).max(40.0);
        let model = app
            .pair
            .model_display_name(emp.harness, emp.model.as_deref());
        let line1 = format!("{} · {}", emp.display_name(), model);
        let (quota, _) = app.pair.short_quota_summary(emp);
        let line2 = if quota.is_empty() {
            emp.harness.client_label().to_owned()
        } else {
            format!("{} · {quota}", emp.harness.client_label())
        };

        let l1 = ellipsize(frame, &line1, app.fonts.ui, avail);
        let l2 = ellipsize(frame, &line2, app.fonts.ui_small, avail);
        let name_col = if is_other {
            app.palette.text_dim
        } else {
            app.palette.text
        };
        ui_text(
            frame,
            app,
            tx,
            Rect::new(tx, row.y + 5.0, avail, 18.0),
            &l1,
            name_col,
            content,
        );
        ui_text_small(
            frame,
            app,
            tx,
            Rect::new(tx, row.y + 24.0, avail, 16.0),
            &l2,
            app.palette.text_muted,
            content,
        );

        if !is_other {
            app.pair.push_hit(
                row.intersect(content),
                PairHit::AssignEmployee {
                    peer,
                    id: emp.id.clone(),
                },
            );
        }
        y += row.h + 2.0;
    }

    // 分隔线 + 底部「+ 招募 Agent 员工」
    y += 4.0;
    frame.rect_clipped(
        Rect::new(content.x, y, content.w, 1.0),
        0.0,
        app.palette.separator,
        content,
    );
    y += 7.0;
    let recruit_row = Rect::new(content.x, y, content.w, 36.0);
    if recruit_row.contains(mx, my) {
        frame.rect_clipped(recruit_row, RADIUS_TAB, app.palette.hover, content);
    }
    icons::plus(
        frame,
        (recruit_row.x + 18.0, recruit_row.y + recruit_row.h / 2.0),
        8.0,
        app.palette.text_muted,
        content,
    );
    ui_text(
        frame,
        app,
        recruit_row.x + 34.0,
        recruit_row,
        t!("pair-title-recruit"),
        app.palette.text,
        content,
    );
    app.pair.push_hit(
        recruit_row.intersect(content),
        PairHit::StartRecruit(Some(peer)),
    );
    y += recruit_row.h + 8.0;

    app.pair.modal_content_h = (y - start_y).max(0.0);
}

/// 下拉选择菜单的单条选项数据。
struct DropdownItem {
    label: String,
    selected: bool,
    hit: PairHit,
}

/// 贴合「客户端」设置行弹出的 Winc 原生下拉选择菜单。
fn draw_client_dropdown(app: &mut App, frame: &mut Frame<'_>, window: Rect) {
    let current = app.pair.employee_draft.harness;
    let items: Vec<DropdownItem> = AgentPreset::ALL
        .into_iter()
        .map(|preset| DropdownItem {
            label: preset.client_label().to_owned(),
            selected: preset == current,
            hit: PairHit::PickClient(preset),
        })
        .collect();
    draw_anchored_dropdown(app, frame, window, app.pair.dropdown_anchor, &items);
}

/// 贴合「模型」设置行弹出的 Winc 原生下拉选择菜单。
fn draw_model_dropdown(app: &mut App, frame: &mut Frame<'_>, window: Rect) {
    let options = app.pair.model_options(app.pair.employee_draft.harness);
    let current = app.pair.employee_draft.model.clone();
    let items: Vec<DropdownItem> = options
        .into_iter()
        .map(|(model_id, label)| DropdownItem {
            selected: current == model_id,
            label,
            hit: PairHit::PickModel(model_id),
        })
        .collect();
    draw_anchored_dropdown(app, frame, window, app.pair.dropdown_anchor, &items);
}

/// 贴合「推理强度」设置行弹出的 Winc 原生下拉选择菜单（展示客户端原生英文标识）。
fn draw_effort_dropdown(app: &mut App, frame: &mut Frame<'_>, window: Rect) {
    let options = app.pair.effort_options_for(
        app.pair.employee_draft.harness,
        app.pair.employee_draft.model.as_deref(),
    );
    let current = app.pair.employee_draft.effort.clone();
    let items: Vec<DropdownItem> = options
        .into_iter()
        .map(|effort| DropdownItem {
            label: PairState::effort_label(effort.as_deref()),
            selected: current == effort,
            hit: PairHit::PickEffort(effort),
        })
        .collect();
    draw_anchored_dropdown(app, frame, window, app.pair.dropdown_anchor, &items);
}

/// Winc 原生风格锚定下拉选择浮层（`popup_bg` + `popup_border` + 阴影卡片，空间不足时自动向上翻转，超长可滚轮滚动）。
fn draw_anchored_dropdown(
    app: &mut App,
    frame: &mut Frame<'_>,
    window: Rect,
    anchor: Rect,
    items: &[DropdownItem],
) {
    const PAD: f32 = 5.0;
    const ROW_H: f32 = 30.0;
    const ROW_GAP: f32 = 2.0;
    const MAX_H: f32 = 300.0;

    let max_label_w = items
        .iter()
        .map(|item| frame.measure(Font::ui(app.fonts.ui), &item.label))
        .fold(0.0_f32, f32::max);
    let menu_w = (max_label_w + 56.0)
        .clamp(200.0, 320.0)
        .min((window.w - 24.0).max(160.0));

    let content_h = if items.is_empty() {
        ROW_H
    } else {
        items.len() as f32 * ROW_H + items.len().saturating_sub(1) as f32 * ROW_GAP
    };
    let menu_h = (content_h + PAD * 2.0)
        .min(MAX_H)
        .min((window.h - 24.0).max(60.0));

    let (x, y) = if anchor.w > 0.0 && anchor.h > 0.0 {
        let x = (anchor.right() - 8.0 - menu_w).clamp(
            window.x + 12.0,
            (window.right() - 12.0 - menu_w).max(window.x + 12.0),
        );
        let below_y = anchor.bottom() + 4.0;
        let room_below = window.bottom() - 12.0 - below_y;
        let room_above = anchor.y - 4.0 - (window.y + 12.0);
        let y = if room_below >= menu_h || room_below >= room_above {
            below_y.min((window.bottom() - 12.0 - menu_h).max(window.y + 12.0))
        } else {
            (anchor.y - 4.0 - menu_h).max(window.y + 12.0)
        };
        (x.round(), y.round())
    } else {
        (
            (window.x + (window.w - menu_w) / 2.0).round(),
            (window.y + (window.h - menu_h) / 2.0).round(),
        )
    };

    let card = Rect::new(x, y, menu_w, menu_h);
    draw_card(
        frame,
        &app.palette,
        card,
        RADIUS_POPUP,
        app.palette.popup_bg,
    );
    app.pair.push_hit(card, PairHit::ModalSurface);

    let viewport = card.inset(PAD, PAD);
    app.pair.modal_viewport = viewport;
    app.pair.modal_content_h = content_h;

    let max_scroll = (content_h - viewport.h).max(0.0);
    if app.pair.modal_scroll > max_scroll {
        app.pair.modal_scroll = max_scroll;
    }

    let mut row_y = viewport.y - app.pair.modal_scroll;
    let (mx, my) = app.pair_mouse_position();

    for item in items {
        let row = Rect::new(viewport.x, row_y, viewport.w, ROW_H);
        if row.bottom() >= viewport.y && row.y <= viewport.bottom() {
            if item.selected {
                frame.rect_clipped(row, RADIUS_ROW, app.palette.selected_inactive, viewport);
            } else if row.contains(mx, my) {
                frame.rect_clipped(row, RADIUS_ROW, app.palette.hover, viewport);
            }

            let avail = (row.w - 36.0).max(40.0);
            let shown = ellipsize(frame, &item.label, app.fonts.ui, avail);
            ui_text(
                frame,
                app,
                row.x + 10.0,
                row,
                &shown,
                app.palette.text,
                viewport,
            );
            if item.selected {
                icons::check(
                    frame,
                    (row.right() - 14.0, row.y + row.h / 2.0),
                    10.0,
                    app.palette.accent,
                    viewport,
                );
            }
            app.pair.push_hit(row.intersect(viewport), item.hit.clone());
        }
        row_y += ROW_H + ROW_GAP;
    }
}

/// `560px` 「添加需求文件」弹窗（打开的标签 / 项目文件 / 本地文件）。
fn draw_file_picker(app: &mut App, frame: &mut Frame<'_>, window: Rect) {
    let (_card, content) =
        draw_dialog_shell(app, frame, window, 560.0, 460.0, t!("pair-dialog-add-file"));

    // 3 分段：打开的标签 / 项目文件 / 本地文件
    let seg_rect = Rect::new(content.x, content.y, content.w, 28.0);
    frame.rect_clipped(seg_rect, RADIUS_TAB, app.palette.hover, content);
    let inner = seg_rect.inset(2.0, 2.0);
    let sw = ((inner.w - 4.0) / 3.0).floor();
    let tabs = [
        (FilePickerTab::OpenTabs, t!("pair-files-tab-open")),
        (FilePickerTab::ProjectFiles, t!("pair-files-tab-project")),
        (FilePickerTab::LocalFile, t!("pair-files-tab-local")),
    ];
    let (mx, my) = app.pair_mouse_position();
    for (idx, (tab, label)) in tabs.into_iter().enumerate() {
        let r = Rect::new(inner.x + idx as f32 * (sw + 2.0), inner.y, sw, inner.h);
        let active = app.pair.form.file_picker_tab == tab;
        if active {
            frame.rect_clipped(r, RADIUS_ROW, app.palette.selected_inactive, content);
        } else if r.contains(mx, my) {
            frame.rect_clipped(r, RADIUS_ROW, app.palette.hover, content);
        }
        let tw = frame.measure(Font::ui(app.fonts.ui_small), label);
        ui_text_small(
            frame,
            app,
            r.x + ((r.w - tw) / 2.0).max(4.0),
            r,
            label,
            if active {
                app.palette.text
            } else {
                app.palette.text_muted
            },
            content,
        );
        app.pair
            .push_hit(r.intersect(content), PairHit::SetFilePickerTab(tab));
    }

    let mut y = seg_rect.bottom() + 12.0;

    if app.pair.form.file_picker_tab == FilePickerTab::LocalFile {
        let browse_row = Rect::new(content.x, y, content.w, 40.0);
        if browse_row.contains(mx, my) {
            frame.rect_clipped(browse_row, RADIUS_TAB, app.palette.hover, content);
        } else {
            frame.rect_clipped(browse_row, RADIUS_TAB, app.palette.group_bg, content);
        }
        icons::folder(
            frame,
            (browse_row.x + 12.0, browse_row.y + 13.0),
            false,
            app.palette.text_muted,
            content,
        );
        ui_text(
            frame,
            app,
            browse_row.x + 34.0,
            browse_row,
            t!("pair-btn-browse-local-file"),
            app.palette.text,
            content,
        );
        app.pair
            .push_hit(browse_row.intersect(content), PairHit::BrowseLocalFile);
        app.pair.modal_viewport = Rect::default();
        app.pair.modal_content_h = 0.0;
        return;
    }

    // 过滤输入框
    let filter_rect = Rect::new(content.x, y, content.w, 30.0);
    let base = app.palette.group_bg;
    draw_pair_input(
        app,
        frame,
        filter_rect,
        base,
        PairFieldId::FileFilter,
        t!("pair-files-filter-placeholder"),
        false,
        content,
    );
    y = filter_rect.bottom() + 8.0;

    let list_view = Rect::new(content.x, y, content.w, (content.bottom() - y).max(20.0));
    app.pair.modal_viewport = list_view;

    let query = app.pair.form.file_filter.text().trim().to_ascii_lowercase();
    let repo_root = app
        .git
        .root
        .clone()
        .or_else(|| app.editor.root().map(std::path::Path::to_path_buf));

    let candidates: Vec<(std::path::PathBuf, String)> = match app.pair.form.file_picker_tab {
        FilePickerTab::OpenTabs => app
            .editor
            .documents
            .iter()
            .filter_map(|doc| {
                let path = doc.path.clone()?;
                let display = repo_root
                    .as_deref()
                    .and_then(|r| path.strip_prefix(r).ok())
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_else(|| path.to_string_lossy().replace('\\', "/"));
                Some((path, display))
            })
            .filter(|(_, d)| query.is_empty() || d.to_ascii_lowercase().contains(&query))
            .collect(),
        FilePickerTab::ProjectFiles => app
            .pair
            .project_files
            .iter()
            .filter(|(_, d)| query.is_empty() || d.to_ascii_lowercase().contains(&query))
            .cloned()
            .collect(),
        FilePickerTab::LocalFile => Vec::new(),
    };

    if candidates.is_empty() {
        ui_text_small(
            frame,
            app,
            list_view.x + 8.0,
            Rect::new(
                list_view.x + 8.0,
                list_view.y + 12.0,
                list_view.w - 16.0,
                20.0,
            ),
            t!("pair-files-empty"),
            app.palette.text_muted,
            list_view,
        );
        app.pair.modal_content_h = 0.0;
        return;
    }

    let start_y = list_view.y - app.pair.modal_scroll;
    let mut ly = start_y;
    for (path, display) in candidates {
        let row = Rect::new(list_view.x, ly, list_view.w, 34.0);
        ly += 36.0;
        if row.bottom() < list_view.y || row.y > list_view.bottom() {
            continue;
        }
        let already = app.pair.form.attached_files.iter().any(|f| f.path == path);
        if !already && row.contains(mx, my) {
            frame.rect_clipped(row, RADIUS_ROW, app.palette.hover, list_view);
        }
        icons::document(
            frame,
            (row.x + 8.0, row.y + 10.0),
            (11.0, 13.0),
            app.palette.text_muted,
            list_view,
        );
        let shown = ellipsize(frame, &display, app.fonts.ui, (row.w - 60.0).max(40.0));
        ui_text(
            frame,
            app,
            row.x + 28.0,
            row,
            &shown,
            if already {
                app.palette.text_muted
            } else {
                app.palette.text
            },
            list_view,
        );
        if already {
            icons::check(
                frame,
                (row.right() - 16.0, row.y + row.h / 2.0),
                10.0,
                app.palette.accent,
                list_view,
            );
        } else {
            icons::plus(
                frame,
                (row.right() - 16.0, row.y + row.h / 2.0),
                7.5,
                app.palette.text_muted,
                list_view,
            );
            app.pair
                .push_hit(row.intersect(list_view), PairHit::AttachFilePath(path));
        }
    }
    app.pair.modal_content_h = (ly - start_y + 8.0).max(0.0);
}

/// `560px` 「添加 GitHub Issue」弹窗（编号 / URL 检索 + 当前仓库开放 Issue 列表）。
fn draw_issue_picker(app: &mut App, frame: &mut Frame<'_>, window: Rect) {
    let (_card, content) = draw_dialog_shell(
        app,
        frame,
        window,
        560.0,
        460.0,
        t!("pair-dialog-add-issue"),
    );

    let fetch_label = if app.pair.form.issue_loading {
        t!("pair-usage-loading")
    } else {
        t!("pair-btn-fetch-issue")
    };
    let fetch_w = (frame.measure(Font::ui(app.fonts.ui_small), fetch_label) + 22.0).max(68.0);
    let query_rect = Rect::new(
        content.x,
        content.y,
        (content.w - fetch_w - 8.0).max(120.0),
        30.0,
    );
    let base = app.palette.group_bg;
    draw_pair_input(
        app,
        frame,
        query_rect,
        base,
        PairFieldId::IssueQuery,
        t!("pair-issue-query-placeholder"),
        false,
        content,
    );
    draw_pair_button(
        app,
        frame,
        Rect::new(query_rect.right() + 8.0, content.y, fetch_w, 30.0),
        fetch_label,
        true,
        app.pair.form.issue_loading || app.pair.form.issue_query.text().trim().is_empty(),
        content,
        PairHit::FetchIssueFromInput,
    );

    let mut y = query_rect.bottom() + 10.0;

    if let Some(err) = app.pair.form.issue_error.clone() {
        let shown = ellipsize(frame, &err, app.fonts.ui_small, content.w);
        ui_text_small(
            frame,
            app,
            content.x,
            Rect::new(content.x, y, content.w, 20.0),
            &shown,
            app.palette.warning,
            content,
        );
        y += 24.0;
    }

    let list_view = Rect::new(content.x, y, content.w, (content.bottom() - y).max(20.0));
    app.pair.modal_viewport = list_view;

    if app.pair.form.issues_loading {
        ui_text_small(
            frame,
            app,
            list_view.x + 6.0,
            Rect::new(
                list_view.x + 6.0,
                list_view.y + 8.0,
                list_view.w - 12.0,
                20.0,
            ),
            t!("pair-usage-loading"),
            app.palette.text_muted,
            list_view,
        );
        app.pair.modal_content_h = 0.0;
        return;
    }

    let query = app.pair.form.issue_query.text().trim().to_ascii_lowercase();
    let issues: Vec<_> = app
        .pair
        .form
        .issues_list
        .iter()
        .filter(|it| {
            query.is_empty()
                || it.title.to_ascii_lowercase().contains(&query)
                || format!("#{}", it.number).contains(&query)
        })
        .cloned()
        .collect();

    if issues.is_empty() {
        ui_text_small(
            frame,
            app,
            list_view.x + 6.0,
            Rect::new(
                list_view.x + 6.0,
                list_view.y + 8.0,
                list_view.w - 12.0,
                20.0,
            ),
            t!("pair-issues-empty"),
            app.palette.text_muted,
            list_view,
        );
        app.pair.modal_content_h = 0.0;
        return;
    }

    let selected_num = app.pair.form.selected_issue.as_ref().map(|i| i.number);
    let start_y = list_view.y - app.pair.modal_scroll;
    let mut ly = start_y;
    let (mx, my) = app.pair_mouse_position();

    for it in issues {
        let row = Rect::new(list_view.x, ly, list_view.w, 42.0);
        ly += 44.0;
        if row.bottom() < list_view.y || row.y > list_view.bottom() {
            continue;
        }
        let is_selected = selected_num == Some(it.number);
        if row.contains(mx, my) {
            frame.rect_clipped(row, RADIUS_ROW, app.palette.hover, list_view);
        }
        let title = format!("#{}  {}", it.number, it.title);
        let shown = ellipsize(frame, &title, app.fonts.ui, (row.w - 42.0).max(40.0));
        ui_text(
            frame,
            app,
            row.x + 8.0,
            Rect::new(row.x + 8.0, row.y + 4.0, row.w - 42.0, 18.0),
            &shown,
            app.palette.text,
            list_view,
        );
        let sub = if it.labels.is_empty() {
            it.url.clone()
        } else {
            it.labels.join(" · ")
        };
        let sub_shown = ellipsize(frame, &sub, app.fonts.ui_small, (row.w - 42.0).max(40.0));
        ui_text_small(
            frame,
            app,
            row.x + 8.0,
            Rect::new(row.x + 8.0, row.y + 22.0, row.w - 42.0, 16.0),
            &sub_shown,
            app.palette.text_muted,
            list_view,
        );
        if is_selected {
            icons::check(
                frame,
                (row.right() - 16.0, row.y + row.h / 2.0),
                10.0,
                app.palette.accent,
                list_view,
            );
        } else {
            icons::plus(
                frame,
                (row.right() - 16.0, row.y + row.h / 2.0),
                7.5,
                app.palette.text_muted,
                list_view,
            );
            app.pair.push_hit(
                row.intersect(list_view),
                PairHit::FetchIssueNumber(it.number),
            );
        }
    }
    app.pair.modal_content_h = (ly - start_y + 8.0).max(0.0);
}

/// `560px` 只读预览单条已添加来源（文件正文或 GitHub Issue 正文）。
fn draw_source_preview(app: &mut App, frame: &mut Frame<'_>, window: Rect, kind: SourceKind) {
    let (title, path_line, body) = match kind {
        SourceKind::Issue => match &app.pair.form.selected_issue {
            Some(issue) => (
                format!("#{} · {}", issue.number, issue.title),
                issue.url.clone(),
                issue.body.clone(),
            ),
            None => return,
        },
        SourceKind::File(idx) => match app.pair.form.attached_files.get(idx) {
            Some(file) => (
                file.rel_display.clone(),
                file.path.display().to_string(),
                file.content.clone(),
            ),
            None => return,
        },
    };

    let (_card, content) = draw_dialog_shell(app, frame, window, 560.0, 480.0, &title);
    let mut y = content.y;
    if !path_line.is_empty() {
        let shown = ellipsize(frame, &path_line, app.fonts.ui_small, content.w);
        ui_text_small(
            frame,
            app,
            content.x,
            Rect::new(content.x, y, content.w, 18.0),
            &shown,
            app.palette.text_muted,
            content,
        );
        y += 22.0;
        frame.rect_clipped(
            Rect::new(content.x, y, content.w, 1.0),
            0.0,
            app.palette.separator,
            content,
        );
        y += 8.0;
    }

    let body_view = Rect::new(content.x, y, content.w, (content.bottom() - y).max(24.0));
    app.pair.modal_viewport = body_view;

    let lh = 18.0;
    let start_y = body_view.y - app.pair.modal_scroll;
    let mut ly = start_y;
    for line in body.lines().take(500) {
        if ly + lh >= body_view.y && ly <= body_view.bottom() {
            let shown = ellipsize(frame, line, app.fonts.code.min(12.5), body_view.w);
            mono_label(
                frame,
                app,
                app.fonts.code.min(12.5),
                (body_view.x, Rect::new(body_view.x, ly, body_view.w, lh)),
                &shown,
                app.palette.text,
                body_view,
            );
        }
        ly += lh;
    }
    app.pair.modal_content_h = (ly - start_y + 12.0).max(0.0);
}

/// `460px` 显式确认移除 Agent 员工弹窗（`要移除「{ $name }」吗？`）。
fn draw_confirm_remove_modal(app: &mut App, frame: &mut Frame<'_>, window: Rect, name: &str) {
    let (_card, content) = draw_dialog_shell(
        app,
        frame,
        window,
        460.0,
        164.0,
        t!("pair-dialog-remove-title"),
    );

    let msg = t!("pair-dialog-remove-body", name = name);
    ui_text(
        frame,
        app,
        content.x,
        Rect::new(content.x, content.y + 4.0, content.w, 24.0),
        &msg,
        app.palette.text,
        content,
    );

    let btn_y = content.bottom() - PAIR_BUTTON_H;
    let remove_label = t!("pair-btn-remove-employee");
    let remove_w = (frame.measure(Font::ui(app.fonts.ui_small), remove_label) + 28.0).max(76.0);
    let remove_rect = Rect::new(content.right() - remove_w, btn_y, remove_w, PAIR_BUTTON_H);

    let cancel_label = t!("pair-btn-cancel");
    let cancel_w = (frame.measure(Font::ui(app.fonts.ui_small), cancel_label) + 24.0).max(68.0);
    let cancel_rect = Rect::new(
        remove_rect.x - 10.0 - cancel_w,
        btn_y,
        cancel_w,
        PAIR_BUTTON_H,
    );

    draw_ghost_button(
        app,
        frame,
        cancel_rect,
        cancel_label,
        app.palette.text_muted,
        content,
        PairHit::CloseModal,
    );
    draw_pair_button(
        app,
        frame,
        remove_rect,
        remove_label,
        true,
        false,
        content,
        PairHit::ConfirmRemoveEmployee,
    );
}

/// 第三阶段「完成开发 · 交付分支」验证预览对话框（无验证命令时无需强制勾选确认即可直接创建分支）。
fn draw_delivery_modal(app: &mut App, frame: &mut Frame<'_>, window: Rect) {
    let Some(preview) = app.pair.snapshot.as_ref().and_then(|s| s.preview.clone()) else {
        return;
    };
    let layout = layout_delivery_modal(window);

    frame.rect_clipped(layout.card, RADIUS_GROUP, app.palette.popup_border, window);
    frame.rect_clipped(
        layout.card.inset(1.0, 1.0),
        (RADIUS_GROUP - 1.0).max(0.0),
        app.palette.editor_bg,
        window,
    );
    app.pair.push_hit(layout.card, PairHit::ModalSurface);

    // 标题行与关闭按钮
    ui_text(
        frame,
        app,
        layout.title.x,
        layout.title,
        t!("pair-delivery-title"),
        app.palette.text,
        layout.card,
    );
    let (mx, my) = app.pair_mouse_position();
    if layout.close.contains(mx, my) {
        frame.rect_clipped(layout.close, RADIUS_ROW, app.palette.hover, layout.card);
    }
    icons::close(
        frame,
        center(layout.close),
        7.5,
        app.palette.text_muted,
        layout.card,
    );
    app.pair.push_hit(layout.close, PairHit::CloseModal);

    // 摘要徽章条（分支名 + 三目录收敛 + 验证测试结果）
    draw_delivery_summary_bar(app, frame, layout.status_row, layout.card, &preview);

    // 可选验证测试输出区
    if let Some(test_res) = &preview.test_result {
        draw_delivery_test_output(app, frame, layout.test_output, layout.card, test_res);
    } else {
        frame.rect_clipped(
            layout.test_output,
            RADIUS_ROW,
            app.palette.group_bg,
            layout.card,
        );
        ui_text_small(
            frame,
            app,
            layout.test_output.x + 10.0,
            layout.test_output,
            t!("pair-delivery-test-none"),
            app.palette.text_muted,
            layout.test_output.intersect(layout.card),
        );
        app.pair.delivery_test_viewport = Rect::default();
        app.pair.delivery_test_content_h = 0.0;
    }

    // 左侧：变更文件清单
    draw_delivery_files_list(app, frame, layout.files, layout.card, &preview);

    // 右侧：统一差异预览
    draw_delivery_diff_view(app, frame, layout.diff, layout.card, &preview);

    // 提交信息输入框
    ui_text_small(
        frame,
        app,
        layout.commit_message.x,
        Rect::new(
            layout.commit_message.x,
            layout.commit_message.y - 18.0,
            layout.commit_message.w,
            16.0,
        ),
        t!("pair-delivery-commit-label"),
        app.palette.text_muted,
        layout.card,
    );
    let base = app.palette.group_bg;
    let has_err = app.pair.delivery_error.is_some();
    draw_pair_input(
        app,
        frame,
        layout.commit_message,
        base,
        PairFieldId::CommitMessage,
        t!("pair-delivery-commit-placeholder"),
        has_err,
        layout.card,
    );

    if let Some(err) = app.pair.delivery_error.clone() {
        let err_rect = Rect::new(
            layout.commit_message.x,
            layout.commit_message.bottom() + 4.0,
            (layout.resume.x - layout.commit_message.x - 8.0).max(0.0),
            18.0,
        );
        let shown = ellipsize(frame, &err, app.fonts.ui_small, err_rect.w);
        ui_text_small(
            frame,
            app,
            err_rect.x,
            err_rect,
            &shown,
            app.palette.error,
            layout.card,
        );
    }

    let delivering = app.pair.busy == Some(PairBusy::Delivering);
    let deliver_disabled = delivering || preview.changed_files.is_empty();
    let deliver_label = if delivering {
        t!("pair-delivery-btn-delivering")
    } else {
        t!("pair-delivery-btn-deliver")
    };
    draw_pair_button(
        app,
        frame,
        layout.resume,
        t!("pair-delivery-btn-resume"),
        false,
        delivering,
        layout.card,
        PairHit::DeliveryResume,
    );
    draw_pair_button(
        app,
        frame,
        layout.deliver,
        deliver_label,
        true,
        deliver_disabled,
        layout.card,
        PairHit::DeliveryCommit,
    );
}

fn draw_delivery_summary_bar(
    app: &App,
    frame: &mut Frame<'_>,
    rect: Rect,
    clip: Rect,
    preview: &DeliveryPreview,
) {
    let p = &*app.palette;
    let mut x = rect.x;
    let y = rect.y + 3.0;
    let h = 20.0;

    x = draw_pill_tag(
        app,
        frame,
        x,
        y,
        h,
        &preview.target_branch,
        p.group_bg,
        p.text,
        rect.intersect(clip),
    ) + 6.0;

    x = draw_pill_tag(
        app,
        frame,
        x,
        y,
        h,
        t!("pair-delivery-converged"),
        p.git_added.alpha(0.18),
        p.git_added,
        rect.intersect(clip),
    ) + 6.0;

    if let Some(test_res) = &preview.test_result {
        let (label, bg, fg) = if test_res.timed_out {
            (
                t!("pair-delivery-test-timeout").to_owned(),
                p.warning.alpha(0.18),
                p.warning,
            )
        } else if test_res.passed {
            let code = test_res.exit_code.unwrap_or(0);
            (
                t!("pair-delivery-test-passed", code = code),
                p.git_added.alpha(0.18),
                p.git_added,
            )
        } else {
            let code = test_res.exit_code.unwrap_or(-1);
            (
                t!("pair-delivery-test-failed", code = code),
                p.error.alpha(0.18),
                p.error,
            )
        };
        let _ = draw_pill_tag(app, frame, x, y, h, &label, bg, fg, rect.intersect(clip));
    }
}

fn draw_delivery_test_output(
    app: &mut App,
    frame: &mut Frame<'_>,
    rect: Rect,
    clip: Rect,
    test_res: &wincco_pair::CommandCheckResult,
) {
    let view = rect.intersect(clip);
    app.pair.delivery_test_viewport = view;
    frame.rect_clipped(view, RADIUS_ROW, app.palette.group_bg, clip);

    let combined = format!(
        "$ {}\n{}{}",
        test_res.command,
        test_res.stdout,
        if test_res.stderr.is_empty() {
            String::new()
        } else {
            format!("\n{}", test_res.stderr)
        }
    );
    let lh = 16.0;
    let start_y = view.y + 6.0 - app.pair.delivery_test_scroll;
    let mut y = start_y;
    for line in combined.lines().take(200) {
        if y + lh >= view.y && y <= view.bottom() {
            let shown = ellipsize(frame, line, app.fonts.code.min(12.0), view.w - 16.0);
            mono_label(
                frame,
                app,
                app.fonts.code.min(12.0),
                (view.x + 8.0, Rect::new(view.x + 8.0, y, view.w - 16.0, lh)),
                &shown,
                if test_res.passed {
                    app.palette.text_muted
                } else {
                    app.palette.error
                },
                view,
            );
        }
        y += lh;
    }
    app.pair.delivery_test_content_h = (y - start_y + 12.0).max(0.0);
}

fn draw_delivery_files_list(
    app: &mut App,
    frame: &mut Frame<'_>,
    rect: Rect,
    clip: Rect,
    preview: &DeliveryPreview,
) {
    let view = rect.intersect(clip);
    frame.rect_clipped(view, RADIUS_ROW, app.palette.group_bg, clip);

    let header = Rect::new(view.x + 8.0, view.y + 6.0, view.w - 16.0, 18.0);
    let title = t!(
        "pair-delivery-changed-files",
        count = preview.changed_files.len()
    );
    ui_text_small(
        frame,
        app,
        header.x,
        header,
        &title,
        app.palette.text_muted,
        view,
    );

    if preview.changed_files.is_empty() {
        ui_text_small(
            frame,
            app,
            view.x + 8.0,
            Rect::new(view.x + 8.0, header.bottom() + 8.0, view.w - 16.0, 20.0),
            t!("pair-delivery-no-changes"),
            app.palette.text_dim,
            view,
        );
        return;
    }

    let mut y = header.bottom() + 6.0;
    let (mx, my) = app.pair_mouse_position();
    for file in &preview.changed_files {
        let row = Rect::new(view.x + 4.0, y, view.w - 8.0, 22.0);
        y += 24.0;
        if row.bottom() > view.bottom() {
            break;
        }
        if row.contains(mx, my) {
            frame.rect_clipped(row, RADIUS_ROW, app.palette.hover, view);
        }
        let (badge, color) = changed_kind_style(&app.palette, file.kind);
        ui_text_small(frame, app, row.x + 6.0, row, badge, color, view);
        let rel = file.path.display().to_string();
        let shown = ellipsize(frame, &rel, app.fonts.ui_small, (row.w - 28.0).max(20.0));
        ui_text_small(
            frame,
            app,
            row.x + 22.0,
            row,
            &shown,
            app.palette.text,
            view,
        );
        app.pair.push_hit(
            row.intersect(view),
            PairHit::DeliveryOpenFile(file.path.clone()),
        );
    }
}

fn changed_kind_style(p: &crate::theme::Palette, kind: ChangedFileKind) -> (&'static str, Color) {
    match kind {
        ChangedFileKind::Added => ("A", p.git_added),
        ChangedFileKind::Modified => ("M", p.git_modified),
        ChangedFileKind::Deleted => ("D", p.git_deleted),
        ChangedFileKind::Renamed => ("R", p.accent),
    }
}

fn draw_delivery_diff_view(
    app: &mut App,
    frame: &mut Frame<'_>,
    rect: Rect,
    clip: Rect,
    preview: &DeliveryPreview,
) {
    let view = rect.intersect(clip);
    app.pair.delivery_diff_viewport = view;
    frame.rect_clipped(view, RADIUS_ROW, app.palette.group_bg, clip);

    let header = Rect::new(view.x + 8.0, view.y + 6.0, view.w - 16.0, 18.0);
    ui_text_small(
        frame,
        app,
        header.x,
        header,
        t!("pair-delivery-diff-title"),
        app.palette.text_muted,
        view,
    );

    let body = Rect::new(
        view.x + 6.0,
        header.bottom() + 4.0,
        (view.w - 12.0).max(0.0),
        (view.bottom() - header.bottom() - 8.0).max(0.0),
    );
    let lh = 16.0;
    let start_y = body.y - app.pair.delivery_diff_scroll;
    let mut y = start_y;

    for line in preview.unified_diff.lines().take(800) {
        if y + lh >= body.y && y <= body.bottom() {
            let (bg, fg) = if line.starts_with('+') && !line.starts_with("+++") {
                (
                    Some(app.palette.git_added.alpha(0.14)),
                    app.palette.git_added,
                )
            } else if line.starts_with('-') && !line.starts_with("---") {
                (
                    Some(app.palette.git_deleted.alpha(0.14)),
                    app.palette.git_deleted,
                )
            } else if line.starts_with("@@") {
                (None, app.palette.accent)
            } else {
                (None, app.palette.text_muted)
            };
            if let Some(bg) = bg {
                frame.rect_clipped(Rect::new(body.x, y, body.w, lh), 2.0, bg, body);
            }
            let shown = ellipsize(frame, line, app.fonts.code.min(12.0), body.w - 8.0);
            mono_label(
                frame,
                app,
                app.fonts.code.min(12.0),
                (body.x + 4.0, Rect::new(body.x + 4.0, y, body.w - 8.0, lh)),
                &shown,
                fg,
                body,
            );
        }
        y += lh;
    }
    app.pair.delivery_diff_content_h = (y - start_y + 12.0).max(0.0);
}
