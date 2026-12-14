//! 顶栏伙伴在场胶囊原生布局、单/分栏窗格与 CJK 标签宽度回归测试。

use std::path::PathBuf;

use cpui_render::{Font, Rect};
use wincco_pair::{DualTrackState, PairPeer, PairSessionState, PeerPresence};

use super::{AgentPreset, PairSnapshot, PairUiMessage};
use crate::app::App;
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
        0,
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
            .pair_pills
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
    assert_eq!(app.layout.pair_pills, None);
    assert_eq!(app.layout.tabs.w, tabs_w_before);

    // 2. `drawing_background = true` 期间同样不得排布胶囊。
    app.editor.panes.focused = focused_pane;
    app.panes.drawing_background = true;
    app.place_pair_pills();
    assert_eq!(app.layout.pair_pills, None);
    assert_eq!(app.layout.tabs.w, tabs_w_before);
    app.panes.drawing_background = false;

    // 3. 回到前台聚焦窗格后正常排布。
    app.place_pair_pills();
    assert!(app.layout.pair_pills.is_some());
    assert!(app.layout.tabs.w < tabs_w_before);

    // 4. 极窄窗格下优雅降级为 `None`，不产生负宽或覆盖 `+` 按钮。
    prepare_app_layout(&mut app, 1440.0, 900.0);
    app.layout.tabs.w = 80.0;
    app.place_pair_pills();
    assert_eq!(app.layout.pair_pills, None);
    assert_eq!(app.layout.tabs.w, 80.0);
}
