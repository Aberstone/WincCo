//! Agent 结对锚定下拉菜单与模态对话框绘制：
//! - 设置内锚定下拉（绘制于 `800×560` 设置卡片之上）：`ClientPicker`、`ModelPicker`、`EffortPicker`、`ServiceTierPicker`；
//! - 右侧面板锚定下拉：`AgentSlotDropdown(peer)`、`BaseBranchDropdown`、`RecipientDropdown`；
//! - 工作区模态框：`FilePicker`、`IssuePicker`、`SourcePreview`、`RequirementPreview`、`ConfirmCloseTab`。

use cpui_render::{Font, Frame, Rect};
use winc_i18n::t;
use wincco_pair::{PairPeer, TargetPeer};

use super::panel::recipient_display_label;
use super::{
    HitLayer, RADIUS_GROUP, draw_employee_badge, draw_inset_separator, draw_pair_button,
    draw_pair_input, record_hit,
};
use crate::app::App;
use crate::app::pair::{
    AgentPreset, FilePickerTab, PairFieldId, PairHit, PairModal, PairState, SourceKind,
    assemble_requirement_brief,
};
use crate::theme::{RADIUS_POPUP, RADIUS_ROW, RADIUS_TAB};
use crate::view::{
    center, draw_card, ellipsize, icons, label as text_label, mono_label, ui_text, ui_text_small,
};

/// 绘制打开在「设置 › Agent 结对」卡片之上的锚定下拉菜单（若当前激活的浮层属于设置内下拉）。
pub(in crate::view) fn draw_settings(app: &mut App, frame: &mut Frame<'_>) {
    let Some(modal) = app.pair.modal.clone() else {
        return;
    };
    if !modal.is_settings_dropdown() {
        return;
    }
    let window = app.layout.window;
    record_hit(app, HitLayer::Dropdown, window, PairHit::ModalScrim);
    match modal {
        PairModal::ClientPicker => draw_client_dropdown(app, frame, window),
        PairModal::ModelPicker => draw_model_dropdown(app, frame, window),
        PairModal::EffortPicker => draw_effort_dropdown(app, frame, window),
        PairModal::ServiceTierPicker => draw_service_tier_dropdown(app, frame, window),
        _ => {}
    }
}

/// 绘制工作区级（底部面板触发）的锚定下拉菜单或模态对话框（仅当设置浮层未打开时调用）。
pub(in crate::view) fn draw_workspace(app: &mut App, frame: &mut Frame<'_>) {
    let Some(modal) = app.pair.modal.clone() else {
        return;
    };
    if modal.is_settings_dropdown() {
        return;
    }
    let window = app.layout.window;

    if modal.is_anchored_dropdown() {
        record_hit(app, HitLayer::Dropdown, window, PairHit::ModalScrim);
        match modal {
            PairModal::AgentSlotDropdown(peer) => {
                draw_agent_slot_dropdown(app, frame, window, peer);
            }
            PairModal::BaseBranchDropdown => draw_base_branch_dropdown(app, frame, window),
            PairModal::RecipientDropdown => draw_recipient_dropdown(app, frame, window),
            _ => {}
        }
        return;
    }

    frame.rect(window, app.palette.scrim_strong);
    record_hit(app, HitLayer::Dropdown, window, PairHit::ModalScrim);

    match modal {
        PairModal::FilePicker => draw_file_picker(app, frame, window),
        PairModal::IssuePicker => draw_issue_picker(app, frame, window),
        PairModal::SourcePreview(kind) => draw_source_preview(app, frame, window, kind),
        PairModal::RequirementPreview => draw_requirement_preview(app, frame, window),
        PairModal::SyncStatus => draw_sync_status_modal(app, frame, window),
        PairModal::ConfirmCloseTab { task_id, branch } => {
            draw_confirm_close_tab_modal(app, frame, window, task_id, &branch);
        }
        _ => {}
    }
}

/// 锚定下拉菜单单条选项数据。
struct DropdownItem {
    label: String,
    subtitle: Option<String>,
    selected: bool,
    disabled: bool,
    separator_before: bool,
    badge: Option<(usize, String)>,
    hit: Option<PairHit>,
}

fn draw_client_dropdown(app: &mut App, frame: &mut Frame<'_>, window: Rect) {
    let current = app.pair.employee_draft.harness;
    let items: Vec<DropdownItem> = AgentPreset::ALL
        .into_iter()
        .map(|preset| DropdownItem {
            label: preset.client_label().to_owned(),
            subtitle: None,
            selected: preset == current,
            disabled: false,
            separator_before: false,
            badge: None,
            hit: Some(PairHit::PickClient(preset)),
        })
        .collect();
    draw_anchored_dropdown(app, frame, window, app.pair.dropdown_anchor, &items);
}

fn draw_model_dropdown(app: &mut App, frame: &mut Frame<'_>, window: Rect) {
    let options = app.pair.model_options(app.pair.employee_draft.harness);
    let current = app.pair.employee_draft.model.clone();
    let items: Vec<DropdownItem> = options
        .into_iter()
        .map(|(model_id, label)| DropdownItem {
            selected: current == model_id,
            label,
            subtitle: None,
            disabled: false,
            separator_before: false,
            badge: None,
            hit: Some(PairHit::PickModel(model_id)),
        })
        .collect();
    draw_anchored_dropdown(app, frame, window, app.pair.dropdown_anchor, &items);
}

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
            subtitle: None,
            selected: current == effort,
            disabled: false,
            separator_before: false,
            badge: None,
            hit: Some(PairHit::PickEffort(effort)),
        })
        .collect();
    draw_anchored_dropdown(app, frame, window, app.pair.dropdown_anchor, &items);
}

fn draw_service_tier_dropdown(app: &mut App, frame: &mut Frame<'_>, window: Rect) {
    let tiers = app.pair.service_tier_options_for(
        app.pair.employee_draft.harness,
        app.pair.employee_draft.model.as_deref(),
    );
    let current = app.pair.employee_draft.service_tier.clone();
    let mut items = Vec::with_capacity(tiers.len() + 1);
    items.push(DropdownItem {
        label: t!("pair-model-default").to_owned(),
        subtitle: None,
        selected: current.is_none(),
        disabled: false,
        separator_before: false,
        badge: None,
        hit: Some(PairHit::PickServiceTier(None)),
    });
    for tier in tiers {
        let selected = current
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case(&tier.id));
        items.push(DropdownItem {
            label: tier.name,
            subtitle: tier.description,
            selected,
            disabled: false,
            separator_before: false,
            badge: None,
            hit: Some(PairHit::PickServiceTier(Some(tier.id))),
        });
    }
    draw_anchored_dropdown(app, frame, window, app.pair.dropdown_anchor, &items);
}

fn draw_agent_slot_dropdown(app: &mut App, frame: &mut Frame<'_>, window: Rect, peer: PairPeer) {
    let roster = app.pair.roster.clone();
    let task_id = app.pair.active_tab_id;
    let (current_id, other_id) = match app.pair.active_tab() {
        Some(tab) => match peer {
            PairPeer::AgentA => (
                tab.form.selected_employee_a.clone(),
                tab.form.selected_employee_b.clone(),
            ),
            PairPeer::AgentB => (
                tab.form.selected_employee_b.clone(),
                tab.form.selected_employee_a.clone(),
            ),
        },
        None => (String::new(), String::new()),
    };

    let mut items: Vec<DropdownItem> = roster
        .iter()
        .map(|emp| {
            let is_current = emp.id == current_id;
            let is_other = emp.id == other_id && roster.len() >= 2;
            let summary = app.pair.agent_summary(emp);
            let sub = if is_other {
                format!("{} · {}", t!("pair-emp-other-selected"), summary)
            } else {
                summary
            };
            DropdownItem {
                label: emp.display_name().to_owned(),
                subtitle: Some(sub),
                selected: is_current,
                disabled: is_other,
                separator_before: false,
                badge: Some((emp.badge_index, emp.initial())),
                hit: (!is_other).then(|| PairHit::AssignEmployee {
                    peer,
                    id: emp.id.clone(),
                }),
            }
        })
        .collect();

    items.push(DropdownItem {
        label: format!("+ {}", t!("pair-title-recruit")),
        subtitle: None,
        selected: false,
        disabled: false,
        separator_before: !items.is_empty(),
        badge: None,
        hit: Some(PairHit::OpenNewAgentInSettings(Some((task_id, peer)))),
    });

    draw_anchored_dropdown(app, frame, window, app.pair.dropdown_anchor, &items);
}

fn draw_base_branch_dropdown(app: &mut App, frame: &mut Frame<'_>, window: Rect) {
    let discovered = app.pair_base_branch_options();
    let current = app.pair.active_tab().and_then(|t| t.form.base_ref.clone());

    let mut items = Vec::with_capacity(discovered.options.len().max(1));
    let mut seen_local = false;
    let mut remote_separator_added = false;

    for opt in discovered.options {
        let separator_before = opt.remote && seen_local && !remote_separator_added;
        if opt.remote {
            remote_separator_added = true;
        } else {
            seen_local = true;
        }
        let label = if opt.is_head {
            format!("{} ({})", opt.name, t!("pair-base-current"))
        } else {
            opt.name.clone()
        };
        let selected = if opt.is_head {
            current.is_none() || current.as_deref() == Some(opt.name.as_str())
        } else {
            current.as_deref() == Some(opt.name.as_str())
        };
        let hit = if opt.is_head {
            Some(PairHit::SelectBaseBranch(None))
        } else {
            Some(PairHit::SelectBaseBranch(Some(opt.name)))
        };
        items.push(DropdownItem {
            label,
            subtitle: None,
            selected,
            disabled: false,
            separator_before,
            badge: None,
            hit,
        });
    }

    if items.is_empty() {
        let empty_label = if app.pair.base_branches_loading {
            t!("pair-usage-loading").to_owned()
        } else {
            t!("pair-base-empty").to_owned()
        };
        items.push(DropdownItem {
            label: empty_label,
            subtitle: None,
            selected: false,
            disabled: true,
            separator_before: false,
            badge: None,
            hit: None,
        });
    }

    draw_anchored_dropdown(app, frame, window, app.pair.dropdown_anchor, &items);
}

fn draw_recipient_dropdown(app: &mut App, frame: &mut Frame<'_>, window: Rect) {
    let current = app
        .pair
        .active_tab()
        .map_or(TargetPeer::Both, |t| t.composer_target);
    let items: Vec<DropdownItem> = [TargetPeer::Both, TargetPeer::AgentA, TargetPeer::AgentB]
        .into_iter()
        .map(|target| DropdownItem {
            label: recipient_display_label(app, target),
            subtitle: None,
            selected: target == current,
            disabled: false,
            separator_before: false,
            badge: None,
            hit: Some(PairHit::SetTarget(target)),
        })
        .collect();
    draw_anchored_dropdown(app, frame, window, app.pair.dropdown_anchor, &items);
}

/// Winc 原生风格锚定下拉选择浮层（`popup_bg` + `popup_border` + 阴影卡片，右缘对齐，空间不足自动上翻，支持滚轮与键盘高亮）。
fn draw_anchored_dropdown(
    app: &mut App,
    frame: &mut Frame<'_>,
    window: Rect,
    anchor: Rect,
    items: &[DropdownItem],
) {
    const PAD: f32 = 5.0;
    const ROW_GAP: f32 = 2.0;
    const MAX_H: f32 = 300.0;

    let has_subtitles = items.iter().any(|it| it.subtitle.is_some());
    let max_label_w = items
        .iter()
        .map(|item| {
            let lw = frame.measure(Font::ui(app.fonts.ui), &item.label);
            let sw = item
                .subtitle
                .as_deref()
                .map_or(0.0, |s| frame.measure(Font::ui(app.fonts.ui_small), s));
            let badge_w = if item.badge.is_some() { 28.0 } else { 0.0 };
            lw.max(sw) + badge_w
        })
        .fold(0.0_f32, f32::max);

    let min_w = if has_subtitles { 250.0 } else { 196.0 };
    let menu_w = (max_label_w + 56.0)
        .clamp(min_w, 340.0)
        .min((window.w - 24.0).max(160.0));

    let row_height = |item: &DropdownItem| {
        if item.subtitle.is_some() { 42.0 } else { 30.0 }
    };
    let mut content_h = 0.0_f32;
    for (idx, item) in items.iter().enumerate() {
        if item.separator_before {
            content_h += 7.0;
        } else if idx > 0 {
            content_h += ROW_GAP;
        }
        content_h += row_height(item);
    }
    if content_h <= 0.0 {
        content_h = 30.0;
    }

    let menu_h = (content_h + PAD * 2.0)
        .min(MAX_H)
        .min((window.h - 24.0).max(60.0));

    let (x, y) = if anchor.w > 0.0 && anchor.h > 0.0 {
        let x = (anchor.right() - menu_w).clamp(
            window.x + 12.0,
            (window.right() - 12.0 - menu_w).max(window.x + 12.0),
        );
        let below_y = anchor.bottom() + 3.0;
        let room_below = window.bottom() - 12.0 - below_y;
        let room_above = anchor.y - 3.0 - (window.y + 12.0);
        let y = if room_below >= menu_h || room_below >= room_above {
            below_y.min((window.bottom() - 12.0 - menu_h).max(window.y + 12.0))
        } else {
            (anchor.y - 3.0 - menu_h).max(window.y + 12.0)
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
    record_hit(app, HitLayer::Dropdown, card, PairHit::ModalSurface);

    let viewport = card.inset(PAD, PAD);
    app.pair.modal_viewport = viewport;
    app.pair.modal_content_h = content_h;

    let max_scroll = (content_h - viewport.h).max(0.0);
    if app.pair.modal_scroll > max_scroll {
        app.pair.modal_scroll = max_scroll;
    }

    let mut content_y = 0.0_f32;
    let mut row_y = viewport.y - app.pair.modal_scroll;
    let (mx, my) = app.pair_mouse_position();
    let key_idx = app.pair.dropdown_index;
    let mut selectable_i = 0usize;

    for (idx, item) in items.iter().enumerate() {
        if item.separator_before {
            let sy = row_y + 3.0;
            frame.rect_clipped(
                Rect::new(viewport.x + 6.0, sy, (viewport.w - 12.0).max(0.0), 1.0),
                0.0,
                app.palette.separator,
                viewport,
            );
            content_y += 7.0;
            row_y += 7.0;
        } else if idx > 0 {
            content_y += ROW_GAP;
            row_y += ROW_GAP;
        }

        let rh = row_height(item);
        let row = Rect::new(viewport.x, row_y, viewport.w, rh);
        let is_key_focused = item.hit.is_some() && key_idx == Some(selectable_i);
        if let Some(hit) = &item.hit {
            app.pair
                .dropdown_items
                .push((content_y, content_y + rh, hit.clone()));
            selectable_i += 1;
        }

        if row.bottom() >= viewport.y && row.y <= viewport.bottom() {
            let hovered = !item.disabled && row.contains(mx, my);
            if is_key_focused || hovered {
                frame.rect_clipped(row, RADIUS_ROW, app.palette.hover, viewport);
            } else if item.selected {
                frame.rect_clipped(row, RADIUS_ROW, app.palette.selected_inactive, viewport);
            }

            let mut tx = row.x + 10.0;
            if let Some((badge_idx, initial)) = &item.badge {
                let badge = Rect::new(
                    row.x + 8.0,
                    (row.y + (row.h - 20.0) / 2.0).round(),
                    20.0,
                    20.0,
                );
                draw_employee_badge(app, frame, badge, *badge_idx, initial, viewport);
                tx = badge.right() + 8.0;
            }
            let avail = (row.right() - 32.0 - tx).max(32.0);
            let text_col = if item.disabled {
                app.palette.text_dim
            } else {
                app.palette.text
            };

            if let Some(sub) = &item.subtitle {
                let l1 = ellipsize(frame, &item.label, app.fonts.ui, avail);
                let l2 = ellipsize(frame, sub, app.fonts.ui_small, avail);
                ui_text(
                    frame,
                    app,
                    tx,
                    Rect::new(tx, row.y + 4.0, avail, 17.0),
                    &l1,
                    text_col,
                    viewport,
                );
                ui_text_small(
                    frame,
                    app,
                    tx,
                    Rect::new(tx, row.y + 22.0, avail, 15.0),
                    &l2,
                    app.palette.text_muted,
                    viewport,
                );
            } else {
                let shown = ellipsize(frame, &item.label, app.fonts.ui, avail);
                ui_text(frame, app, tx, row, &shown, text_col, viewport);
            }

            if item.selected {
                icons::check(
                    frame,
                    (row.right() - 14.0, row.y + row.h / 2.0),
                    10.0,
                    app.palette.accent,
                    viewport,
                );
            }
            if let Some(hit) = &item.hit {
                record_hit(
                    app,
                    HitLayer::Dropdown,
                    row.intersect(viewport),
                    hit.clone(),
                );
            }
        }
        content_y += rh;
        row_y += rh;
    }
}

/// 居中模态对话框外壳：返回 `(card, content_rect)`，绘制标题与关闭按钮。
fn draw_dialog_shell(
    app: &mut App,
    frame: &mut Frame<'_>,
    window: Rect,
    max_w: f32,
    max_h: f32,
    title: &str,
) -> (Rect, Rect) {
    let w = max_w.min((window.w - 32.0).max(280.0));
    let h = max_h.min((window.h - 48.0).max(180.0));
    let card = Rect::new(
        window.x + ((window.w - w) / 2.0).round(),
        window.y + ((window.h - h) / 2.0).round(),
        w,
        h,
    );
    let border_col = app.palette.popup_border;
    let bg_col = app.palette.editor_bg;
    let text_col = app.palette.text;
    let muted_col = app.palette.text_muted;
    let hover_col = app.palette.hover;
    frame.rect_clipped(card, RADIUS_GROUP, border_col, window);
    frame.rect_clipped(
        card.inset(1.0, 1.0),
        (RADIUS_GROUP - 1.0).max(0.0),
        bg_col,
        window,
    );
    record_hit(app, HitLayer::Dropdown, card, PairHit::ModalSurface);

    let title_row = Rect::new(card.x + 20.0, card.y + 12.0, card.w - 68.0, 28.0);
    let shown = ellipsize(frame, title, app.fonts.ui + 2.0, title_row.w);
    text_label(
        frame,
        app,
        app.fonts.ui + 2.0,
        (title_row.x, title_row),
        &shown,
        text_col,
        card,
    );

    let close_rect = Rect::new(card.right() - 44.0, card.y + 12.0, 28.0, 28.0);
    let (mx, my) = app.pair_mouse_position();
    if close_rect.contains(mx, my) {
        frame.rect_clipped(close_rect, RADIUS_ROW, hover_col, card);
    }
    icons::close(frame, center(close_rect), 7.5, muted_col, card);
    record_hit(app, HitLayer::Dropdown, close_rect, PairHit::CloseModal);

    let content = Rect::new(
        card.x + 20.0,
        card.y + 50.0,
        (card.w - 40.0).max(40.0),
        (card.h - 68.0).max(40.0),
    );
    (card, content)
}

/// `560px`「添加需求文件」弹窗。
fn draw_file_picker(app: &mut App, frame: &mut Frame<'_>, window: Rect) {
    let (_card, content) =
        draw_dialog_shell(app, frame, window, 560.0, 460.0, t!("pair-dialog-add-file"));

    let active_tab_kind = app
        .pair
        .active_tab()
        .map_or(FilePickerTab::OpenTabs, |t| t.form.file_picker_tab);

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
        let active = active_tab_kind == tab;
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
        record_hit(
            app,
            HitLayer::Dropdown,
            r.intersect(content),
            PairHit::SetFilePickerTab(tab),
        );
    }

    let mut y = seg_rect.bottom() + 12.0;

    if active_tab_kind == FilePickerTab::LocalFile {
        let browse_row = Rect::new(content.x, y, content.w, 40.0);
        frame.rect_clipped(
            browse_row,
            RADIUS_TAB,
            if browse_row.contains(mx, my) {
                app.palette.hover
            } else {
                app.palette.group_bg
            },
            content,
        );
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
        record_hit(
            app,
            HitLayer::Dropdown,
            browse_row.intersect(content),
            PairHit::BrowseLocalFile,
        );
        app.pair.modal_viewport = Rect::default();
        app.pair.modal_content_h = 0.0;
        return;
    }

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
        HitLayer::Dropdown,
    );
    y = filter_rect.bottom() + 8.0;

    let list_view = Rect::new(content.x, y, content.w, (content.bottom() - y).max(20.0));
    app.pair.modal_viewport = list_view;

    let query = app
        .pair
        .active_tab()
        .map(|t| t.form.file_filter.text().trim().to_ascii_lowercase())
        .unwrap_or_default();
    let repo_root = app
        .git
        .root
        .clone()
        .or_else(|| app.editor.root().map(std::path::Path::to_path_buf));

    let candidates: Vec<(std::path::PathBuf, String)> = match active_tab_kind {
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
                    .unwrap_or_else(|| path.display().to_string());
                Some((path, display))
            })
            .collect(),
        FilePickerTab::ProjectFiles => app.pair.project_files.clone(),
        FilePickerTab::LocalFile => Vec::new(),
    };

    let filtered: Vec<(std::path::PathBuf, String)> = candidates
        .into_iter()
        .filter(|(_, rel)| query.is_empty() || rel.to_ascii_lowercase().contains(&query))
        .collect();

    if filtered.is_empty() {
        ui_text_small(
            frame,
            app,
            list_view.x + 8.0,
            Rect::new(
                list_view.x + 8.0,
                list_view.y + 8.0,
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

    let attached: Vec<std::path::PathBuf> = app
        .pair
        .active_tab()
        .map(|t| {
            t.form
                .attached_files
                .iter()
                .map(|f| f.path.clone())
                .collect()
        })
        .unwrap_or_default();

    let start_y = list_view.y - app.pair.modal_scroll;
    let mut ry = start_y;
    for (path, rel) in filtered {
        let row = Rect::new(list_view.x, ry, list_view.w, 32.0);
        let is_attached = attached.contains(&path);
        if row.bottom() >= list_view.y && row.y <= list_view.bottom() {
            if is_attached {
                frame.rect_clipped(row, RADIUS_ROW, app.palette.selected_inactive, list_view);
            } else if row.contains(mx, my) {
                frame.rect_clipped(row, RADIUS_ROW, app.palette.hover, list_view);
            }
            let shown = ellipsize(frame, &rel, app.fonts.ui_small, (row.w - 36.0).max(40.0));
            ui_text_small(
                frame,
                app,
                row.x + 10.0,
                row,
                &shown,
                app.palette.text,
                list_view,
            );
            if is_attached {
                icons::check(
                    frame,
                    (row.right() - 14.0, row.y + row.h / 2.0),
                    9.0,
                    app.palette.accent,
                    list_view,
                );
            }
            record_hit(
                app,
                HitLayer::Dropdown,
                row.intersect(list_view),
                PairHit::AttachFilePath(path),
            );
        }
        ry += 34.0;
    }
    app.pair.modal_content_h = (ry - start_y + 8.0).max(0.0);
}

/// `560px`「添加 GitHub Issue」弹窗。
fn draw_issue_picker(app: &mut App, frame: &mut Frame<'_>, window: Rect) {
    let (_card, content) = draw_dialog_shell(
        app,
        frame,
        window,
        560.0,
        460.0,
        t!("pair-dialog-add-issue"),
    );

    let fetch_label = t!("pair-btn-fetch-issue");
    let fw = (frame.measure(Font::ui(app.fonts.ui_small), fetch_label) + 22.0).max(66.0);
    let input_rect = Rect::new(
        content.x,
        content.y,
        (content.w - fw - 8.0).max(100.0),
        30.0,
    );
    let base = app.palette.group_bg;
    draw_pair_input(
        app,
        frame,
        input_rect,
        base,
        PairFieldId::IssueQuery,
        t!("pair-issue-query-placeholder"),
        false,
        content,
        HitLayer::Dropdown,
    );
    let loading = app.pair.active_tab().is_some_and(|t| t.form.issue_loading);
    draw_pair_button(
        app,
        frame,
        Rect::new(input_rect.right() + 8.0, content.y, fw, 30.0),
        fetch_label,
        true,
        loading,
        content,
        HitLayer::Dropdown,
        PairHit::FetchIssueFromInput,
    );

    let mut y = input_rect.bottom() + 8.0;
    if let Some(err) = app
        .pair
        .active_tab()
        .and_then(|t| t.form.issue_error.clone())
    {
        let shown = ellipsize(frame, &err, app.fonts.ui_small, content.w);
        ui_text_small(
            frame,
            app,
            content.x,
            Rect::new(content.x, y, content.w, 18.0),
            &shown,
            app.palette.warning,
            content,
        );
        y += 22.0;
    }

    let list_view = Rect::new(content.x, y, content.w, (content.bottom() - y).max(20.0));
    app.pair.modal_viewport = list_view;

    let issues = app
        .pair
        .active_tab()
        .map(|t| t.form.issues_list.clone())
        .unwrap_or_default();
    let issues_loading = app.pair.active_tab().is_some_and(|t| t.form.issues_loading);
    let (mx, my) = app.pair_mouse_position();

    if issues_loading && issues.is_empty() {
        ui_text_small(
            frame,
            app,
            list_view.x + 8.0,
            Rect::new(
                list_view.x + 8.0,
                list_view.y + 8.0,
                list_view.w - 16.0,
                20.0,
            ),
            t!("pair-usage-loading"),
            app.palette.text_muted,
            list_view,
        );
        app.pair.modal_content_h = 0.0;
        return;
    }
    if issues.is_empty() {
        ui_text_small(
            frame,
            app,
            list_view.x + 8.0,
            Rect::new(
                list_view.x + 8.0,
                list_view.y + 8.0,
                list_view.w - 16.0,
                20.0,
            ),
            t!("pair-issues-empty"),
            app.palette.text_muted,
            list_view,
        );
        app.pair.modal_content_h = 0.0;
        return;
    }

    let start_y = list_view.y - app.pair.modal_scroll;
    let mut ry = start_y;
    for issue in issues {
        let row = Rect::new(list_view.x, ry, list_view.w, 34.0);
        if row.bottom() >= list_view.y && row.y <= list_view.bottom() {
            if row.contains(mx, my) {
                frame.rect_clipped(row, RADIUS_ROW, app.palette.hover, list_view);
            }
            let text = format!("#{}  {}", issue.number, issue.title);
            let shown = ellipsize(frame, &text, app.fonts.ui_small, (row.w - 16.0).max(40.0));
            ui_text_small(
                frame,
                app,
                row.x + 8.0,
                row,
                &shown,
                app.palette.text,
                list_view,
            );
            record_hit(
                app,
                HitLayer::Dropdown,
                row.intersect(list_view),
                PairHit::FetchIssueNumber(issue.number),
            );
        }
        ry += 36.0;
    }
    app.pair.modal_content_h = (ry - start_y + 8.0).max(0.0);
}

/// `560px` 只读预览单条需求来源。
fn draw_source_preview(app: &mut App, frame: &mut Frame<'_>, window: Rect, kind: SourceKind) {
    let (title, body_text) = match (app.pair.active_tab(), kind) {
        (Some(tab), SourceKind::Issue) => match &tab.form.selected_issue {
            Some(issue) => (
                format!("#{} · {}", issue.number, issue.title),
                issue.body.clone(),
            ),
            None => (t!("pair-tool-github-issue").to_owned(), String::new()),
        },
        (Some(tab), SourceKind::File(idx)) => match tab.form.attached_files.get(idx) {
            Some(file) => (file.rel_display.clone(), file.content.clone()),
            None => (t!("pair-tool-add-file").to_owned(), String::new()),
        },
        _ => (String::new(), String::new()),
    };
    draw_readonly_text_modal(app, frame, window, &title, &body_text);
}

/// `560px` 只读预览当前任务的完整需求原文。
fn draw_requirement_preview(app: &mut App, frame: &mut Frame<'_>, window: Rect) {
    let text = app
        .pair
        .active_tab()
        .and_then(|tab| {
            assemble_requirement_brief(
                tab.form.requirement.text(),
                &tab.form.attached_files,
                tab.form.selected_issue.as_ref(),
            )
        })
        .unwrap_or_default();
    draw_readonly_text_modal(app, frame, window, t!("pair-col-requirement"), &text);
}

fn draw_readonly_text_modal(
    app: &mut App,
    frame: &mut Frame<'_>,
    window: Rect,
    title: &str,
    body_text: &str,
) {
    let (_card, content) = draw_dialog_shell(app, frame, window, 560.0, 440.0, title);
    app.pair.modal_viewport = content;

    let start_y = content.y - app.pair.modal_scroll;
    let mut y = start_y;
    let line_h = 19.0;
    for line in body_text.lines() {
        let row = Rect::new(content.x, y, content.w, line_h);
        if row.bottom() >= content.y && row.y <= content.bottom() {
            mono_label(
                frame,
                app,
                app.fonts.ui_small,
                (row.x, row),
                line,
                app.palette.text,
                content,
            );
        }
        y += line_h;
    }
    app.pair.modal_content_h = (y - start_y + 12.0).max(0.0);
}

/// `460px`「同步状态」只读弹窗：展示 RGA CRDT 三副本（`dev-worktree` / `agent-a` / `agent-b`）自动收敛状态。
fn draw_sync_status_modal(app: &mut App, frame: &mut Frame<'_>, window: Rect) {
    let (card, content) = draw_dialog_shell(
        app,
        frame,
        window,
        460.0,
        252.0,
        t!("pair-sync-status-title"),
    );
    let (name_a, name_b) = app
        .pair
        .active_snapshot()
        .map(|s| (s.agent_a_name.clone(), s.agent_b_name.clone()))
        .unwrap_or_else(|| ("Agent A".to_owned(), "Agent B".to_owned()));

    let mut y = content.y;
    ui_text_small(
        frame,
        app,
        content.x,
        Rect::new(content.x, y, content.w, 20.0),
        t!("pair-sync-status-subtitle"),
        app.palette.text_muted,
        card,
    );
    y += 28.0;

    let group = Rect::new(content.x, y, content.w, 3.0 * 40.0);
    frame.rect_clipped(group, RADIUS_GROUP, app.palette.group_bg, card);

    let rows = [
        ("dev-worktree".to_owned(), t!("pair-sync-status-synced")),
        (format!("agent-a · {name_a}"), t!("pair-sync-status-synced")),
        (format!("agent-b · {name_b}"), t!("pair-sync-status-synced")),
    ];
    for (idx, (label, status)) in rows.iter().enumerate() {
        let row = Rect::new(group.x, group.y + idx as f32 * 40.0, group.w, 40.0);
        if idx > 0 {
            draw_inset_separator(&app.palette, frame, group, row.y, card);
        }
        let icon_c = (row.x + 18.0, row.y + row.h / 2.0);
        icons::check(frame, icon_c, 9.0, app.palette.git_added, card);
        let sw = frame.measure(Font::ui(app.fonts.ui_small), status);
        ui_text_small(
            frame,
            app,
            row.right() - 14.0 - sw,
            row,
            status,
            app.palette.git_added,
            card,
        );
        let avail = (row.w - 34.0 - sw - 24.0).max(40.0);
        let shown = ellipsize(frame, label, app.fonts.ui, avail);
        ui_text(
            frame,
            app,
            row.x + 32.0,
            row,
            &shown,
            app.palette.text,
            card,
        );
    }

    let close_lbl = t!("pair-btn-cancel");
    let bw = (frame.measure(Font::ui(app.fonts.ui_small), close_lbl) + 24.0).max(76.0);
    let close_btn = Rect::new(content.right() - bw, content.bottom() - 28.0, bw, 28.0);
    draw_pair_button(
        app,
        frame,
        close_btn,
        close_lbl,
        false,
        false,
        card,
        HitLayer::Dropdown,
        PairHit::CloseModal,
    );
}

/// `460px` 关闭运行中/待交付标签前的显式确认框（「停止并关闭结对？」）。
fn draw_confirm_close_tab_modal(
    app: &mut App,
    frame: &mut Frame<'_>,
    window: Rect,
    task_id: u64,
    branch: &str,
) {
    let (_card, content) = draw_dialog_shell(
        app,
        frame,
        window,
        460.0,
        164.0,
        t!("pair-dialog-close-title"),
    );
    let body = t!("pair-dialog-close-body", branch = branch);
    let shown = ellipsize(frame, &body, app.fonts.ui, content.w);
    ui_text(
        frame,
        app,
        content.x,
        Rect::new(content.x, content.y + 4.0, content.w, 24.0),
        &shown,
        app.palette.text_muted,
        content,
    );

    let confirm_label = t!("pair-btn-confirm-stop");
    let cancel_label = t!("pair-btn-cancel");
    let cw = (frame.measure(Font::ui(app.fonts.ui_small), confirm_label) + 24.0).max(96.0);
    let cancel_w = (frame.measure(Font::ui(app.fonts.ui_small), cancel_label) + 22.0).max(68.0);
    let btn_y = content.bottom() - 28.0;
    let confirm_rect = Rect::new(content.right() - cw, btn_y, cw, 28.0);
    let cancel_rect = Rect::new(confirm_rect.x - 8.0 - cancel_w, btn_y, cancel_w, 28.0);

    draw_pair_button(
        app,
        frame,
        cancel_rect,
        cancel_label,
        false,
        false,
        content,
        HitLayer::Dropdown,
        PairHit::CloseModal,
    );
    draw_pair_button(
        app,
        frame,
        confirm_rect,
        confirm_label,
        true,
        false,
        content,
        HitLayer::Dropdown,
        PairHit::ConfirmCloseTab(task_id),
    );
}
