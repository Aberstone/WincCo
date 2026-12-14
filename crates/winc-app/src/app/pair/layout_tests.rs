//! 顶栏伙伴在场胶囊原生布局、单/分栏窗格与 CJK 标签宽度回归测试。

use std::path::PathBuf;

use cpui_render::{Font, Rect};
use wincco_pair::{DualTrackState, PairPeer, PairSessionState, PeerPresence};
use winit::event::MouseButton;
use winit::window::CursorIcon;

use super::{AgentPreset, PairHover, PairSnapshot, PairUiMessage};
use crate::app::input::mouse::Target;
use crate::app::{App, Hover};
use crate::layout::Layout;
use crate::layout::pair::{PAIR_PILL_EXTRA_W, PAIR_PILL_GAP};
use crate::theme::{BUTTON, STATUS_HEIGHT, TAB_GAP};

fn active_cjk_snapshot() -> PairSnapshot {
    PairSnapshot {
        dev_worktree: PathBuf::from("/tmp/winc-pair-layout-test"),
        base_oid: "bb2027e40".to_owned(),
        target_branch: "feat/pair-layout".to_owned(),
        agent_a_name: "凌风".to_owned(),
        agent_a_badge: 0,
        agent_a_preset: AgentPreset::Codex,
        agent_b_name: "织雾".to_owned(),
        agent_b_badge: 2,
        agent_b_preset: AgentPreset::Agy,
        state: PairSessionState::Active,
        dual_track: DualTrackState::default(),
        presences: [
            PeerPresence::idle(PairPeer::AgentA, "凌风"),
            PeerPresence::idle(PairPeer::AgentB, "织雾"),
        ],
        timeline: Vec::new(),
        preview: None,
    }
}

fn prepare_app_layout(app: &mut App, width: f32, height: f32) {
    app.layout = Layout::compute(
        width,
        height,
        240.0,
        1.0,
        (0.0, 0.0),
        40.0,
        STATUS_HEIGHT,
        app.left_controls_end(),
    );
    app.place_pair_panel();
    app.place_window_controls();
}

#[test]
fn top_bar_pair_pills_layout_aligns_with_run_file_and_tabs_open_or_closed_panel() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    let tab_id = app.pair_new_tab();
    app.pair_apply_ui_message(PairUiMessage::Started {
        task_id: tab_id,
        snapshot: Box::new(active_cjk_snapshot()),
    });

    let font = Font::ui(app.fonts.ui_small);
    let expected_w_a = (app.frame.fonts.measure(font, "凌风") + PAIR_PILL_EXTRA_W).ceil();
    let expected_w_b = (app.frame.fonts.measure(font, "织雾") + PAIR_PILL_EXTRA_W).ceil();
    assert_eq!(app.pair_pill_width("凌风"), expected_w_a);
    assert_eq!(app.pair_pill_width("织雾"), expected_w_b);

    for panel_open in [false, true] {
        app.pair.panel_open = panel_open;
        app.pair.panel_motion = None;
        prepare_app_layout(&mut app, 1440.0, 900.0);

        // 模拟存在 `run_file` 按钮（紧邻标签栏右端），验证伙伴胶囊与 `run_file` 之间仅隔精确 `TAB_GAP`，无死区空隙。
        let tabs_right_before_run = app.layout.tabs.right();
        let run_rect = Rect::new(
            tabs_right_before_run - BUTTON,
            app.layout.tabs.y + (app.layout.tabs.h - BUTTON) / 2.0,
            BUTTON,
            BUTTON,
        );
        app.layout.run_file = run_rect;
        app.layout.tabs.w -= BUTTON + TAB_GAP;

        app.place_pair_pills();

        let pills = app
            .layout
            .pair
            .pills
            .expect("活跃结对会话应在前台窗格排布伙伴胶囊");
        let [pill_a, pill_b] = pills.pills;
        assert_eq!(pill_a.peer, PairPeer::AgentA);
        assert_eq!(pill_b.peer, PairPeer::AgentB);
        assert_eq!(pill_a.rect.w, expected_w_a);
        assert_eq!(pill_b.rect.w, expected_w_b);

        // 胶囊 B 右边缘紧贴 `run_file` 左侧精确 `TAB_GAP` 处，无死区空隙。
        assert!(
            (pill_b.rect.right() - (run_rect.x - TAB_GAP)).abs() < 0.01,
            "panel_open={panel_open}: pill_b.right()={} 应等于 run_file.x - TAB_GAP={}",
            pill_b.rect.right(),
            run_rect.x - TAB_GAP
        );
        // 两枚胶囊之间精确隔开 `PAIR_PILL_GAP`。
        assert!((pill_a.rect.right() + PAIR_PILL_GAP - pill_b.rect.x).abs() < 0.01);
        // `layout.tabs` 右边缘在胶囊 A 左侧精确 `TAB_GAP` 处，绝不与标签、`+`、`⌄` 重叠。
        assert!(
            (app.layout.tabs.right() - (pill_a.rect.x - TAB_GAP)).abs() < 0.01,
            "panel_open={panel_open}: tabs.right()={} 应等于 pill_a.x - TAB_GAP={}",
            app.layout.tabs.right(),
            pill_a.rect.x - TAB_GAP
        );

        // 两枚胶囊都已登记在 `tab_bar_controls()` 中，且命中时排除标题栏拖动。
        let controls = app.tab_bar_controls();
        assert!(controls.contains(&pill_a.rect));
        assert!(controls.contains(&pill_b.rect));
        assert!(!app.over_title_bar(pill_a.rect.x + 8.0, pill_a.rect.y + 8.0));
        assert!(!app.over_title_bar(pill_b.rect.x + 8.0, pill_b.rect.y + 8.0));
    }
}

#[test]
fn top_bar_pair_pills_only_place_on_focused_front_pane_and_degrade_when_narrow() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    let tab_id = app.pair_new_tab();
    app.pair_apply_ui_message(PairUiMessage::Started {
        task_id: tab_id,
        snapshot: Box::new(active_cjk_snapshot()),
    });

    // 1. 分栏后台窗格（`panes.front != editor.panes.focused`）不得排布胶囊或缩减标签栏宽度。
    app.run_action(crate::keymap::Action::NewFile);
    let focused_pane = app.editor.panes.focused;
    let second_pane = app
        .editor
        .split(winc_editor::panes::Axis::Row)
        .expect("split pane");
    assert_ne!(focused_pane, second_pane);

    prepare_app_layout(&mut app, 1440.0, 900.0);
    let tabs_w_before = app.layout.tabs.w;
    app.panes.front = Some(focused_pane);
    app.editor.panes.focused = second_pane;
    app.place_pair_pills();
    assert_eq!(app.layout.pair.pills, None);
    assert_eq!(app.layout.tabs.w, tabs_w_before);

    // 2. `drawing_background = true` 期间同样不得排布胶囊。
    app.editor.panes.focused = focused_pane;
    app.panes.drawing_background = true;
    app.place_pair_pills();
    assert_eq!(app.layout.pair.pills, None);
    assert_eq!(app.layout.tabs.w, tabs_w_before);
    app.panes.drawing_background = false;

    // 3. 回到前台聚焦窗格后正常排布。
    app.place_pair_pills();
    assert!(app.layout.pair.pills.is_some());
    assert!(app.layout.tabs.w < tabs_w_before);

    // 4. 极窄窗格下优雅降级为 `None`，确保剩余 `tabs.w` 不低于 `2 * BUTTON + 2 * TAB_GAP`（64px）与 `BUTTON * 3.0`。
    prepare_app_layout(&mut app, 1440.0, 900.0);
    let total_w = app.pair_pill_width("凌风") + PAIR_PILL_GAP + app.pair_pill_width("织雾");
    let min_overflow_w = 2.0 * BUTTON + 2.0 * TAB_GAP;
    assert!(BUTTON * 3.0 >= min_overflow_w);

    // 刚好不足以在扣减胶囊后保留 `BUTTON * 3.0`（及 `64px` 溢出双按钮宽度）时必须隐藏胶囊。
    let too_narrow_w = total_w + TAB_GAP + min_overflow_w - 1.0;
    app.layout.tabs.w = too_narrow_w;
    app.place_pair_pills();
    assert_eq!(app.layout.pair.pills, None);
    assert_eq!(app.layout.tabs.w, too_narrow_w);

    // 达到 `total_w + TAB_GAP + BUTTON * 3.0` 后正常放置，且剩余 `tabs.w >= 2 * BUTTON + 2 * TAB_GAP`。
    let sufficient_w = total_w + TAB_GAP + BUTTON * 3.0;
    app.layout.tabs.w = sufficient_w;
    app.place_pair_pills();
    assert!(app.layout.pair.pills.is_some());
    assert!(app.layout.tabs.w >= min_overflow_w);
}

#[test]
fn top_bar_pair_pills_anchor_and_click_on_focused_lower_column_split_pane() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    let tab_id = app.pair_new_tab();
    app.pair_apply_ui_message(PairUiMessage::Started {
        task_id: tab_id,
        snapshot: Box::new(active_cjk_snapshot()),
    });

    app.run_action(crate::keymap::Action::NewFile);
    let _lower_pane = app
        .editor
        .split(winc_editor::panes::Axis::Column)
        .expect("split column pane");

    // 模拟上下分栏且焦点位于下方窗格：`top_bar` 留在窗口顶部，`tabs`、`editor` 与 `text` 位于下方窗格。
    prepare_app_layout(&mut app, 1440.0, 900.0);
    let lower_tabs = Rect::new(254.0, 450.0, 900.0, 40.0);
    let lower_editor = Rect::new(246.0, 490.0, 916.0, 380.0);
    app.layout.tabs = lower_tabs;
    app.layout.editor = lower_editor;
    app.layout.text = Rect::new(
        lower_editor.x + 40.0,
        lower_editor.y,
        lower_editor.w - 40.0,
        lower_editor.h,
    );

    app.place_pair_pills();
    let pills = app
        .layout
        .pair
        .pills
        .expect("上下分栏的下方聚焦窗格应在其自身标签栏放置伙伴胶囊");
    let [pill_a, pill_b] = pills.pills;
    let expected_y =
        lower_tabs.y + ((lower_tabs.h - crate::layout::pair::PAIR_PILL_H) / 2.0).round();

    assert_eq!(pill_a.rect.y, expected_y);
    assert_eq!(pill_b.rect.y, expected_y);
    assert!(
        pill_a.rect.y >= crate::theme::TOP_BAR_END,
        "下方窗格的胶囊必须绘制在下方窗格标签栏（y={}），不得错位到窗口顶栏",
        pill_a.rect.y
    );
    assert!((pill_b.rect.right() - lower_tabs.right()).abs() < 0.01);
    assert!((app.layout.tabs.right() - (pill_a.rect.x - TAB_GAP)).abs() < 0.01);
    assert_eq!(
        pills.clip,
        Rect::new(lower_editor.x, lower_tabs.y, lower_editor.w, lower_tabs.h)
    );
    assert_eq!(pill_a.rect.intersect(pills.clip), pill_a.rect);
    assert_eq!(pill_b.rect.intersect(pills.clip), pill_b.rect);

    // 模拟当前帧绘制登记 `top_bar_pills` 后，走原生 `target_at`/`hover_at`/`on_mouse_move`/`on_mouse_down`
    // 路径命中下方聚焦窗格中的胶囊并切换跟随目标。
    app.pair.top_bar_pills = pills
        .pills
        .into_iter()
        .map(|pill| (pill.rect.intersect(pills.clip), pill.peer))
        .collect();
    let click_x = pill_a.rect.x + 8.0;
    let click_y = pill_a.rect.y + 8.0;
    assert!(matches!(
        app.target_at(click_x, click_y),
        Target::Pair(PairHover::Pill(PairPeer::AgentA))
    ));
    assert_eq!(
        app.hover_at(click_x, click_y),
        Hover::Pair(PairHover::Pill(PairPeer::AgentA))
    );
    app.on_mouse_move(click_x, click_y);
    assert_eq!(
        app.pointer.hover,
        Hover::Pair(PairHover::Pill(PairPeer::AgentA))
    );
    assert_eq!(app.pointer.cursor_icon, CursorIcon::Pointer);

    app.on_mouse_down(MouseButton::Left);
    assert_eq!(app.pair.follow.following(), Some(PairPeer::AgentA));
    // 再次点击同一枚胶囊取消跟随。
    app.on_mouse_down(MouseButton::Left);
    assert_eq!(app.pair.follow.following(), None);

    // 点击第二枚胶囊切换到 AgentB。
    let click_bx = pill_b.rect.x + 8.0;
    let click_by = pill_b.rect.y + 8.0;
    assert!(matches!(
        app.target_at(click_bx, click_by),
        Target::Pair(PairHover::Pill(PairPeer::AgentB))
    ));
    app.on_mouse_move(click_bx, click_by);
    app.on_mouse_down(MouseButton::Left);
    assert_eq!(app.pair.follow.following(), Some(PairPeer::AgentB));
}

#[test]
fn split_preview_and_merge_panes_preserve_full_pair_pills_clip() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    let tab_id = app.pair_new_tab();
    app.pair_apply_ui_message(PairUiMessage::Started {
        task_id: tab_id,
        snapshot: Box::new(active_cjk_snapshot()),
    });

    prepare_app_layout(&mut app, 1440.0, 900.0);
    let full_editor = app.layout.editor;
    let tabs_y = app.layout.tabs.y;
    let tabs_h = app.layout.tabs.h;

    app.place_editor_parts();

    // 模拟后续 `place_split()` 将 `layout.editor` 收窄为左半栏，或 `place_merge_panes()` 收窄为中间栏。
    app.layout.editor = Rect::new(
        full_editor.x,
        full_editor.y,
        (full_editor.w / 2.0).round(),
        full_editor.h,
    );

    let pills = app.layout.pair.pills.expect("胶囊布局应已计算");
    let [pill_a, pill_b] = pills.pills;
    assert_eq!(
        pills.clip,
        Rect::new(full_editor.x, tabs_y, full_editor.w, tabs_h)
    );
    // 即使 `layout.editor` 已被分栏预览收窄到左半区，`pills.clip` 仍完整覆盖右侧两枚胶囊，不会裁成不可见。
    assert!(pill_a.rect.x > app.layout.editor.right());
    assert_eq!(pill_a.rect.intersect(pills.clip), pill_a.rect);
    assert_eq!(pill_b.rect.intersect(pills.clip), pill_b.rect);
}

#[test]
fn clicking_background_pane_tab_controls_after_relayout_does_not_hijack_to_pair_follow() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    let tab_id = app.pair_new_tab();
    app.pair_apply_ui_message(PairUiMessage::Started {
        task_id: tab_id,
        snapshot: Box::new(active_cjk_snapshot()),
    });

    app.run_action(crate::keymap::Action::NewFile);
    let _right_pane = app
        .editor
        .split(winc_editor::panes::Axis::Row)
        .expect("split row pane");

    // 1. 上一帧焦点在窄窗格（或另一侧窗格），已绘制帧的 `top_bar_pills` 为空（或仅含旧窗格位置）。
    app.pair.top_bar_pills.clear();

    // 2. 用户点击后台窗格右端 `⌄`/`+` 时，`on_mouse_down` 先切焦点并运行 `relayout` 更新 `layout.pair.pills`。
    prepare_app_layout(&mut app, 1440.0, 900.0);
    app.place_pair_pills();
    let new_pills = app.layout.pair.pills.expect("新聚焦窗格已排布 pair_pills");
    let click_x = new_pills.pills[1].rect.x + 8.0;
    let click_y = new_pills.pills[1].rect.y + 8.0;

    // 3. 点击必须按上一帧实际绘制的 `top_bar_pills` 经由 `target_at` / `on_mouse_down` 判定，
    //    不得被刚移动过来的 `layout.pair.pills` 劫持为 `Target::PairPill`。
    assert!(
        !matches!(
            app.target_at(click_x, click_y),
            Target::Pair(PairHover::Pill(_))
        ),
        "后台窗格 `⌄`/`+` 的点击不得被 relayout 后新排布的 layout.pair.pills 劫持为 PairPill"
    );
    app.on_mouse_move(click_x, click_y);
    app.on_mouse_down(MouseButton::Left);
    assert_eq!(app.pair.follow.following(), None);
}

#[test]
fn overlays_covering_lower_pane_pair_pills_block_follow_click_and_hover() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    let tab_id = app.pair_new_tab();
    app.pair_apply_ui_message(PairUiMessage::Started {
        task_id: tab_id,
        snapshot: Box::new(active_cjk_snapshot()),
    });

    app.run_action(crate::keymap::Action::NewFile);
    let _lower_pane = app
        .editor
        .split(winc_editor::panes::Axis::Column)
        .expect("split column pane");

    // 上下分栏且焦点位于下方窗格：胶囊位于下方窗格标签栏，会被 Quick Open 或最大化 Git 面板覆盖。
    prepare_app_layout(&mut app, 1440.0, 900.0);
    let lower_tabs = Rect::new(254.0, 450.0, 900.0, 40.0);
    let lower_editor = Rect::new(246.0, 490.0, 916.0, 380.0);
    app.layout.tabs = lower_tabs;
    app.layout.editor = lower_editor;
    app.layout.text = Rect::new(
        lower_editor.x + 40.0,
        lower_editor.y,
        lower_editor.w - 40.0,
        lower_editor.h,
    );

    app.place_pair_pills();
    let pills = app
        .layout
        .pair
        .pills
        .expect("下方聚焦窗格应排布 pair_pills");
    let [pill_a, pill_b] = pills.pills;
    app.pair.top_bar_pills = pills
        .pills
        .into_iter()
        .map(|pill| (pill.rect.intersect(pills.clip), pill.peer))
        .collect();

    let (ax, ay) = (pill_a.rect.x + 8.0, pill_a.rect.y + 8.0);
    let (bx, by) = (pill_b.rect.x + 8.0, pill_b.rect.y + 8.0);

    // 1. Quick Open (`l.picker`) 覆盖 `pill_a`，但未覆盖 `pill_b`：
    //    - 点击 `pill_a` 所在处必须解析为 `Target::Picker` 且绝不切换跟随；
    //    - 点击浮层外未遮挡的 `pill_b` 解析为 `Target::PairPill(AgentB)`，收起 Quick Open 并切换跟随。
    app.overlays.picker.open = true;
    app.layout.picker = Rect::new(pill_a.rect.x - 40.0, 80.0, pill_a.rect.w + 42.0, 460.0);
    assert!(app.layout.picker.contains(ax, ay));
    assert!(!app.layout.picker.contains(bx, by));

    assert!(matches!(app.target_at(ax, ay), Target::Picker));
    assert_ne!(
        app.hover_at(ax, ay),
        Hover::Pair(PairHover::Pill(PairPeer::AgentA))
    );
    app.on_mouse_move(ax, ay);
    assert_ne!(
        app.pointer.hover,
        Hover::Pair(PairHover::Pill(PairPeer::AgentA))
    );
    assert_ne!(app.pointer.cursor_icon, CursorIcon::Pointer);
    app.on_mouse_down(MouseButton::Left);
    assert_eq!(app.pair.follow.following(), None);

    assert!(matches!(
        app.target_at(bx, by),
        Target::Pair(PairHover::Pill(PairPeer::AgentB))
    ));
    assert_eq!(
        app.hover_at(bx, by),
        Hover::Pair(PairHover::Pill(PairPeer::AgentB))
    );
    app.on_mouse_move(bx, by);
    assert_eq!(app.pointer.cursor_icon, CursorIcon::Pointer);
    app.on_mouse_down(MouseButton::Left);
    assert!(!app.overlays.picker.open);
    assert_eq!(app.pair.follow.following(), Some(PairPeer::AgentB));

    // 复原跟随状态，准备测试最大化 Git 面板。
    app.pair_toggle_follow(PairPeer::AgentB);
    assert_eq!(app.pair.follow.following(), None);

    // 2. 最大化 Git 面板 (`git.panel.full`) 覆盖下方窗格标签栏与胶囊：
    //    必须解析为 Git 面板目标，不得命中 `Target::PairPill`、不得显示胶囊指针或切换跟随。
    app.git.panel.docked = true;
    app.git.panel.open = true;
    app.git.panel.full = true;
    app.git
        .panel
        .docs
        .push(winc_editor::Document::empty(winc_editor::DocumentId(901)));
    app.layout.git_panel = Rect::new(246.0, 46.0, 1188.0, 828.0);
    assert!(app.in_git_panel(ax, ay));
    assert!(matches!(
        app.target_at(ax, ay),
        Target::GitPanel(_) | Target::Log(_) | Target::LogText
    ));
    assert_ne!(
        app.hover_at(ax, ay),
        Hover::Pair(PairHover::Pill(PairPeer::AgentA))
    );
    app.on_mouse_move(ax, ay);
    assert_ne!(
        app.pointer.hover,
        Hover::Pair(PairHover::Pill(PairPeer::AgentA))
    );
    assert_ne!(app.pointer.cursor_icon, CursorIcon::Pointer);
    app.on_mouse_down(MouseButton::Left);
    assert_eq!(app.pair.follow.following(), None);

    // 3. 关闭最大化 Git 面板后，下方窗格未遮挡的胶囊恢复为 `Target::PairPill` 并正常切换跟随。
    app.git.panel.open = false;
    app.git.panel.full = false;
    assert!(matches!(
        app.target_at(ax, ay),
        Target::Pair(PairHover::Pill(PairPeer::AgentA))
    ));
    app.on_mouse_move(ax, ay);
    assert_eq!(
        app.pointer.hover,
        Hover::Pair(PairHover::Pill(PairPeer::AgentA))
    );
    assert_eq!(app.pointer.cursor_icon, CursorIcon::Pointer);
    app.on_mouse_down(MouseButton::Left);
    assert_eq!(app.pair.follow.following(), Some(PairPeer::AgentA));
}
