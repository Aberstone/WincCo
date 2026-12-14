//! `app::pair` 单元测试（定稿右侧停靠架构 + 生命周期保护）：
//! 1. `wincco-agent` -> `wincco-pair` 事件归一化、`steer` 模式映射与 Codex `service_tier` 透传；
//! 2. 实时协同跟随伙伴（Follow Peer）自动跳转与手动滚动/点击/按键自动解除；
//! 3. 编辑器远端光标名牌胶囊防重叠布局与顶栏伙伴胶囊排布；
//! 4. 右侧停靠多标签 `PairPanel` 几何排布（`40px` 顶栏共线、默认宽 `392`、6px `ColResize` 分隔条拖动与双击复位、
//!    `GitPanel` 共存、无最大化、窗口右上角固定 `layout.pair_button` `(W - 140, 12, 28, 28)` 且状态栏无结对项）；
//! 5. 底部 `86px`（2..5 行）紧凑补充要求卡高度表与时间线粘底自动滚动 + 原生快速滚动条 (`Scrollbar::PairTimeline`)；
//! 6. 打开文件保护（`keep_dev_worktree` 判定、交付不关闭已打开标签/不强切工作区）、无冲突默认分支去重与交付分支原位编辑；
//! 7. 多标签切换、`×` 仅关闭当前任务（运行中弹确认框）、右上角按钮原位收放保留会话；
//! 8. `设置 › Agent 结对` 可见性、严格 Z 序输入优先级、Codex `Fast` 持久化、60fps 刷新动画与零禁忌词文案验证。

use std::path::PathBuf;
use std::time::{Duration, Instant};

use cpui_render::Rect;
use wincco_agent::{
    AgentEvent, AgentKind, DiscoveredModel, HarnessTelemetry, QuotaWindow, ServiceTierOption,
    SteerMode, ToolLocation, ToolStatus,
};
use wincco_pair::{
    DeliveredBranch, DualTrackState, PairAgentEvent, PairPeer, PairSessionState, PeerActivityKind,
    PeerPresence, TimelineActor, TimelineEntry, TimelineEventKind, TrackKind,
};
use winit::event::MouseButton;
use winit::window::CursorIcon;

use super::adapter::{
    AgentPreset, build_session_config, map_agent_event, steer_mode_for_interrupt,
};
use super::follow::FollowController;
use super::panel::{PAIR_PANEL_DEFAULT_WIDTH, PAIR_PANEL_MIN_WIDTH, PairTaskStage, PairTaskTab};
use super::roster::{AgentEmployee, load_roster_existing, save_employee};
use super::{
    EmployeeDraft, PairFieldId, PairHit, PairModal, PairSessionDelta, PairSnapshot, PairState,
    PairTimelineFilter, PairUiMessage, SettingsAgentView,
};
use crate::app::App;
use crate::layout::pair::{PEER_FLAG_GAP, PeerCaretAnchor, layout_peer_flags};
use crate::layout::{Layout, Modules, Scrollbar, Setting, SettingsPage};
use crate::view::pair::steering_card_height;

fn layout_for_test(app: &mut App, w: f32, h: f32) {
    app.layout = Layout::compute(w, h, 320.0, 1.0, (0.0, 0.0), 48.0, 26.0, 0.0);
    app.place_git_panel();
    app.place_pair_panel();
    app.place_window_controls();
}

fn make_snapshot(branch: &str, state: PairSessionState) -> PairSnapshot {
    PairSnapshot {
        dev_worktree: PathBuf::from("dev"),
        base_oid: "abc1234".to_owned(),
        target_branch: branch.to_owned(),
        agent_a_name: "凌风".to_owned(),
        agent_a_badge: 5,
        agent_a_preset: AgentPreset::Codex,
        agent_b_name: "织雾".to_owned(),
        agent_b_badge: 4,
        agent_b_preset: AgentPreset::Agy,
        state,
        dual_track: DualTrackState::default(),
        presences: [
            PeerPresence::idle(PairPeer::AgentA, "凌风"),
            PeerPresence::idle(PairPeer::AgentB, "织雾"),
        ],
        timeline: Vec::new(),
        preview: None,
    }
}

fn make_timeline_entry(seq: u64, kind: TimelineEventKind, content: &str) -> TimelineEntry {
    TimelineEntry {
        seq,
        timestamp_ms: seq * 1000,
        track: TrackKind::Thought,
        actor: TimelineActor::Peer(PairPeer::AgentA),
        kind,
        content: content.to_owned(),
        jump_target: None,
    }
}

fn fast_tier() -> ServiceTierOption {
    ServiceTierOption {
        id: "priority".to_owned(),
        name: "Fast".to_owned(),
        description: Some("2x speed".to_owned()),
    }
}

fn sample_codex_telemetry() -> HarnessTelemetry {
    HarnessTelemetry {
        kind: AgentKind::Codex,
        installed: true,
        signed_in: true,
        version: Some("0.1.0".to_owned()),
        plan_label: Some("ChatGPT Pro".to_owned()),
        account_email: None,
        credits_label: None,
        quotas: vec![QuotaWindow {
            label: "周配额".to_owned(),
            remaining_percent: 99.0,
            reset_in: Some("6d 2h 后重置".to_owned()),
            reset_epoch_secs: None,
        }],
        models: vec![
            DiscoveredModel {
                id: "gpt-6.3-astra".to_owned(),
                display_name: "GPT-6.3-Astra".to_owned(),
                is_default: true,
                default_effort: Some("medium".to_owned()),
                supported_efforts: vec![
                    "low".into(),
                    "medium".into(),
                    "high".into(),
                    "xhigh".into(),
                    "max".into(),
                    "ultra".into(),
                    "persistent".into(),
                ],
                service_tiers: vec![fast_tier()],
                default_service_tier: None,
            },
            DiscoveredModel {
                id: "gpt-5.4-mini".to_owned(),
                display_name: "GPT-5.4 Mini".to_owned(),
                is_default: false,
                default_effort: Some("medium".to_owned()),
                supported_efforts: vec!["low".into(), "medium".into(), "high".into()],
                service_tiers: Vec::new(),
                default_service_tier: None,
            },
        ],
        error: None,
    }
}

fn sample_agy_telemetry() -> HarnessTelemetry {
    HarnessTelemetry {
        kind: AgentKind::Agy,
        installed: true,
        signed_in: true,
        version: Some("v1.5.4".to_owned()),
        plan_label: Some("Google Antigravity".to_owned()),
        account_email: None,
        credits_label: None,
        quotas: Vec::new(),
        models: vec![
            DiscoveredModel {
                id: "gemini-4-neon".to_owned(),
                display_name: "Gemini 4 Neon".to_owned(),
                is_default: true,
                default_effort: Some("high".to_owned()),
                supported_efforts: vec![
                    "low".into(),
                    "medium".into(),
                    "high".into(),
                    "xhigh".into(),
                ],
                service_tiers: Vec::new(),
                default_service_tier: None,
            },
            DiscoveredModel {
                id: "gemini-4-carbon".to_owned(),
                display_name: "Gemini 4 Carbon".to_owned(),
                is_default: false,
                default_effort: Some("medium".to_owned()),
                supported_efforts: vec!["low".into(), "medium".into(), "high".into()],
                service_tiers: Vec::new(),
                default_service_tier: None,
            },
            DiscoveredModel {
                id: "gemini-pro-orchestrator-neon".to_owned(),
                display_name: "Orchestrator (Neon)".to_owned(),
                is_default: false,
                default_effort: None,
                supported_efforts: Vec::new(),
                service_tiers: Vec::new(),
                default_service_tier: None,
            },
        ],
        error: None,
    }
}

#[test]
fn adapter_maps_all_agent_events_and_steer_modes() {
    assert_eq!(
        steer_mode_for_interrupt(true),
        SteerMode::InterruptAndPrompt
    );
    assert_eq!(steer_mode_for_interrupt(false), SteerMode::Auto);

    assert_eq!(
        map_agent_event(AgentEvent::Ready {
            session_id: "sess-1".to_owned(),
            agent_label: "Codex".to_owned(),
            model: Some("gpt-5.4".to_owned()),
        }),
        Some(PairAgentEvent::Ready {
            session_id: "sess-1".to_owned(),
            label: "Codex".to_owned(),
        })
    );
    assert_eq!(
        map_agent_event(AgentEvent::ThoughtChunk {
            text: "[方案] 拆出同步队列".to_owned(),
        }),
        Some(PairAgentEvent::ThoughtChunk(
            "[方案] 拆出同步队列".to_owned()
        ))
    );
    assert_eq!(
        map_agent_event(AgentEvent::MessageChunk {
            text: "已完成修改".to_owned(),
        }),
        Some(PairAgentEvent::MessageChunk("已完成修改".to_owned()))
    );
    assert_eq!(
        map_agent_event(AgentEvent::ToolActivity {
            id: "tool-1".to_owned(),
            title: "Edit src/lib.rs".to_owned(),
            kind: Some("edit".to_owned()),
            status: ToolStatus::Completed,
            locations: vec![ToolLocation {
                path: PathBuf::from("src/lib.rs"),
                line: Some(42),
            }],
        }),
        Some(PairAgentEvent::ToolActivity {
            id: "tool-1".to_owned(),
            title: "Edit src/lib.rs".to_owned(),
            finished: true,
            file_locations: vec![(PathBuf::from("src/lib.rs"), Some(42))],
        })
    );
    assert_eq!(
        map_agent_event(AgentEvent::FileWritten {
            path: PathBuf::from("src/app.rs"),
        }),
        Some(PairAgentEvent::FileWritten(PathBuf::from("src/app.rs")))
    );
    assert_eq!(
        map_agent_event(AgentEvent::TurnFinished {
            stop_reason: "end_turn".to_owned(),
        }),
        Some(PairAgentEvent::TurnFinished {
            stop_reason: "end_turn".to_owned(),
        })
    );
    assert_eq!(
        map_agent_event(AgentEvent::Error {
            message: "rate limited".to_owned(),
        }),
        Some(PairAgentEvent::Error("rate limited".to_owned()))
    );
    assert_eq!(
        map_agent_event(AgentEvent::Exited {
            success: true,
            status: "exit 0".to_owned(),
            stderr_tail: String::new(),
        }),
        Some(PairAgentEvent::TurnFinished {
            stop_reason: "exit 0".to_owned(),
        })
    );
    let failed_exit = map_agent_event(AgentEvent::Exited {
        success: false,
        status: "exit 1".to_owned(),
        stderr_tail: "auth expired".to_owned(),
    });
    assert!(
        matches!(failed_exit, Some(PairAgentEvent::Error(msg)) if msg.contains("auth expired"))
    );
    assert_eq!(
        map_agent_event(AgentEvent::PlanUpdated {
            entries: Vec::new(),
        }),
        None
    );

    assert_eq!(
        AgentPreset::Codex.peer_badge_label(PairPeer::AgentA),
        "A · Codex"
    );
    assert_eq!(
        AgentPreset::Agy.peer_badge_label(PairPeer::AgentB),
        "B · Agy"
    );
}

#[test]
fn follow_controller_navigates_and_detaches_on_manual_input() {
    let mut follow = FollowController::default();
    let t0 = Instant::now();

    let mut pa = PeerPresence::idle(PairPeer::AgentA, "A · Codex");
    pa.active_file = Some(PathBuf::from("src/lib.rs"));
    pa.caret = Some((18, 4));
    pa.activity_kind = PeerActivityKind::Editing;

    let mut pb = PeerPresence::idle(PairPeer::AgentB, "B · Agy");
    pb.active_file = Some(PathBuf::from("src/main.rs"));
    pb.caret = Some((5, 1));
    pb.activity_kind = PeerActivityKind::Reading;

    assert_eq!(follow.update_presence(&[pa.clone(), pb.clone()], t0), None);
    assert_eq!(follow.toggle(PairPeer::AgentA), Some(PairPeer::AgentA));
    assert_eq!(
        follow.update_presence(&[pa.clone(), pb.clone()], t0),
        Some((PathBuf::from("src/lib.rs"), 18))
    );
    assert_eq!(follow.update_presence(&[pa.clone(), pb.clone()], t0), None);

    pa.caret = Some((42, 10));
    assert_eq!(
        follow.update_presence(&[pa.clone(), pb.clone()], t0 + Duration::from_secs(1)),
        Some((PathBuf::from("src/lib.rs"), 42))
    );

    assert_eq!(follow.toggle(PairPeer::AgentB), Some(PairPeer::AgentB));
    assert_eq!(
        follow.update_presence(&[pa.clone(), pb.clone()], t0 + Duration::from_secs(2)),
        Some((PathBuf::from("src/main.rs"), 5))
    );

    assert!(follow.detach());
    assert_eq!(follow.following(), None);
    assert!(!follow.detach());

    pa.activity_kind = PeerActivityKind::Idle;
    let idle_start = t0 + Duration::from_secs(4);
    let _ = follow.update_presence(&[pa.clone(), pb.clone()], idle_start);
    assert!((follow.opacity_for(&pa, idle_start) - 1.0).abs() < f32::EPSILON);
    let faded = follow.opacity_for(&pa, idle_start + Duration::from_secs(10));
    assert!((0.35..0.5).contains(&faded));
}

#[test]
fn peer_flags_never_overlap_on_same_line() {
    let text_rect = Rect::new(60.0, 40.0, 600.0, 400.0);
    let anchors = [
        PeerCaretAnchor {
            peer: PairPeer::AgentA,
            line: 10,
            caret_x: 120.0,
            caret_y: 180.0,
            flag_w: 68.0,
        },
        PeerCaretAnchor {
            peer: PairPeer::AgentB,
            line: 10,
            caret_x: 130.0,
            caret_y: 180.0,
            flag_w: 60.0,
        },
    ];

    let placed = layout_peer_flags(&anchors, text_rect);
    assert_eq!(placed.len(), 2);
    let a = placed[0].rect;
    let b = placed[1].rect;

    assert!(b.x >= a.right() + PEER_FLAG_GAP - 0.01);
    assert!(a.x >= text_rect.x && b.right() <= text_rect.right());
}

#[test]
fn pair_i18n_keys_resolve_and_have_zero_forbidden_terms() {
    assert_eq!(winc_i18n::t!("pair-sidebar-tab"), "Agent 结对");
    assert_eq!(winc_i18n::t!("pair-module-name"), "Agent 结对");
    assert_eq!(winc_i18n::t!("pair-btn-create"), "创建结对");
    assert_eq!(winc_i18n::t!("pair-section-employees"), "结对 Agent");
    assert_eq!(winc_i18n::t!("pair-title-recruit"), "新建 Agent");
    assert_eq!(winc_i18n::t!("pair-btn-save"), "保存");
    assert_eq!(winc_i18n::t!("pair-btn-latest"), "最新");
    assert_eq!(winc_i18n::t!("pair-sync-ok"), "已同步");
    assert_eq!(winc_i18n::t!("pair-emp-field-client"), "客户端");
    assert_eq!(winc_i18n::t!("pair-emp-field-speed"), "速度");
    assert_eq!(winc_i18n::t!("pair-btn-remove-employee"), "移除");

    let zh = include_str!("../../../../winc-i18n/locales/zh-CN/pair.ftl");
    let en = include_str!("../../../../winc-i18n/locales/en-US/pair.ftl");
    assert!(en.contains("pair-sidebar-tab = Agent Pair"));
    assert!(en.contains("pair-module-name = Agent Pair Programming"));
    assert!(en.contains("pair-btn-create = Start Pair"));
    assert!(en.contains("pair-btn-latest = Latest"));
    assert!(en.contains("pair-emp-field-speed = Speed"));

    for line in zh.lines().chain(en.lines()) {
        if let Some((_, val)) = line.split_once('=') {
            assert!(
                !val.contains("员工")
                    && !val.contains("招募")
                    && !val.to_ascii_lowercase().contains("employee")
                    && !val.to_ascii_lowercase().contains("recruit"),
                "用户可见文案不应包含拟人化术语：{line}"
            );
            assert!(
                !val.contains("冲突") && !val.to_ascii_lowercase().contains("conflict"),
                "纯无冲突 RGA CRDT 同步不应包含任何冲突提示文案：{line}"
            );
        }
    }
}

#[test]
fn pair_state_validation_names_colors_and_timeline_filter() {
    let mut state = PairState {
        roster: super::roster::default_employees(),
        roster_loaded: true,
        employee_draft: EmployeeDraft::new_agent(2),
        ..PairState::default()
    };

    assert!(state.validate_employee_draft().is_some());
    state.employee_draft.name.set_text("凌风");
    assert!(state.validate_employee_draft().is_some());
    state.employee_draft.name.set_text("林澈");
    assert!(state.validate_employee_draft().is_none());

    let mut snap = make_snapshot("feat/search", PairSessionState::Active);
    snap.agent_a_name = "林澈".to_owned();
    snap.agent_a_badge = 4;
    snap.agent_b_name = "知夏".to_owned();
    snap.agent_b_badge = 7;
    state.tabs.push(PairTaskTab::new_draft(
        1,
        1,
        ("a".into(), AgentPreset::Codex),
        ("b".into(), AgentPreset::Agy),
        "feature/pair-task",
    ));
    state.active_tab_id = 1;
    state.tabs[0].snapshot = Some(snap);

    assert_eq!(state.peer_display_name(PairPeer::AgentA), "林澈");
    assert_eq!(state.peer_display_name(PairPeer::AgentB), "知夏");
    assert_eq!(state.peer_badge_index(PairPeer::AgentA), 4);
    assert_eq!(state.peer_badge_index(PairPeer::AgentB), 7);

    let proposal = TimelineEventKind::ThoughtUpdate {
        intent: Some(wincco_pair::PeerIntentKind::Proposal),
    };
    let edit = TimelineEventKind::CodeEdit {
        rel_path: PathBuf::from("src/a.rs"),
    };
    assert!(PairState::matches_timeline_filter(
        PairTimelineFilter::Thought,
        &proposal
    ));
    assert!(!PairState::matches_timeline_filter(
        PairTimelineFilter::Thought,
        &edit
    ));
    assert!(PairState::matches_timeline_filter(
        PairTimelineFilter::Edit,
        &edit
    ));
    assert!(!PairState::matches_timeline_filter(
        PairTimelineFilter::Edit,
        &proposal
    ));
}

#[test]
fn settings_page_pair_visibility_and_module_key() {
    assert_eq!(Setting::PairModule.page(), SettingsPage::Modules);
    assert_eq!(Setting::PairModule.key(), Some("pair.enabled"));
    assert_eq!(Setting::PairSettings.page(), SettingsPage::Pair);

    let all_on: Vec<_> = SettingsPage::listed(Modules {
        git: true,
        terminal: true,
        remote: true,
        lsp: true,
        plugins: true,
        pair: true,
    })
    .collect();
    let ai_idx = all_on.iter().position(|p| *p == SettingsPage::Ai).unwrap();
    let pair_idx = all_on
        .iter()
        .position(|p| *p == SettingsPage::Pair)
        .unwrap();
    let mod_idx = all_on
        .iter()
        .position(|p| *p == SettingsPage::Modules)
        .unwrap();
    assert!(ai_idx < pair_idx && pair_idx < mod_idx);

    let pair_off: Vec<_> = SettingsPage::listed(Modules {
        git: true,
        terminal: true,
        remote: true,
        lsp: true,
        plugins: true,
        pair: false,
    })
    .collect();
    assert!(!pair_off.contains(&SettingsPage::Pair));
}

#[test]
fn right_docked_panel_placement_top_right_toggle_drag_reset_and_git_coexistence() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.window.controls = true;

    // 1. 窗口右上角固定 `layout.pair_button` 位于 `(W - 140, 12, 28, 28)`，且列入 `caption_controls`。
    layout_for_test(&mut app, 1600.0, 900.0);
    assert_eq!(app.layout.controls, Rect::new(1500.0, 12.0, 88.0, 28.0));
    assert_eq!(app.layout.pair.button, Rect::new(1460.0, 12.0, 28.0, 28.0));
    assert!(app.caption_controls().contains(&app.layout.pair.button));

    // 2. 展开右侧停靠面板：位于 `(1202, 6, 392, 868)`，`pair_button` 坐标原位不动！
    app.click_pair_panel_button();
    app.pair.panel_motion = None;
    layout_for_test(&mut app, 1600.0, 900.0);
    assert_eq!(app.layout.pair.button, Rect::new(1460.0, 12.0, 28.0, 28.0));
    assert_eq!(app.layout.pair.panel.y, 6.0);
    assert!((app.layout.pair.panel.w - PAIR_PANEL_DEFAULT_WIDTH).abs() < 0.5);
    assert_eq!(app.layout.pair.panel.h, 868.0);
    assert_eq!(app.layout.pair.divider.w, 6.0);
    assert_eq!(
        app.pair_cursor_icon(
            app.layout.pair.divider.x + 3.0,
            app.layout.pair.divider.y + 100.0
        ),
        Some(CursorIcon::ColResize)
    );

    // 3. 拖动调宽（向左拖 42px -> 434px）并受 `limit` 限制；双击复位回默认 392px。
    app.drag_pair_panel(434.0);
    layout_for_test(&mut app, 1600.0, 900.0);
    assert_eq!(app.layout.pair.panel.w, 434.0);
    assert_eq!(app.layout.pair.button, Rect::new(1460.0, 12.0, 28.0, 28.0));

    app.reset_pair_panel_width();
    assert_eq!(app.pair.panel_width, None);
    layout_for_test(&mut app, 1600.0, 900.0);
    assert_eq!(app.layout.pair.panel.w, PAIR_PANEL_DEFAULT_WIDTH);

    // 4. 与底部 Git 面板共存：Git 横跨底边先缩短整列高度，右侧 PairPanel 位于其上方间隔 6px，
    //    编辑区保留 >= 120 高与 >= 360 宽。
    app.git.panel.open = true;
    app.git.panel.docked = true;
    app.git
        .panel
        .docs
        .push(winc_editor::Document::empty(winc_editor::DocumentId(999)));
    app.git.panel.motion = None;
    layout_for_test(&mut app, 1600.0, 900.0);
    assert!(app.layout.git_panel.h >= 200.0);
    assert!(app.layout.pair.panel.w >= PAIR_PANEL_MIN_WIDTH);
    assert!((app.layout.git_panel.y - app.layout.pair.panel.bottom() - 6.0).abs() < 1.0);
    assert!(app.layout.editor.h >= crate::app::terminal::EDITOR_MIN);
    assert!(app.layout.editor.w >= crate::app::terminal::EDITOR_MIN_WIDTH);
}

#[test]
fn steering_card_height_matches_approved_compact_table() {
    assert_eq!(steering_card_height(0, false), 86.0);
    assert_eq!(steering_card_height(1, false), 86.0);
    assert_eq!(steering_card_height(2, false), 86.0);
    assert_eq!(steering_card_height(3, false), 104.0);
    assert_eq!(steering_card_height(4, false), 122.0);
    assert_eq!(steering_card_height(5, false), 140.0);
    assert_eq!(steering_card_height(9, false), 140.0);

    assert_eq!(steering_card_height(2, true), 114.0);
    assert_eq!(steering_card_height(3, true), 132.0);
    assert_eq!(steering_card_height(4, true), 150.0);
    assert_eq!(steering_card_height(5, true), 168.0);
}

#[test]
fn timeline_sticky_autoscroll_and_native_fast_scrollbar_grab_jump_work() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.click_pair_panel_button();
    app.pair.panel_motion = None;
    layout_for_test(&mut app, 1600.0, 900.0);

    let tab_id = app.pair.active_tab_id;
    let mut snap = make_snapshot("feat/timeline", PairSessionState::Active);
    for seq in 1..=20 {
        snap.timeline.push(make_timeline_entry(
            seq,
            TimelineEventKind::ThoughtUpdate { intent: None },
            &format!("Event {seq}"),
        ));
    }
    app.pair_apply_ui_message(PairUiMessage::Started {
        task_id: tab_id,
        snapshot: Box::new(snap.clone()),
    });

    // 模拟本帧排版结果：视口 200px，20 条单行事件每条 53px（总高 4 + 20*53 + 4 = 1068px）。
    let viewport = Rect::new(1218.0, 220.0, 360.0, 200.0);
    {
        let tab = app.pair.active_tab_mut().unwrap();
        tab.timeline_viewport = viewport;
        tab.sync_timeline_layout(300.0, 13.0, |s| s.chars().count() as f32 * 8.0);
        tab.reconcile_timeline_scroll();
        assert!(tab.timeline_state().pinned_to_bottom);
        assert_eq!(tab.timeline_content_h(), 1068.0);
        assert_eq!(tab.timeline_state().scroll, 868.0);
        assert_eq!(tab.timeline_state().unread, 0);
    }

    // 1. 向上滚动一小步：立即解除粘底并记录首条可见锚点（seq 6 覆盖 269..322）。
    app.scroll_pair_timeline_to(320.0);
    {
        let tab = app.pair.active_tab().unwrap();
        assert!(!tab.timeline_state().pinned_to_bottom);
        assert_eq!(tab.timeline_state().scroll, 320.0);
        assert_eq!(tab.timeline_state().anchor_seq, Some(6));
    }

    // 2. 暂停跟随期间增量到达 2 条新事件：累加未读为 2，重排后原阅读锚点位置不变！
    app.pair_apply_ui_message(PairUiMessage::Updated {
        task_id: tab_id,
        delta: Box::new(PairSessionDelta {
            state: snap.state,
            dual_track: snap.dual_track.clone(),
            presences: snap.presences.clone(),
            new_entries: vec![
                make_timeline_entry(
                    21,
                    TimelineEventKind::ThoughtUpdate { intent: None },
                    "New event 21",
                ),
                make_timeline_entry(
                    22,
                    TimelineEventKind::ThoughtUpdate { intent: None },
                    "New event 22",
                ),
            ],
        }),
        dev_paths_changed: Vec::new(),
    });
    {
        let tab = app.pair.active_tab_mut().unwrap();
        assert_eq!(
            tab.sync_timeline_layout(300.0, 13.0, |s| s.chars().count() as f32 * 8.0),
            2
        );
        tab.reconcile_timeline_scroll();
        assert_eq!(tab.timeline_content_h(), 1174.0);
        assert_eq!(tab.timeline_state().unread, 2);
        assert!((tab.timeline_state().scroll - 320.0).abs() < 0.5);
    }

    // 3. 原生快速滚动条（`Scrollbar::PairTimeline`）：点击轨道顶部空白处直接跳到顶部！
    let track_x = viewport.right() - 4.0;
    let top_y = viewport.y + 8.0;
    assert!(app.pair_timeline_extent().is_some());
    assert!(
        app.list_scrollbar_grab(Scrollbar::PairTimeline, track_x, top_y)
            .is_some()
    );
    app.pointer.mouse = (track_x, top_y);
    app.on_mouse_down(MouseButton::Left);
    assert!(app.pair.active_tab().unwrap().timeline_state().scroll < 20.0);

    // 4. 点击「最新」按钮：立即回到最底、清零未读并恢复粘底自动跟随。
    app.execute_pair_hit(PairHit::TimelineJumpLatest, 0.0, 0.0);
    let st = app.pair.active_tab().unwrap().timeline_state();
    assert!(st.pinned_to_bottom);
    assert_eq!(st.unread, 0);
    assert_eq!(st.scroll, 974.0);
}

#[test]
fn open_file_protection_smart_branch_dedup_and_editable_delivery_branch() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );

    // 1. 模拟已存在本地分支 `feature/pair-task` 与当前 HEAD 分支，新草稿自动去重为 `-2`、`-3`。
    app.git.branches.push(winc_editor::git::Branch {
        name: "feature/pair-task".to_owned(),
        remote: false,
        current: false,
        upstream: None,
        gone: false,
        oid: String::new(),
        time: 0,
        local: String::new(),
        ahead: 0,
        behind: 0,
    });
    assert_eq!(
        app.next_available_pair_branch("feature/pair-task"),
        "feature/pair-task-2"
    );
    let tab1 = app.pair_new_tab();
    assert_eq!(
        app.pair.tab_by_id(tab1).unwrap().form.target_branch.text(),
        "feature/pair-task-2"
    );
    let tab2 = app.pair_new_tab();
    assert_eq!(
        app.pair.tab_by_id(tab2).unwrap().form.target_branch.text(),
        "feature/pair-task-3"
    );

    // 2. 打开的编辑器标签指向 `dev_worktree` 内文件时：`pair_should_keep_dev_worktree` 为 true，
    //    且 `PairUiMessage::Delivered` 绝不关闭用户已打开的标签页！
    let dev_wt = PathBuf::from(r"C:\repo\.pair\session-1\dev-worktree");
    let mut doc = winc_editor::Document::empty(winc_editor::DocumentId(42));
    doc.path = Some(dev_wt.join("src").join("main.rs"));
    app.editor.documents.push(doc);
    assert!(app.pair_should_keep_dev_worktree(&dev_wt));
    assert!(!app.pair_should_keep_dev_worktree(&PathBuf::from(r"C:\other\dev-worktree")));

    // 3. `FinishReady` 自动填充可编辑的 `delivery_branch`；遇到 `deliver-branch-exists` 时自动聚焦该输入框。
    let mut snap = make_snapshot("feature/pair-task-2", PairSessionState::ReadyForDelivery);
    snap.dev_worktree = dev_wt.clone();
    let preview = wincco_pair::DeliveryPreview {
        base_oid: "abc1234".to_owned(),
        target_branch: "feature/pair-task-2".to_owned(),
        changed_files: Vec::new(),
        unified_diff: String::new(),
        test_result: None,
    };
    app.pair_select_tab(tab1);
    app.pair_apply_ui_message(PairUiMessage::FinishReady {
        task_id: tab1,
        snapshot: Box::new(snap),
        preview: Box::new(preview),
    });
    assert_eq!(
        app.pair.tab_by_id(tab1).unwrap().delivery_branch.text(),
        "feature/pair-task-2"
    );

    app.pair_apply_ui_message(PairUiMessage::Error {
        task_id: Some(tab1),
        context: "deliver-branch-exists",
        message: "目标分支已存在".to_owned(),
    });
    assert_eq!(app.pair.active_field, PairFieldId::DeliveryBranch);

    // 4. `Delivered` 完成交付后：原有编辑器标签完好保留（绝不调用 switch_folder 清空标签）！
    let docs_before = app.editor.documents.len();
    app.pair_apply_ui_message(PairUiMessage::Delivered {
        task_id: tab1,
        delivered: Box::new(DeliveredBranch {
            repo_root: PathBuf::from(r"C:\repo"),
            target_branch: "feature/pair-task-2-fixed".to_owned(),
            base_oid: "abc1234".to_owned(),
            commit_oid: "def5678".to_owned(),
            commit_message: "feat: done".to_owned(),
        }),
    });
    assert_eq!(app.editor.documents.len(), docs_before);
    assert_eq!(
        app.pair.tab_by_id(tab1).unwrap().stage(),
        PairTaskStage::Delivered
    );
}

#[test]
fn multi_tab_lifecycle_close_vs_hide_and_top_right_reopen() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.click_pair_panel_button();
    assert!(app.pair.panel_open);
    assert_eq!(app.pair.tabs.len(), 1);
    let tab1 = app.pair.tabs[0].id;
    assert_eq!(app.pair.active_tab_id, tab1);
    assert_eq!(app.pair.tabs[0].stage(), PairTaskStage::Create);

    let tab2 = app.pair_new_tab();
    assert_eq!(app.pair.tabs.len(), 2);
    assert_eq!(app.pair.active_tab_id, tab2);
    app.pair.tab_by_id_mut(tab1).unwrap().snapshot =
        Some(make_snapshot("feat/auth", PairSessionState::Active));
    app.pair
        .tab_by_id_mut(tab2)
        .unwrap()
        .form
        .requirement
        .set_text("修复搜索高亮");

    app.pair_select_tab(tab1);
    assert_eq!(app.pair.active_tab().unwrap().tab_title(), "feat/auth");
    assert!(app.pair.has_active_or_busy_session());

    // 点击右上角按钮收起：完整保留全部标签与活跃会话（右上角出现 4px 强调色圆点条件为真）。
    app.hide_pair_panel();
    assert!(!app.pair.panel_open);
    assert_eq!(app.pair.tabs.len(), 2);
    assert!(app.pair.has_active_or_busy_session());

    // 再次点击右上角按钮原位展开：保留原任务与草稿。
    app.click_pair_panel_button();
    assert!(app.pair.panel_open);
    assert_eq!(
        app.pair.tab_by_id(tab2).unwrap().form.requirement.text(),
        "修复搜索高亮"
    );

    // 关闭草稿直接关闭；关闭运行中标签弹 `ConfirmCloseTab`。
    app.pair_request_close_tab(tab2);
    assert_eq!(app.pair.modal, None);
    assert_eq!(app.pair.tabs.len(), 1);

    app.pair_request_close_tab(tab1);
    assert_eq!(
        app.pair.modal,
        Some(PairModal::ConfirmCloseTab {
            task_id: tab1,
            branch: "feat/auth".to_owned(),
        })
    );
    app.pair_confirm_close_tab(tab1);
    assert!(app.pair.tabs.is_empty());
    assert!(!app.pair.panel_open);

    // 全部关闭后再次点击右上角按钮：创建全新空白草稿。
    app.click_pair_panel_button();
    assert!(app.pair.panel_open);
    assert_eq!(app.pair.tabs.len(), 1);
    assert_eq!(app.pair.tabs[0].stage(), PairTaskStage::Create);
}

#[test]
fn settings_z_order_beats_open_right_pair_panel_on_click_and_wheel() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.click_pair_panel_button();
    app.pair.panel_motion = None;
    layout_for_test(&mut app, 1600.0, 900.0);

    let panel_rect = app.layout.pair.panel;
    let fake_btn = Rect::new(panel_rect.x + 20.0, panel_rect.y + 80.0, 120.0, 32.0);
    app.pair.push_panel_hit(fake_btn, PairHit::NewTab);
    let initial_tabs = app.pair.tabs.len();

    app.settings.open = true;
    app.settings.selected = Setting::PairSettings;

    // 设置打开时滚轮与点击均不得穿透到右侧 PairPanel；点击卡片外遮罩会关闭设置且不触发右侧面板按钮。
    assert!(!app.pair_handle_wheel(fake_btn.x + 10.0, fake_btn.y + 10.0, -30.0));
    app.pointer.mouse = (fake_btn.x + 10.0, fake_btn.y + 10.0);
    app.on_mouse_down(MouseButton::Left);
    assert_eq!(app.pair.tabs.len(), initial_tabs);
    assert!(!app.settings.open);

    // 重新打开设置页后，自有下拉菜单位于设置层之上，点击可正常生效。
    app.settings.open = true;
    app.settings.selected = Setting::PairSettings;
    app.pair.settings_detail = Some(SettingsAgentView::New);
    app.pair.modal = Some(PairModal::ClientPicker);
    let opt_rect = Rect::new(460.0, 260.0, 180.0, 28.0);
    app.pair
        .push_dropdown_hit(opt_rect, PairHit::PickClient(AgentPreset::Agy));
    assert!(app.pair_handle_settings_dropdown_click(500.0, 270.0, MouseButton::Left));
    assert_eq!(app.pair.employee_draft.harness, AgentPreset::Agy);
    assert_eq!(app.pair.modal, None);
}

#[test]
fn codex_fast_service_tier_persists_clamps_formats_and_forwards() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.pair.codex_telemetry = Some(sample_codex_telemetry());
    app.pair.agy_telemetry = Some(sample_agy_telemetry());
    app.pair.settings_detail = Some(SettingsAgentView::New);
    app.pair.employee_draft.harness = AgentPreset::Codex;
    app.pair.employee_draft.model = Some("gpt-6.3-astra".to_owned());
    app.pair.employee_draft.effort = Some("max".to_owned());

    assert_eq!(
        app.pair
            .service_tier_options_for(AgentPreset::Codex, Some("gpt-6.3-astra"))
            .len(),
        1
    );
    assert!(
        app.pair
            .service_tier_options_for(AgentPreset::Codex, Some("gpt-5.4-mini"))
            .is_empty()
    );
    assert!(
        app.pair
            .service_tier_options_for(AgentPreset::Agy, Some("gemini-4-neon"))
            .is_empty()
    );

    app.execute_pair_hit(PairHit::OpenServiceTierPicker, 0.0, 0.0);
    assert_eq!(app.pair.modal, Some(PairModal::ServiceTierPicker));
    app.execute_pair_hit(
        PairHit::PickServiceTier(Some("priority".to_owned())),
        0.0,
        0.0,
    );
    assert_eq!(
        app.pair.employee_draft.service_tier.as_deref(),
        Some("priority")
    );

    let emp = AgentEmployee {
        id: "fast-codex".to_owned(),
        name: "凌风".to_owned(),
        role_title: String::new(),
        badge_index: 5,
        harness: AgentPreset::Codex,
        model: Some("gpt-6.3-astra".to_owned()),
        effort: Some("max".to_owned()),
        service_tier: Some("priority".to_owned()),
        soul_markdown: "# 凌风\n".to_owned(),
    };
    assert_eq!(
        app.pair.agent_summary(&emp),
        "Codex · GPT-6.3-Astra · max · Fast"
    );

    let codex_cfg = build_session_config(&emp, PathBuf::from("a"), None);
    assert_eq!(codex_cfg.service_tier.as_deref(), Some("priority"));
    let agy_emp = AgentEmployee {
        harness: AgentPreset::Agy,
        ..emp.clone()
    };
    let agy_cfg = build_session_config(&agy_emp, PathBuf::from("b"), None);
    assert_eq!(agy_cfg.service_tier, None);

    let tmp = std::env::temp_dir().join(format!("winc-pair-fast-tier-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    save_employee(&tmp, &emp).unwrap();
    let loaded = load_roster_existing(&tmp);
    assert_eq!(loaded[0].service_tier.as_deref(), Some("priority"));
    let _ = std::fs::remove_dir_all(&tmp);

    app.execute_pair_hit(
        PairHit::PickModel(Some("gpt-5.4-mini".to_owned())),
        0.0,
        0.0,
    );
    assert_eq!(app.pair.employee_draft.service_tier, None);

    app.execute_pair_hit(PairHit::PickClient(AgentPreset::Agy), 0.0, 0.0);
    assert_eq!(app.pair.employee_draft.service_tier, None);
    assert_eq!(
        app.pair.employee_draft.model.as_deref(),
        Some("gemini-4-neon")
    );
    assert_eq!(app.pair.employee_draft.effort.as_deref(), Some("high"));
}

#[test]
fn telemetry_refresh_spins_at_60fps_and_snaps_back_on_completion_or_failure() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    assert!(!app.pair.is_telemetry_loading(Some(AgentPreset::Codex)));
    assert_eq!(app.pair.refresh_turn(Some(AgentPreset::Codex)), None);
    assert!(!app.pair_animating());

    app.pair.codex_refresh_started = Some(Instant::now() - Duration::from_millis(200));
    assert!(app.pair.is_telemetry_loading(Some(AgentPreset::Codex)));
    assert!(app.pair.refresh_turn(Some(AgentPreset::Codex)).unwrap() > 0.0);
    assert!(!app.pair_animating());

    app.settings.open = true;
    app.settings.selected = Setting::PairSettings;
    assert!(app.pair_animating());

    app.pair_apply_ui_message(PairUiMessage::TelemetryReady {
        codex: Some(Box::new(sample_codex_telemetry())),
        agy: None,
    });
    assert!(!app.pair.is_telemetry_loading(Some(AgentPreset::Codex)));
    assert_eq!(app.pair.refresh_turn(Some(AgentPreset::Codex)), None);
    assert!(!app.pair_animating());

    app.pair.agy_refresh_started = Some(Instant::now() - Duration::from_millis(100));
    assert!(app.pair.is_telemetry_loading(Some(AgentPreset::Agy)));
    assert!(app.pair_animating());

    app.pair_apply_ui_message(PairUiMessage::TelemetryRefreshFailed {
        target: Some(AgentPreset::Agy),
    });
    assert!(!app.pair.is_telemetry_loading(Some(AgentPreset::Agy)));
    assert_eq!(app.pair.refresh_turn(Some(AgentPreset::Agy)), None);
    assert!(!app.pair_animating());
}

#[test]
fn top_bar_peer_pills_are_ordered_and_spaced_without_overlap() {
    use crate::layout::pair::{PAIR_PILL_GAP, layout_top_bar_peer_pills};

    let top_bar = Rect::new(260.0, 6.0, 900.0, 36.0);
    let pills = layout_top_bar_peer_pills(top_bar, 1100.0, 84.0, 76.0);
    assert_eq!(pills.pills[0].peer, PairPeer::AgentA);
    assert_eq!(pills.pills[1].peer, PairPeer::AgentB);
    assert!((pills.pills[1].rect.right() - 1100.0).abs() < 0.01);
    assert!((pills.pills[1].rect.x - pills.pills[0].rect.right() - PAIR_PILL_GAP).abs() < 0.01);
    assert!(pills.left < pills.pills[0].rect.x);
}

#[test]
fn config_pair_enabled_defaults_true_and_parses_toggle() {
    let default_cfg = winc_config::Config::default();
    assert_eq!(default_cfg.module_pair, None);

    let (parsed, problems) = winc_config::Config::parse(r#"{"pair": {"enabled": false}}"#);
    assert!(problems.is_empty(), "unexpected problems: {problems:?}");
    assert_eq!(parsed.module_pair, Some(false));
}

#[test]
fn short_quota_summary_falls_back_to_weekly_window_without_duplication() {
    let mut state = PairState::default();
    let codex_emp = super::roster::default_employees()
        .into_iter()
        .find(|e| e.harness == AgentPreset::Codex)
        .unwrap();
    state.codex_telemetry = Some(sample_codex_telemetry());

    let (text, warn, is_weekly_fallback) = state.short_quota_summary_with_kind(&codex_emp);
    assert_eq!(text, "周余 99%");
    assert!(!warn);
    assert!(is_weekly_fallback);
}

#[test]
fn legacy_agy_variant_profile_normalizes_to_base_model_and_effort() {
    let tmp = std::env::temp_dir().join(format!("winc-pair-legacy-agy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    let legacy = AgentEmployee {
        id: "legacy-agy".to_owned(),
        name: "织雾".to_owned(),
        role_title: String::new(),
        badge_index: 4,
        harness: AgentPreset::Agy,
        model: Some("gemini-4-carbon-medium".to_owned()),
        effort: None,
        service_tier: None,
        soul_markdown: "# 织雾\n".to_owned(),
    };
    save_employee(&tmp, &legacy).unwrap();

    let loaded = load_roster_existing(&tmp);
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].model.as_deref(), Some("gemini-4-carbon"));
    assert_eq!(loaded[0].effort.as_deref(), Some("medium"));

    let draft = EmployeeDraft::from_employee(&legacy);
    assert_eq!(draft.model.as_deref(), Some("gemini-4-carbon"));
    assert_eq!(draft.effort.as_deref(), Some("medium"));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn macos_title_bar_pair_button_fullscreen_and_drag_exclusion() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    // 模拟 macOS 标题栏：右侧无应用绘制的窗口控制按钮，仅左上角由系统显示红绿灯。
    app.window.controls = false;
    app.window.fullscreen = false;
    layout_for_test(&mut app, 1600.0, 900.0);

    // 1. 窗口模式下 `pair_button` 贴右端内缩 `ISLAND_MARGIN + 6 = 12px` -> x = 1560。
    assert_eq!(app.layout.controls, Rect::default());
    assert_eq!(app.layout.pair.button, Rect::new(1560.0, 12.0, 28.0, 28.0));
    assert!(!app.over_title_bar(1574.0, 26.0));
    assert!(app.caption_controls().contains(&app.layout.pair.button));

    // 2. 全屏模式下 `pair_button` 依然保留在右上角可点击（与左侧 `sidebar_button` 一致）。
    app.window.fullscreen = true;
    layout_for_test(&mut app, 1600.0, 900.0);
    assert_eq!(app.layout.pair.button, Rect::new(1560.0, 12.0, 28.0, 28.0));
    assert!(!app.over_title_bar(1574.0, 26.0));

    // 3. 活跃会话的顶栏伙伴胶囊不得触发标题栏拖动；展开右侧面板时其顶栏标签排除拖动、空白处保留拖动。
    app.window.fullscreen = false;
    let tab_id = app.pair_new_tab();
    app.pair_apply_ui_message(PairUiMessage::Started {
        task_id: tab_id,
        snapshot: Box::new(make_snapshot("feat/macos-bar", PairSessionState::Active)),
    });
    app.click_pair_panel_button();
    app.pair.panel_motion = None;
    layout_for_test(&mut app, 1600.0, 900.0);

    let pill_rect = Rect::new(1050.0, 15.0, 88.0, 22.0);
    app.pair.top_bar_pills = vec![(pill_rect, PairPeer::AgentA)];
    let header_tab_rect = Rect::new(app.layout.pair.panel.x + 8.0, 13.0, 110.0, 26.0);
    app.pair.panel_hits = vec![(header_tab_rect, PairHit::Tab(tab_id))];

    assert!(!app.over_title_bar(1090.0, 26.0));
    assert!(!app.over_title_bar(header_tab_rect.x + 20.0, 26.0));
    // 右侧结对面板顶栏空白处（标签与 `pair_button` 之间）允许触发窗口拖动。
    let empty_header_x = app.layout.pair.button.x - 24.0;
    assert!(app.over_title_bar(empty_header_x, 26.0));
    assert!(!app.pair_handle_workspace_click(
        empty_header_x,
        26.0,
        winit::event::MouseButton::Left
    ));
}

#[cfg(unix)]
#[test]
fn macos_open_file_protection_handles_symlinks_and_case_insensitivity() {
    let base = std::env::temp_dir().join(format!("winc-pair-macos-keep-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let real_dev = base.join("real-root/dev-worktree");
    let link_root = base.join("link-root");
    std::fs::create_dir_all(real_dev.join("src")).unwrap();
    std::os::unix::fs::symlink(base.join("real-root"), &link_root).unwrap();
    let real_file = real_dev.join("src/lib.rs");
    std::fs::write(&real_file, "pub fn hi() {}\n").unwrap();

    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    let mut doc = winc_editor::Document::empty(winc_editor::DocumentId(77));
    // 打开的标签路径经由符号链接（类似 macOS `/var/folders/...` 与 `/private/var/folders/...`）。
    doc.path = Some(link_root.join("dev-worktree/src/lib.rs"));
    app.editor.documents.push(doc);

    assert!(app.pair_should_keep_dev_worktree(&real_dev));
    assert!(app.pair_should_keep_dev_worktree(&link_root.join("dev-worktree")));

    #[cfg(target_os = "macos")]
    {
        let upper_dev = base.join("REAL-ROOT/DEV-WORKTREE");
        assert!(app.pair_should_keep_dev_worktree(&upper_dev));
    }

    // 活跃快照持有规范 `dev-worktree` 时，符号链接路径打开的标签也能正确算出相对路径。
    let tab_id = app.pair_new_tab();
    let mut snap = make_snapshot("feat/symlink-doc", PairSessionState::Active);
    snap.dev_worktree = real_dev.clone();
    app.pair_apply_ui_message(PairUiMessage::Started {
        task_id: tab_id,
        snapshot: Box::new(snap),
    });
    assert_eq!(app.pair_doc_rel_path(0), Some(PathBuf::from("src/lib.rs")));

    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn pair_open_file_protection_preserves_outgoing_symlink_inside_dev_worktree() {
    let base = std::env::temp_dir().join(format!(
        "winc-pair-outgoing-symlink-keep-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&base);
    let real_dev = base.join("real-root/dev-worktree");
    let link_root = base.join("link-root");
    let outside_dir = base.join("outside-target");
    std::fs::create_dir_all(&real_dev).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();
    std::fs::write(outside_dir.join("shared.rs"), "pub fn shared() {}\n").unwrap();
    std::os::unix::fs::symlink(base.join("real-root"), &link_root).unwrap();

    // 在 `dev-worktree/` 内部创建指向外部目录的符号链接。
    let outgoing_link = real_dev.join("ext-link");
    std::os::unix::fs::symlink(&outside_dir, &outgoing_link).unwrap();

    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    let tab_id = app.pair_new_tab();
    let mut snap = make_snapshot("feat/outgoing-symlink", PairSessionState::Active);
    snap.dev_worktree = real_dev.clone();
    app.pair_apply_ui_message(PairUiMessage::Started {
        task_id: tab_id,
        snapshot: Box::new(snap),
    });

    // 1. 直接打开 `dev-worktree/ext-link/shared.rs`：尽管规范路径指向外部，词法包含仍必须保护工作树。
    let mut doc = winc_editor::Document::empty(winc_editor::DocumentId(88));
    doc.path = Some(outgoing_link.join("shared.rs"));
    app.editor.documents.push(doc);
    assert!(app.pair_should_keep_dev_worktree(&real_dev));
    assert!(app.pair_should_keep_dev_worktree(&link_root.join("dev-worktree")));
    assert_eq!(
        app.pair_doc_rel_path(0),
        Some(PathBuf::from("ext-link/shared.rs"))
    );

    // 2. 经由外层符号链接根（模拟 `/var` -> `/private/var`）打开内部外指符号链接时同样必须保护。
    app.editor.documents[0].path = Some(link_root.join("dev-worktree/ext-link/shared.rs"));
    assert!(app.pair_should_keep_dev_worktree(&real_dev));
    assert_eq!(
        app.pair_doc_rel_path(0),
        Some(PathBuf::from("ext-link/shared.rs"))
    );

    // 3. 直接打开外部真实文件或经 `..` 逃逸出 `dev-worktree/` 的路径不应误保护。
    app.editor.documents[0].path = Some(outside_dir.join("shared.rs"));
    assert!(!app.pair_should_keep_dev_worktree(&real_dev));
    assert_eq!(app.pair_doc_rel_path(0), None);

    app.editor.documents[0].path = Some(real_dev.join("../outside-target/shared.rs"));
    assert!(!app.pair_should_keep_dev_worktree(&real_dev));
    assert_eq!(app.pair_doc_rel_path(0), None);

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn macos_pair_keymap_presets_bind_cmd_without_conflicts() {
    use crate::keymap::{Action, Mods, Os, Preset};

    let pair_actions = [
        Action::ShowPair,
        Action::CreatePair,
        Action::PairSendSelection,
        Action::PairFinish,
        Action::PairFollowA,
        Action::PairFollowB,
    ];
    for preset in Preset::ALL {
        let mac_table = preset.bindings(Os::Mac);
        for action in pair_actions {
            let binding = mac_table
                .iter()
                .find(|b| b.action == action)
                .unwrap_or_else(|| panic!("{preset:?} on Mac missing binding for {action:?}"));
            assert!(
                binding.first.mods.has(Mods::META),
                "{preset:?} on Mac should use Cmd for {action:?}, got {:?}",
                binding.first.mods
            );
        }
    }
}

#[test]
fn pair_shell_env_vars_forwards_configured_path_without_spawning_login_shell() {
    let shell = winc_editor::shell::Shell::with_vars(vec![
        ("PATH".into(), "/opt/homebrew/bin:/usr/bin".into()),
        ("HOME".into(), "/Users/tester".into()),
    ]);
    let vars = shell.env_vars();
    assert!(vars.contains(&("PATH".to_owned(), "/opt/homebrew/bin:/usr/bin".to_owned())));
    assert!(vars.contains(&("HOME".to_owned(), "/Users/tester".to_owned())));
}

#[test]
fn linux_csd_ssd_and_fullscreen_title_bar_and_pair_panel_header_avoid_overlap() {
    use crate::app::{WindowControl, WindowControls};
    use crate::layout::pair::{PAIR_HEADER_RIGHT_GAP, pair_panel_header_right_limit};
    use crate::theme::{BUTTON, ISLAND_MARGIN, TOP_BAR};
    use winit::event::MouseButton;

    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    let _tab_id = app.pair_new_tab();
    app.pair.panel_open = true;
    app.pair.panel_motion = None;
    app.pair.panel_width = Some(PAIR_PANEL_MIN_WIDTH);

    // 1. Linux 默认右端 CSD（Minimize / Maximize / Close 在右上角）。
    app.config.ui_native_title_bar = None;
    app.window.controls = true;
    app.window.fullscreen = false;
    app.window.buttons = WindowControls::default();
    layout_for_test(&mut app, 1280.0, 800.0);

    assert!(app.layout.controls.w > 0.0);
    assert_eq!(app.layout.controls_left.w, 0.0);
    assert!(
        (app.layout.pair.button.right() + 12.0 - app.layout.controls.x).abs() < 0.5,
        "右端 CSD 时 pair_button 应位于窗口控制按钮左侧 12px"
    );
    let header_right_csd = Rect::new(
        app.layout.pair.panel.x,
        app.layout.pair.panel.y,
        app.layout.pair.panel.w,
        TOP_BAR,
    );
    let limit_right_csd = pair_panel_header_right_limit(
        header_right_csd,
        app.layout.pair.button,
        app.layout.controls,
    );
    assert!(
        limit_right_csd <= app.layout.pair.button.x - PAIR_HEADER_RIGHT_GAP + 0.5,
        "右端 CSD 时 PairPanel 顶栏右界必须严格让出 pair_button 与 controls"
    );

    // 模拟即便存在落入右端窗口按钮区域的旧命中矩形，点击窗口关闭按钮时也绝不被 PairPanel 拦截。
    let close_rect = app
        .window_control_rects()
        .find(|(_, c)| *c == WindowControl::Close)
        .expect("close control rect")
        .0;
    app.pair.panel_hits = vec![(close_rect, PairHit::NewTab)];
    let tabs_before = app.pair.tabs.len();
    app.pointer.mouse = (
        close_rect.x + close_rect.w / 2.0,
        close_rect.y + close_rect.h / 2.0,
    );
    app.on_mouse_down(MouseButton::Left);
    assert_eq!(app.pointer.control_pressed, Some(WindowControl::Close));
    assert_eq!(
        app.pair.tabs.len(),
        tabs_before,
        "点击 CSD 窗口关闭按钮绝不能被 PairPanel 拦截为新建标签"
    );
    app.pointer.control_pressed = None;

    // 2. GNOME 左端 CSD（窗口按钮全在左侧，右端为空）。
    app.window.buttons = WindowControls {
        left: vec![
            WindowControl::Close,
            WindowControl::Maximize,
            WindowControl::Minimize,
        ],
        right: Vec::new(),
    };
    layout_for_test(&mut app, 1280.0, 800.0);
    assert!(app.layout.controls_left.w > 0.0);
    assert_eq!(app.layout.controls.w, 0.0);
    let expected_flush_right = app.layout.window.right() - ISLAND_MARGIN - 6.0 - BUTTON;
    assert!((app.layout.pair.button.x - expected_flush_right).abs() < 0.5);
    let limit_left_csd = pair_panel_header_right_limit(
        Rect::new(
            app.layout.pair.panel.x,
            app.layout.pair.panel.y,
            app.layout.pair.panel.w,
            TOP_BAR,
        ),
        app.layout.pair.button,
        app.layout.controls,
    );
    assert!(
        limit_left_csd > limit_right_csd + 80.0,
        "左侧 CSD 时 PairPanel 顶栏应释放原右端窗口按钮占据的宽度"
    );

    // 3. KDE / X11 原生 SSD（ui.titleBarStyle = native）。
    app.config.ui_native_title_bar = Some(true);
    app.sync_title_bar();
    app.window.buttons = WindowControls::default();
    layout_for_test(&mut app, 1280.0, 800.0);
    assert!(!app.window.controls);
    assert_eq!(app.layout.controls.w, 0.0);
    assert_eq!(app.layout.controls_left.w, 0.0);
    assert!((app.layout.pair.button.x - expected_flush_right).abs() < 0.5);

    // 4. Linux 全屏（隐藏 CSD 按钮，但保留右上角 pair_button）。
    app.config.ui_native_title_bar = None;
    app.sync_title_bar();
    app.window.fullscreen = true;
    layout_for_test(&mut app, 1280.0, 800.0);
    assert_eq!(app.layout.controls.w, 0.0);
    assert_eq!(app.layout.controls_left.w, 0.0);
    assert!((app.layout.pair.button.x - expected_flush_right).abs() < 0.5);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_pair_modifiers_clipboard_and_case_sensitive_worktree_protection() {
    use crate::keymap::{Action, Mods, Os, Preset};
    use winit::keyboard::{Key, ModifiersState, NamedKey};

    // 1. Linux 预设键位全部绑定 Ctrl 而非 Super/Meta。
    let pair_actions = [
        Action::ShowPair,
        Action::CreatePair,
        Action::PairSendSelection,
        Action::PairFinish,
        Action::PairFollowA,
        Action::PairFollowB,
    ];
    for preset in Preset::ALL {
        let linux_table = preset.bindings(Os::Linux);
        for action in pair_actions {
            let binding = linux_table
                .iter()
                .find(|b| b.action == action)
                .unwrap_or_else(|| panic!("{preset:?} on Linux missing binding for {action:?}"));
            assert!(
                binding.first.mods.has(Mods::CTRL) && !binding.first.mods.has(Mods::META),
                "{preset:?} on Linux should bind Ctrl (not Meta) for {action:?}, got {:?}",
                binding.first.mods
            );
        }
    }

    // 2. Linux 下 Super+Enter 不得误触发 Ctrl+Enter 提交，而应按普通换行插入；Ctrl+Enter 触发提交校验。
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    let _tab_id = app.pair_new_tab();
    app.pair.panel_open = true;
    app.pair.active_field = PairFieldId::Requirement;
    app.set_focus(crate::app::Focus::Pair);
    app.pair
        .active_tab_mut()
        .unwrap()
        .form
        .requirement
        .insert_text("line1");

    app.pointer.modifiers = ModifiersState::SUPER;
    assert!(app.pair_handle_logical_key(&Key::Named(NamedKey::Enter)));
    assert_eq!(
        app.pair.active_tab().unwrap().form.requirement.text(),
        "line1\n",
        "Linux 下 Super+Enter 不得触发提交，应正常换行"
    );
    assert!(app.pair.active_tab().unwrap().form.error.is_none());

    app.pointer.modifiers = ModifiersState::CONTROL;
    assert!(app.pair_handle_logical_key(&Key::Named(NamedKey::Enter)));
    // 无打开项目根目录时，submit_pair_create 写入 pair-no-folder 错误，证明 Ctrl+Enter 确实触发了提交。
    assert!(app.pair.active_tab().unwrap().form.error.is_some());
    app.pointer.modifiers = ModifiersState::empty();

    // 3. Pair 输入框通过 Winc 共享剪贴板（含 Linux Wayland/X11 路径）完成复制、剪切与粘贴。
    let field = app.pair.active_tab_mut().unwrap();
    field.form.requirement.set_text("hello linux wayland");
    field.form.requirement.select_all();
    app.copy_field(false);
    assert_eq!(app.clipboard.copied.as_deref(), Some("hello linux wayland"));
    app.copy_field(true);
    assert_eq!(app.pair.active_tab().unwrap().form.requirement.text(), "");
    app.clipboard.copied = Some("pasted from wayland".to_owned());
    app.paste();
    assert_eq!(
        app.pair.active_tab().unwrap().form.requirement.text(),
        "pasted from wayland"
    );

    // 4. Linux 大小写敏感工作树保护：不同大小写路径不误判为同一 dev-worktree。
    let base = std::env::temp_dir().join(format!("winc-pair-linux-case-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let real_dev = base.join("session/dev-worktree");
    std::fs::create_dir_all(real_dev.join("src")).unwrap();
    std::fs::write(real_dev.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();

    let mut doc = winc_editor::Document::empty(winc_editor::DocumentId(91));
    doc.path = Some(base.join("session/Dev-Worktree/src/lib.rs"));
    app.editor.documents.push(doc);
    assert!(
        !app.pair_should_keep_dev_worktree(&real_dev),
        "Linux 上大小写不同的路径不得误判为打开的 dev-worktree"
    );

    app.editor.documents.last_mut().unwrap().path = Some(real_dev.join("src/lib.rs"));
    assert!(app.pair_should_keep_dev_worktree(&real_dev));

    let _ = std::fs::remove_dir_all(&base);
}
