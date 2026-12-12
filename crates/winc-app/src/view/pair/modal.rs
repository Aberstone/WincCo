//! 结对编程模态对话框绘制：
//! 1. 第一阶段「创建结对」居中模态框（由命令面板 `Action::CreatePair` 触发）；
//! 2. 第三阶段「完成开发 · 交付分支」验证预览模态框（收敛徽章、测试输出、改动文件列表、
//!    统一差异预览、可编辑提交信息、「继续开发」与「创建本地分支」）。

use cpui_render::{Color, Frame, Rect};
use winc_i18n::t;
use wincco_pair::{ChangedFileKind, PairPeer};

use super::{draw_pair_button, draw_pair_input, draw_pill_tag};
use crate::app::App;
use crate::app::pair::{PairBusy, PairFieldId, PairHit, PairModal};
use crate::icons;
use crate::layout::pair::{layout_create_pair_modal, layout_delivery_modal};
use crate::theme::{RADIUS_CARD, RADIUS_ROW};
use crate::view::{center, draw_card_frame, ellipsize, ui_text, ui_text_small};

/// 绘制当前打开的结对模态框（如有）。
pub(super) fn draw(app: &mut App, frame: &mut Frame<'_>) {
    let Some(modal) = app.pair.modal else {
        return;
    };
    match modal {
        PairModal::Create => draw_create_modal(app, frame),
        PairModal::Delivery => draw_delivery_modal(app, frame),
    }
}

/// 绘制第一阶段「创建结对」居中模态对话框。
fn draw_create_modal(app: &mut App, frame: &mut Frame<'_>) {
    let window = app.layout.window;
    let layout = layout_create_pair_modal(window);
    let p = &*app.palette;

    // 遮罩与卡片外框（复用 Winc 对话框圆角投影样式）。
    let covered = frame.covered(layout.card, RADIUS_CARD);
    frame.rect_except(window, 0.0, p.scrim, covered);
    draw_card_frame(frame, p, layout.card, RADIUS_CARD);
    frame.rect_clipped(layout.card, RADIUS_CARD, p.popup_bg, window);

    // 记录外层遮罩与卡片本身命中，防止点击穿透到编辑器。
    app.pair.push_hit(window, PairHit::ModalScrim);
    app.pair.push_hit(layout.card, PairHit::ModalSurface);

    let clip = layout.card;
    ui_text(
        frame,
        app,
        layout.title.x,
        layout.title,
        t!("pair-title-create"),
        p.text,
        clip,
    );
    icons::close(frame, center(layout.close), 9.0, p.text_muted, clip);
    app.pair.push_hit(layout.close, PairHit::CloseModal);

    let repo_text = match app.pair_repo_summary() {
        Some((repo, base)) => t!("pair-repo-info", repo = repo, base = base),
        None => t!("pair-no-folder").to_owned(),
    };
    let repo_shown = ellipsize(frame, &repo_text, app.fonts.ui_small, layout.repo_info.w);
    ui_text_small(
        frame,
        app,
        layout.repo_info.x,
        layout.repo_info,
        &repo_shown,
        p.text_muted,
        clip,
    );

    let popup_bg = p.popup_bg;

    // 需求输入框。
    let req_lbl = Rect::new(
        layout.requirement.x,
        layout.requirement.y - 18.0,
        layout.requirement.w,
        16.0,
    );
    ui_text_small(
        frame,
        app,
        req_lbl.x,
        req_lbl,
        t!("pair-field-requirement"),
        p.text_muted,
        clip,
    );
    draw_pair_input(
        app,
        frame,
        layout.requirement,
        popup_bg,
        PairFieldId::Requirement,
        t!("pair-field-requirement-placeholder"),
        false,
        clip,
    );

    // Agent A / B 选择按钮。
    let a_lbl = Rect::new(
        layout.agent_a.x,
        layout.agent_a.y - 18.0,
        layout.agent_a.w,
        16.0,
    );
    let b_lbl = Rect::new(
        layout.agent_b.x,
        layout.agent_b.y - 18.0,
        layout.agent_b.w,
        16.0,
    );
    ui_text_small(
        frame,
        app,
        a_lbl.x,
        a_lbl,
        t!("pair-field-agent-a"),
        app.palette.text_muted,
        clip,
    );
    ui_text_small(
        frame,
        app,
        b_lbl.x,
        b_lbl,
        t!("pair-field-agent-b"),
        app.palette.text_muted,
        clip,
    );
    let a_text = app.pair.form.agent_a.peer_badge_label(PairPeer::AgentA);
    let b_text = app.pair.form.agent_b.peer_badge_label(PairPeer::AgentB);
    draw_pair_button(
        app,
        frame,
        layout.agent_a,
        &a_text,
        false,
        false,
        clip,
        PairHit::ToggleAgentA,
    );
    draw_pair_button(
        app,
        frame,
        layout.agent_b,
        &b_text,
        false,
        false,
        clip,
        PairHit::ToggleAgentB,
    );

    // 目标分支名。
    let br_lbl = Rect::new(
        layout.target_branch.x,
        layout.target_branch.y - 18.0,
        layout.target_branch.w,
        16.0,
    );
    ui_text_small(
        frame,
        app,
        br_lbl.x,
        br_lbl,
        t!("pair-field-target-branch"),
        app.palette.text_muted,
        clip,
    );
    draw_pair_input(
        app,
        frame,
        layout.target_branch,
        popup_bg,
        PairFieldId::TargetBranch,
        t!("pair-field-target-branch-placeholder"),
        false,
        clip,
    );

    // 验证命令。
    let vf_lbl = Rect::new(
        layout.verify_command.x,
        layout.verify_command.y - 18.0,
        layout.verify_command.w,
        16.0,
    );
    ui_text_small(
        frame,
        app,
        vf_lbl.x,
        vf_lbl,
        t!("pair-field-verify-command"),
        app.palette.text_muted,
        clip,
    );
    draw_pair_input(
        app,
        frame,
        layout.verify_command,
        popup_bg,
        PairFieldId::VerifyCommand,
        t!("pair-field-verify-placeholder"),
        false,
        clip,
    );

    // 错误提示（若有）绘制在底部按钮左侧。
    if let Some(err) = app.pair.form.error.clone() {
        let err_rect = Rect::new(
            layout.requirement.x,
            layout.cancel.y,
            (layout.cancel.x - layout.requirement.x - 8.0).max(0.0),
            layout.cancel.h,
        );
        let shown = ellipsize(frame, &err, app.fonts.ui_small, err_rect.w);
        ui_text_small(
            frame,
            app,
            err_rect.x,
            err_rect,
            &shown,
            app.palette.error,
            clip,
        );
    }

    let creating = app.pair.busy == Some(PairBusy::Starting);
    draw_pair_button(
        app,
        frame,
        layout.cancel,
        t!("pair-btn-cancel"),
        false,
        creating,
        clip,
        PairHit::CloseModal,
    );
    draw_pair_button(
        app,
        frame,
        layout.submit,
        if creating {
            t!("pair-btn-creating")
        } else {
            t!("pair-btn-create")
        },
        true,
        creating || app.pair_repo_summary().is_none(),
        clip,
        PairHit::SubmitCreate,
    );
}

/// 绘制第三阶段「完成开发 · 交付分支」交付预览模态框。
fn draw_delivery_modal(app: &mut App, frame: &mut Frame<'_>) {
    let Some(preview) = app.pair.snapshot.as_ref().and_then(|s| s.preview.clone()) else {
        return;
    };

    let window = app.layout.window;
    let layout = layout_delivery_modal(window);
    let p = &*app.palette;

    let covered = frame.covered(layout.card, RADIUS_CARD);
    frame.rect_except(window, 0.0, p.scrim, covered);
    draw_card_frame(frame, p, layout.card, RADIUS_CARD);
    frame.rect_clipped(layout.card, RADIUS_CARD, p.popup_bg, window);

    app.pair.push_hit(window, PairHit::ModalScrim);
    app.pair.push_hit(layout.card, PairHit::ModalSurface);

    let clip = layout.card;
    ui_text(
        frame,
        app,
        layout.title.x,
        layout.title,
        t!("pair-delivery-title"),
        p.text,
        clip,
    );
    icons::close(frame, center(layout.close), 9.0, p.text_muted, clip);
    app.pair.push_hit(layout.close, PairHit::CloseModal);

    // 1. 收敛徽章 + 测试命令结果徽章 + 目标分支名。
    let mut sx = draw_pill_tag(
        app,
        frame,
        layout.status_row.x,
        layout.status_row.y + 2.0,
        20.0,
        t!("pair-delivery-converged"),
        p.git_added,
        Color::hex(0x1A1B1F),
        clip,
    ) + 8.0;

    let (test_label, test_bg, test_fg) = match &preview.test_result {
        Some(res) if res.timed_out => (
            t!("pair-delivery-test-timeout").to_owned(),
            p.warning,
            Color::hex(0x1A1B1F),
        ),
        Some(res) if res.passed => (
            t!(
                "pair-delivery-test-passed",
                code = res.exit_code.unwrap_or(0)
            ),
            p.git_added,
            Color::hex(0x1A1B1F),
        ),
        Some(res) => (
            t!(
                "pair-delivery-test-failed",
                code = res.exit_code.unwrap_or(-1)
            ),
            p.error,
            p.text_on_accent,
        ),
        None => (
            t!("pair-delivery-test-none").to_owned(),
            p.group_bg,
            p.text_muted,
        ),
    };
    sx = draw_pill_tag(
        app,
        frame,
        sx,
        layout.status_row.y + 2.0,
        20.0,
        &test_label,
        test_bg,
        test_fg,
        clip,
    ) + 8.0;

    let branch_text = ellipsize(
        frame,
        &preview.target_branch,
        app.fonts.ui_small,
        (layout.status_row.right() - sx).max(0.0),
    );
    ui_text_small(
        frame,
        app,
        sx,
        layout.status_row,
        &branch_text,
        p.accent,
        clip,
    );

    // 2. 验证命令输出滚动区。
    frame.rect_clipped(layout.test_output, RADIUS_ROW, p.group_bg, clip);
    app.pair.delivery_test_viewport = layout.test_output;
    let test_lines: Vec<String> = match &preview.test_result {
        Some(res) => {
            let mut lines = vec![format!("$ {}", res.command)];
            for line in res.stdout.lines().chain(res.stderr.lines()) {
                lines.push(line.to_owned());
            }
            lines
        }
        None => vec![t!("pair-delivery-test-none").to_owned()],
    };
    let line_h = 16.0;
    app.pair.delivery_test_content_h = test_lines.len() as f32 * line_h + 8.0;
    let max_test_scroll = (app.pair.delivery_test_content_h - layout.test_output.h).max(0.0);
    app.pair.delivery_test_scroll = app.pair.delivery_test_scroll.clamp(0.0, max_test_scroll);
    for (i, line) in test_lines.iter().enumerate() {
        let ly = layout.test_output.y + 4.0 + i as f32 * line_h - app.pair.delivery_test_scroll;
        let row = Rect::new(
            layout.test_output.x + 8.0,
            ly,
            (layout.test_output.w - 16.0).max(0.0),
            line_h,
        );
        if row.bottom() < layout.test_output.y || row.y > layout.test_output.bottom() {
            continue;
        }
        let shown = ellipsize(frame, line, app.fonts.ui_small, row.w);
        ui_text_small(
            frame,
            app,
            row.x,
            row,
            &shown,
            p.text_muted,
            layout.test_output,
        );
    }

    // 3. 左侧变更文件清单（点击可直达对应文件）。
    frame.rect_clipped(layout.files, RADIUS_ROW, p.group_bg, clip);
    let files_header = Rect::new(
        layout.files.x + 8.0,
        layout.files.y + 4.0,
        (layout.files.w - 16.0).max(0.0),
        18.0,
    );
    let count_label = t!(
        "pair-delivery-changed-files",
        count = preview.changed_files.len()
    );
    ui_text_small(
        frame,
        app,
        files_header.x,
        files_header,
        &count_label,
        p.text_muted,
        layout.files,
    );

    let (mx, my) = app.mouse_position();
    if preview.changed_files.is_empty() {
        let empty_row = Rect::new(
            layout.files.x + 8.0,
            files_header.bottom() + 6.0,
            files_header.w,
            18.0,
        );
        ui_text_small(
            frame,
            app,
            empty_row.x,
            empty_row,
            t!("pair-delivery-no-changes"),
            p.text_dim,
            layout.files,
        );
    } else {
        let mut fy = files_header.bottom() + 4.0;
        for file in &preview.changed_files {
            if fy + 20.0 > layout.files.bottom() {
                break;
            }
            let row = Rect::new(
                layout.files.x + 4.0,
                fy,
                (layout.files.w - 8.0).max(0.0),
                20.0,
            );
            if row.contains(mx, my) {
                frame.rect_clipped(row, RADIUS_ROW, app.palette.hover, layout.files);
            }
            let (badge, badge_color) = match file.kind {
                ChangedFileKind::Added => ("A", app.palette.git_added),
                ChangedFileKind::Modified => ("M", app.palette.git_modified),
                ChangedFileKind::Deleted => ("D", app.palette.git_deleted),
                ChangedFileKind::Renamed => ("R", app.palette.accent),
            };
            ui_text_small(
                frame,
                app,
                row.x + 4.0,
                row,
                badge,
                badge_color,
                layout.files,
            );
            let rel_str = file.path.display().to_string();
            let shown = ellipsize(frame, &rel_str, app.fonts.ui_small, (row.w - 22.0).max(0.0));
            ui_text_small(
                frame,
                app,
                row.x + 18.0,
                row,
                &shown,
                app.palette.text,
                layout.files,
            );
            app.pair.push_hit(
                row.intersect(layout.files),
                PairHit::DeliveryOpenFile(file.path.clone()),
            );
            fy += 21.0;
        }
    }

    // 4. 右侧统一差异预览滚动区。
    frame.rect_clipped(layout.diff, RADIUS_ROW, app.palette.group_bg, clip);
    app.pair.delivery_diff_viewport = layout.diff;
    let diff_header = Rect::new(
        layout.diff.x + 8.0,
        layout.diff.y + 4.0,
        (layout.diff.w - 16.0).max(0.0),
        18.0,
    );
    ui_text_small(
        frame,
        app,
        diff_header.x,
        diff_header,
        t!("pair-delivery-diff-title"),
        app.palette.text_muted,
        layout.diff,
    );

    let diff_clip = Rect::new(
        layout.diff.x,
        diff_header.bottom() + 2.0,
        layout.diff.w,
        (layout.diff.bottom() - diff_header.bottom() - 4.0).max(0.0),
    );
    let diff_lines: Vec<&str> = preview.unified_diff.lines().collect();
    app.pair.delivery_diff_content_h = diff_lines.len() as f32 * line_h + 8.0;
    let max_diff_scroll = (app.pair.delivery_diff_content_h - diff_clip.h).max(0.0);
    app.pair.delivery_diff_scroll = app.pair.delivery_diff_scroll.clamp(0.0, max_diff_scroll);
    for (i, line) in diff_lines.iter().enumerate() {
        let ly = diff_clip.y + i as f32 * line_h - app.pair.delivery_diff_scroll;
        let row = Rect::new(diff_clip.x + 8.0, ly, (diff_clip.w - 16.0).max(0.0), line_h);
        if row.bottom() < diff_clip.y || row.y > diff_clip.bottom() {
            continue;
        }
        let color = if line.starts_with('+') && !line.starts_with("+++") {
            app.palette.git_added
        } else if line.starts_with('-') && !line.starts_with("---") {
            app.palette.git_deleted
        } else if line.starts_with("@@") {
            app.palette.accent
        } else {
            app.palette.text_muted
        };
        let shown = ellipsize(frame, line, app.fonts.ui_small, row.w);
        ui_text_small(frame, app, row.x, row, &shown, color, diff_clip);
    }

    // 5. 可编辑提交信息输入框。
    let commit_lbl = Rect::new(
        layout.commit_message.x,
        layout.commit_message.y - 18.0,
        layout.commit_message.w,
        16.0,
    );
    ui_text_small(
        frame,
        app,
        commit_lbl.x,
        commit_lbl,
        t!("pair-delivery-commit-label"),
        app.palette.text_muted,
        clip,
    );
    let popup_bg = app.palette.popup_bg;
    draw_pair_input(
        app,
        frame,
        layout.commit_message,
        popup_bg,
        PairFieldId::CommitMessage,
        t!("pair-delivery-commit-placeholder"),
        false,
        clip,
    );

    // 6. 交付错误提示 + 底部「继续开发」「创建本地分支」按钮。
    if let Some(err) = app.pair.delivery_error.clone() {
        let err_rect = Rect::new(
            layout.commit_message.x,
            layout.resume.y,
            (layout.resume.x - layout.commit_message.x - 8.0).max(0.0),
            layout.resume.h,
        );
        let shown = ellipsize(frame, &err, app.fonts.ui_small, err_rect.w);
        ui_text_small(
            frame,
            app,
            err_rect.x,
            err_rect,
            &shown,
            app.palette.error,
            clip,
        );
    }

    let delivering = app.pair.busy == Some(PairBusy::Delivering);
    draw_pair_button(
        app,
        frame,
        layout.resume,
        t!("pair-delivery-btn-resume"),
        false,
        delivering,
        clip,
        PairHit::DeliveryResume,
    );
    draw_pair_button(
        app,
        frame,
        layout.deliver,
        if delivering {
            t!("pair-delivery-btn-delivering")
        } else {
            t!("pair-delivery-btn-deliver")
        },
        true,
        delivering || preview.changed_files.is_empty(),
        clip,
        PairHit::DeliveryCommit,
    );
}
