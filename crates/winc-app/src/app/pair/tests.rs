//! `app::pair` 单元测试（V3 统一交互体系）：
//! 1. `wincco-agent` -> `wincco-pair` 事件归一化、`steer` 模式映射与 Codex `service_tier` 透传；
//! 2. Zed 风格「Follow Peer」自动跳转与手动滚动/点击/按键自动解除；
//! 3. 编辑器远端光标名牌胶囊防重叠布局与顶栏伙伴胶囊排布；
//! 4. 底部停靠多标签 `PairPanel` 几何排布（`GitPanel` + `PairPanel` 共存、拖动调高、双击复位、单拥有者全屏）；
//! 5. 多标签切换、`×` 仅关闭当前任务（运行中弹确认框）、`⤓` 隐藏保留会话与状态栏重新唤起；
//! 6. `设置 › Agent 结对` 可见性、严格 Z 序输入优先级（即使面板最大化时也不吞 Settings 点击/滚轮）；
//! 7. 统一自定义下拉菜单（客户端 / 模型 / 推理强度 / 速度）与 Codex `Fast` 持久化及模型/客户端自动收敛；
//! 8. 订阅与用量刷新动画状态管理（启动旋转、成功/失败即时归零）与零拟人化中英文文案验证。

use std::path::PathBuf;
use std::time::{Duration, Instant};

use cpui_render::Rect;
use wincco_agent::{
    AgentEvent, AgentKind, DiscoveredModel, HarnessTelemetry, QuotaWindow, ServiceTierOption,
    SteerMode, ToolLocation, ToolStatus,
};
use wincco_pair::{
    DeliveredBranch, DualTrackState, PairAgentEvent, PairPeer, PairSessionState, PeerActivityKind,
    PeerPresence, TimelineEventKind,
};
use winit::event::MouseButton;
use winit::window::CursorIcon;

use super::adapter::{
    AgentPreset, build_session_config, map_agent_event, steer_mode_for_interrupt,
};
use super::follow::FollowController;
use super::panel::{PAIR_PANEL_DEFAULT_HEIGHT, PAIR_PANEL_MIN_HEIGHT, PairTaskStage};
use super::roster::{AgentEmployee, load_roster_existing, save_employee};
use super::{
    EmployeeDraft, PairFieldId, PairHit, PairModal, PairSnapshot, PairState, PairTimelineFilter,
    PairUiMessage, SettingsAgentView,
};
use crate::app::App;
use crate::layout::pair::{PEER_FLAG_GAP, PeerCaretAnchor, layout_peer_flags};
use crate::layout::{Layout, Modules, Setting, SettingsPage};

fn layout_for_test(app: &mut App, w: f32, h: f32) {
    app.layout = Layout::compute(w, h, 240.0, 0.0, (0.0, 0.0), 0, 48.0, 28.0, 0.0);
    app.place_git_panel();
    app.place_pair_panel();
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
        map_agent_event(AgentEvent::ToolActivity {
            id: "tool-2".to_owned(),
            title: "Read src/main.rs".to_owned(),
            kind: Some("read".to_owned()),
            status: ToolStatus::Running,
            locations: Vec::new(),
        }),
        Some(PairAgentEvent::ToolActivity {
            id: "tool-2".to_owned(),
            title: "Read src/main.rs".to_owned(),
            finished: false,
            file_locations: Vec::new(),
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
    pb.caret = Some((99, 1));
    assert_eq!(
        follow.update_presence(&[pa.clone(), pb.clone()], t0 + Duration::from_secs(3)),
        None
    );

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
fn pair_i18n_keys_resolve_and_have_zero_anthropomorphic_terms() {
    assert_eq!(winc_i18n::t!("pair-sidebar-tab"), "Agent 结对");
    assert_eq!(winc_i18n::t!("pair-module-name"), "Agent 结对");
    assert_eq!(winc_i18n::t!("pair-btn-create"), "创建结对");
    assert_eq!(winc_i18n::t!("pair-section-employees"), "结对 Agent");
    assert_eq!(winc_i18n::t!("pair-title-recruit"), "新建 Agent");
    assert_eq!(winc_i18n::t!("pair-btn-save"), "保存");
    assert_eq!(winc_i18n::t!("pair-emp-field-client"), "客户端");
    assert_eq!(winc_i18n::t!("pair-emp-field-speed"), "速度");
    assert_eq!(winc_i18n::t!("pair-btn-remove-employee"), "移除");

    let zh = include_str!("../../../../winc-i18n/locales/zh-CN/pair.ftl");
    let en = include_str!("../../../../winc-i18n/locales/en-US/pair.ftl");
    assert!(en.contains("pair-sidebar-tab = Agent Pair"));
    assert!(en.contains("pair-module-name = Agent Pair Programming"));
    assert!(en.contains("pair-btn-create = Start Pair"));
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
    state.tabs.push(super::panel::PairTaskTab::new_draft(
        1,
        1,
        ("a".into(), AgentPreset::Codex),
        ("b".into(), AgentPreset::Agy),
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

    assert_eq!(AgentPreset::Codex.client_label(), "Codex");
    assert_eq!(AgentPreset::Agy.client_label(), "Antigravity");

    let cn = AgentEmployee {
        id: "linche".to_owned(),
        name: "林澈".to_owned(),
        role_title: String::new(),
        badge_index: 4,
        harness: AgentPreset::Codex,
        model: None,
        effort: None,
        service_tier: None,
        soul_markdown: String::new(),
    };
    let en_emp = AgentEmployee {
        name: "Astra".to_owned(),
        ..cn.clone()
    };
    assert_eq!(cn.initial(), "林");
    assert_eq!(en_emp.initial(), "AS");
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
        pair: false,
    })
    .collect();
    assert!(!pair_off.contains(&SettingsPage::Pair));
}

#[test]
fn multi_tab_lifecycle_close_vs_hide_and_status_bar_reopen() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.layout.window = Rect::new(0.0, 0.0, 1280.0, 800.0);

    // 1. 首次点击状态栏按钮打开面板并自动创建第 1 张「新建结对」草稿标签。
    app.click_pair_panel_button();
    assert!(app.pair.panel_open);
    assert_eq!(app.pair.tabs.len(), 1);
    let tab1 = app.pair.tabs[0].id;
    assert_eq!(app.pair.active_tab_id, tab1);
    assert_eq!(app.pair.tabs[0].stage(), PairTaskStage::Create);

    // 2. 点击 `+` 新增第二张草稿标签，切换标签各自保留独立内容。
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
    assert_eq!(app.pair.active_tab_id, tab1);
    assert_eq!(app.pair.active_tab().unwrap().tab_title(), "feat/auth");
    assert!(app.pair.has_active_session());

    // 3. 面板 `⤓` 隐藏：完整保留全部标签与活跃会话，不中止后台运行。
    app.hide_pair_panel();
    assert!(!app.pair.panel_open);
    assert_eq!(app.pair.tabs.len(), 2);
    assert!(app.pair.has_active_session());

    // 再次点击状态栏按钮：恢复面板且仍停留在先前标签与草稿。
    app.click_pair_panel_button();
    assert!(app.pair.panel_open);
    assert_eq!(app.pair.tabs.len(), 2);
    assert_eq!(
        app.pair.tab_by_id(tab2).unwrap().form.requirement.text(),
        "修复搜索高亮"
    );

    // 4. 标签 `×` 关闭草稿标签：直接关闭，不影响运行中的 tab1。
    app.pair_request_close_tab(tab2);
    assert_eq!(app.pair.modal, None);
    assert_eq!(app.pair.tabs.len(), 1);
    assert_eq!(app.pair.active_tab_id, tab1);

    // 5. 标签 `×` 关闭运行中标签：弹出 `ConfirmCloseTab` 确认框，未确认前保留会话。
    app.pair_request_close_tab(tab1);
    assert_eq!(
        app.pair.modal,
        Some(PairModal::ConfirmCloseTab {
            task_id: tab1,
            branch: "feat/auth".to_owned(),
        })
    );
    assert_eq!(app.pair.tabs.len(), 1);

    // 确认关闭最后一张标签：移除标签并收起面板。
    app.pair_confirm_close_tab(tab1);
    assert_eq!(app.pair.modal, None);
    assert!(app.pair.tabs.is_empty());
    assert!(!app.pair.panel_open);

    // 关闭完最后一张标签后再次点击状态栏按钮：自动新建一份空白草稿并打开面板。
    app.click_pair_panel_button();
    assert!(app.pair.panel_open);
    assert_eq!(app.pair.tabs.len(), 1);
    assert_eq!(app.pair.tabs[0].stage(), PairTaskStage::Create);

    // 已交付标签点击 `×` 也应直接关闭，不弹确认框。
    let tab3 = app.pair.tabs[0].id;
    app.pair.tab_by_id_mut(tab3).unwrap().delivered = Some(DeliveredBranch {
        repo_root: PathBuf::from("repo"),
        target_branch: "feat/done".to_owned(),
        base_oid: "1111111".to_owned(),
        commit_oid: "2222222".to_owned(),
        commit_message: "feat: done".to_owned(),
    });
    app.pair_request_close_tab(tab3);
    assert_eq!(app.pair.modal, None);
    assert!(app.pair.tabs.is_empty());
    assert!(!app.pair.panel_open);
}

#[test]
fn pair_panel_placement_coexistence_drag_reset_and_exclusive_maximize() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.layout.window = Rect::new(0.0, 0.0, 1280.0, 820.0);
    app.click_pair_panel_button();
    // 跳过展开过渡动画直接测试稳态几何。
    app.pair.panel_motion = None;
    layout_for_test(&mut app, 1280.0, 820.0);

    assert!((app.layout.pair_panel.h - PAIR_PANEL_DEFAULT_HEIGHT).abs() < 1.0);
    assert!(app.layout.editor.h >= crate::app::terminal::EDITOR_MIN);
    assert!(app.layout.pair_divider.h > 0.0);

    // 拖动调高 & 双击复位。
    app.drag_pair_panel(220.0);
    layout_for_test(&mut app, 1280.0, 820.0);
    assert!(app.pair.panel_height.unwrap() >= PAIR_PANEL_MIN_HEIGHT);
    assert!(app.layout.editor.h >= crate::app::terminal::EDITOR_MIN);

    app.reset_pair_panel_height();
    assert_eq!(app.pair.panel_height, None);
    layout_for_test(&mut app, 1280.0, 820.0);
    assert!((app.layout.pair_panel.h - PAIR_PANEL_DEFAULT_HEIGHT).abs() < 1.0);

    // 与 Git 面板共存：两者均可见且编辑区始终保留 >= 120px。
    app.git.panel.open = true;
    app.git.panel.docked = true;
    app.git
        .panel
        .docs
        .push(winc_editor::Document::empty(winc_editor::DocumentId(999)));
    app.git.panel.motion = None;
    layout_for_test(&mut app, 1280.0, 820.0);
    assert!(app.layout.git_panel.h >= 120.0);
    assert!(app.layout.pair_panel.h >= PAIR_PANEL_MIN_HEIGHT);
    assert!(app.layout.editor.h >= crate::app::terminal::EDITOR_MIN);
    assert!(app.layout.pair_panel.y >= app.layout.editor.bottom());
    assert!(app.layout.git_panel.y >= app.layout.pair_panel.bottom());

    // 单拥有者最大化互斥：`toggle_pair_panel_full` 与 `toggle_git_panel_full` 互斥。
    app.toggle_pair_panel_full();
    assert!(app.pair.panel_full);
    assert!(!app.git.panel.full);

    app.toggle_git_panel_full();
    assert!(app.git.panel.full);
    assert!(!app.pair.panel_full);
}

#[test]
fn settings_z_order_beats_maximized_pair_panel_on_click_and_wheel() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.layout.window = Rect::new(0.0, 0.0, 1280.0, 800.0);
    app.click_pair_panel_button();
    app.pair.panel_motion = None;
    app.toggle_pair_panel_full();
    layout_for_test(&mut app, 1280.0, 800.0);

    // 在底栏面板层记录一个覆盖窗口中心的热区，同时打开设置面板（设置卡位于窗口正中）。
    let center_rect = Rect::new(400.0, 200.0, 200.0, 40.0);
    app.pair.push_panel_hit(center_rect, PairHit::NewTab);
    let initial_tabs = app.pair.tabs.len();

    app.settings.open = true;
    app.settings.selected = Setting::PairSettings;
    layout_for_test(&mut app, 1280.0, 800.0);

    // 1. 设置开启时，在设置卡内滚动滚轮不得被 PairPanel 截获（无设置下拉打开时返回 false，交由设置滚轮处理）。
    assert!(!app.pair_handle_wheel(500.0, 220.0, -30.0));

    // 2. 设置开启时点击设置卡覆盖区域：绝不能触发背后最大化 PairPanel 的 `NewTab`！
    app.pointer.mouse = (500.0, 220.0);
    app.on_mouse_down(MouseButton::Left);
    assert_eq!(app.pair.tabs.len(), initial_tabs);

    // 3. 设置页自有下拉菜单在设置层之上：点击设置下拉项时能正常命中并关闭下拉。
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

    // 1. 支持 Fast 的 Codex 模型返回非空 service_tiers；点击速度下拉并选择 Fast (`priority`)。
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
    assert_eq!(app.pair.modal, None);
    assert_eq!(
        app.pair.employee_draft.service_tier.as_deref(),
        Some("priority")
    );

    // 2. 摘要文案正确拼接 `Codex · GPT-6.3-Astra · max · Fast`。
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

    // 3. `build_session_config` 将 Codex 的 `service_tier` 透传给 `wincco_agent::SessionConfig`，而 Agy 始终为 `None`。
    let codex_cfg = build_session_config(&emp, PathBuf::from("a"), None);
    assert_eq!(codex_cfg.service_tier.as_deref(), Some("priority"));
    let agy_emp = AgentEmployee {
        harness: AgentPreset::Agy,
        ..emp.clone()
    };
    let agy_cfg = build_session_config(&agy_emp, PathBuf::from("b"), None);
    assert_eq!(agy_cfg.service_tier, None);

    // 4. `profile.json` 持久化往返保留 `service_tier`。
    let tmp = std::env::temp_dir().join(format!("winc-pair-fast-tier-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    save_employee(&tmp, &emp).unwrap();
    let loaded = load_roster_existing(&tmp);
    assert_eq!(loaded[0].service_tier.as_deref(), Some("priority"));
    let _ = std::fs::remove_dir_all(&tmp);

    // 5. 切到不支持 Fast 的 Codex 模型或切到 Antigravity 时，`service_tier` 自动清零。
    app.execute_pair_hit(
        PairHit::PickModel(Some("gpt-5.4-mini".to_owned())),
        0.0,
        0.0,
    );
    assert_eq!(app.pair.employee_draft.service_tier, None);

    app.execute_pair_hit(
        PairHit::PickModel(Some("gpt-6.3-astra".to_owned())),
        0.0,
        0.0,
    );
    app.execute_pair_hit(
        PairHit::PickServiceTier(Some("priority".to_owned())),
        0.0,
        0.0,
    );
    assert_eq!(
        app.pair.employee_draft.service_tier.as_deref(),
        Some("priority")
    );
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

    // 设置页未打开时，后台刷新不应触发 60fps 空转重绘；打开「设置 › Agent 结对」后立即进入旋转动画。
    app.pair.codex_refresh_started = Some(Instant::now() - Duration::from_millis(200));
    assert!(app.pair.is_telemetry_loading(Some(AgentPreset::Codex)));
    assert!(app.pair.refresh_turn(Some(AgentPreset::Codex)).unwrap() > 0.0);
    assert!(!app.pair_animating());

    app.settings.open = true;
    app.settings.selected = Setting::PairSettings;
    assert!(app.pair_animating());

    // 收到 TelemetryReady 回执：同帧清零加载态并停止动画。
    app.pair_apply_ui_message(PairUiMessage::TelemetryReady {
        codex: Some(Box::new(sample_codex_telemetry())),
        agy: None,
    });
    assert!(!app.pair.is_telemetry_loading(Some(AgentPreset::Codex)));
    assert_eq!(app.pair.refresh_turn(Some(AgentPreset::Codex)), None);
    assert!(!app.pair_animating());

    // 启动 Agy 刷新后模拟超时/失败回执：同样立刻归零，绝不卡死旋转。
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
fn pair_cursor_icon_and_hover_redraw_work_on_panel_and_dropdowns() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.layout.window = Rect::new(0.0, 0.0, 1280.0, 800.0);
    app.click_pair_panel_button();
    app.pair.panel_motion = None;
    layout_for_test(&mut app, 1280.0, 800.0);
    app.pointer.cursor_inside = true;

    let panel = app.layout.pair_panel;
    let field_rect = Rect::new(panel.x + 20.0, panel.y + 60.0, 300.0, 80.0);
    let btn_rect = Rect::new(panel.right() - 120.0, panel.bottom() - 36.0, 100.0, 28.0);
    app.pair
        .push_panel_hit(field_rect, PairHit::Field(PairFieldId::Requirement));
    app.pair.push_panel_hit(btn_rect, PairHit::SubmitCreate);

    assert_eq!(
        app.pair_cursor_icon(field_rect.x + 10.0, field_rect.y + 10.0),
        Some(CursorIcon::Text)
    );
    assert_eq!(
        app.pair_cursor_icon(btn_rect.x + 10.0, btn_rect.y + 10.0),
        Some(CursorIcon::Default)
    );
    assert_eq!(
        app.pair_cursor_icon(panel.x + 500.0, panel.y + 100.0),
        Some(CursorIcon::Default)
    );

    app.frame.dirty = false;
    app.pair_on_mouse_move(
        panel.x + 500.0,
        panel.y + 100.0,
        btn_rect.x + 10.0,
        btn_rect.y + 10.0,
    );
    assert!(app.frame.dirty);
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
