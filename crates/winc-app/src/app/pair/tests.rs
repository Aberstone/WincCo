//! `app::pair` 单元测试：
//! 1. `wincco-agent` -> `wincco-pair` 事件归一化与 `steer` 模式映射；
//! 2. Zed 风格「Follow Peer」自动跳转与手动滚动/点击/按键自动解除；
//! 3. 编辑器远端光标名牌胶囊防重叠布局（同处一行时自动水平错开）与空闲淡出；
//! 4. `winc-i18n` `zh-CN` / `en-US` 结对文案键位覆盖验证。

use std::path::PathBuf;
use std::time::{Duration, Instant};

use cpui_render::Rect;
use wincco_agent::{AgentEvent, SteerMode, ToolLocation, ToolStatus};
use wincco_pair::{PairAgentEvent, PairPeer, PeerActivityKind, PeerPresence};

use super::adapter::{AgentPreset, map_agent_event, steer_mode_for_interrupt};
use super::follow::FollowController;
use crate::layout::pair::{PEER_FLAG_GAP, PeerCaretAnchor, layout_peer_flags};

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

    // 未开启跟随时不产出跳转目标。
    assert_eq!(follow.update_presence(&[pa.clone(), pb.clone()], t0), None);

    // 开启跟随 Agent A：立刻产出第一次跳转；同一位置不重复触发。
    assert_eq!(follow.toggle(PairPeer::AgentA), Some(PairPeer::AgentA));
    assert_eq!(
        follow.update_presence(&[pa.clone(), pb.clone()], t0),
        Some((PathBuf::from("src/lib.rs"), 18))
    );
    assert_eq!(follow.update_presence(&[pa.clone(), pb.clone()], t0), None);

    // Agent A 跳转到新行时自动产出新目标。
    pa.caret = Some((42, 10));
    assert_eq!(
        follow.update_presence(&[pa.clone(), pb.clone()], t0 + Duration::from_secs(1)),
        Some((PathBuf::from("src/lib.rs"), 42))
    );

    // 切换到跟随 Agent B：立即跳转至 Agent B 的文件与行。
    assert_eq!(follow.toggle(PairPeer::AgentB), Some(PairPeer::AgentB));
    assert_eq!(
        follow.update_presence(&[pa.clone(), pb.clone()], t0 + Duration::from_secs(2)),
        Some((PathBuf::from("src/main.rs"), 5))
    );

    // 用户手动滚动/点击/按键调用 detach 后，立即脱离跟随且不再自动跳转。
    assert!(follow.detach());
    assert_eq!(follow.following(), None);
    assert!(!follow.detach());
    pb.caret = Some((99, 1));
    assert_eq!(
        follow.update_presence(&[pa.clone(), pb.clone()], t0 + Duration::from_secs(3)),
        None
    );

    // 空闲淡出：活跃时为 1.0，空闲超过宽限期后平滑降低但保持可见下限。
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

    // 同一行两枚名牌不能水平重叠，且间距至少为 PEER_FLAG_GAP。
    assert!(b.x >= a.right() + PEER_FLAG_GAP - 0.01);
    assert!(a.x >= text_rect.x && b.right() <= text_rect.right());
}

#[test]
fn pair_i18n_keys_resolve_in_both_locales() {
    // 不修改进程级全局语言状态，避免与并行执行的 `winc-app` 测试竞争。
    assert_eq!(winc_i18n::t!("pair-sidebar-tab"), "Agent 结对");
    assert_eq!(winc_i18n::t!("pair-module-name"), "Agent 结对");
    assert_eq!(winc_i18n::t!("pair-btn-create"), "创建结对");
    assert_eq!(winc_i18n::t!("pair-tab-employees"), "Agent");
    assert_eq!(winc_i18n::t!("pair-title-recruit"), "新建 Agent");
    assert_eq!(winc_i18n::t!("pair-btn-recruit"), "创建");
    assert_eq!(winc_i18n::t!("pair-section-employees"), "结对 Agent");
    assert_eq!(winc_i18n::t!("pair-dialog-select-employee"), "选择 Agent");
    assert_eq!(winc_i18n::t!("pair-btn-manage-employees"), "管理");
    assert_eq!(winc_i18n::t!("pair-emp-field-client"), "客户端");
    assert_eq!(winc_i18n::t!("pair-section-prompt"), "提示词");
    assert_eq!(winc_i18n::t!("pair-btn-remove-employee"), "移除");

    let zh = include_str!("../../../../winc-i18n/locales/zh-CN/pair.ftl");
    let en = include_str!("../../../../winc-i18n/locales/en-US/pair.ftl");
    assert!(en.contains("pair-sidebar-tab = Agent Pair"));
    assert!(en.contains("pair-module-name = Agent Pair Programming"));
    assert!(en.contains("pair-btn-create = Start Pairing"));
    assert!(en.contains("pair-tab-employees = Agents"));
    assert!(en.contains("pair-title-recruit = New Agent"));
    assert!(en.contains("pair-btn-recruit = Create"));
    assert!(en.contains("pair-section-employees = Pair Agents"));
    assert!(en.contains("pair-dialog-select-employee = Select Agent"));
    assert!(en.contains("pair-btn-manage-employees = Manage"));
    assert!(en.contains("pair-emp-field-client = Client"));
    assert!(en.contains("pair-section-prompt = Prompt"));
    assert!(en.contains("pair-btn-remove-employee = Remove"));

    // 确保所有面向用户的中英文文案值中彻底不含「员工 / 招募 / Employee / Recruit」。
    for line in zh.lines().chain(en.lines()) {
        if let Some((_, val)) = line.split_once('=') {
            assert!(
                !val.contains("员工")
                    && !val.contains("招募")
                    && !val.to_ascii_lowercase().contains("employee")
                    && !val.to_ascii_lowercase().contains("recruit"),
                "用户可见文案不应包含拟人化术语：{line}"
            );
        }
    }
}

#[test]
fn pair_state_employee_validation_names_colors_and_timeline_filter() {
    use super::{
        AgentEmployee, EmployeeDraft, PairMainPage, PairSnapshot, PairState, PairTimelineFilter,
    };
    use wincco_pair::{DualTrackState, PairSessionState, TimelineEventKind};

    let mut state = PairState {
        roster: super::roster::default_employees(),
        roster_loaded: true,
        main_page: PairMainPage::Employee,
        employee_draft: EmployeeDraft::new_recruit(None, 2),
        ..PairState::default()
    };

    // 1. 员工名称校验（空名 / 超长 / 重名 / 合法）
    assert!(state.validate_employee_draft().is_some());
    state.employee_draft.name.set_text("凌风");
    assert!(state.validate_employee_draft().is_some());
    state.employee_draft.name.set_text("林澈");
    assert!(state.validate_employee_draft().is_none());

    // 2. 活跃快照中的真实员工姓名与自定义徽章颜色索引映射
    state.snapshot = Some(PairSnapshot {
        dev_worktree: PathBuf::from("dev"),
        base_oid: "abc1234".to_owned(),
        target_branch: "feat/search".to_owned(),
        agent_a_name: "林澈".to_owned(),
        agent_a_role: String::new(),
        agent_a_badge: 4,
        agent_a_preset: AgentPreset::Codex,
        agent_a_model: Some("gpt-5.4".to_owned()),
        agent_b_name: "知夏".to_owned(),
        agent_b_role: String::new(),
        agent_b_badge: 7,
        agent_b_preset: AgentPreset::Agy,
        agent_b_model: Some("gemini-3-pro".to_owned()),
        state: PairSessionState::Active,
        dual_track: DualTrackState::default(),
        presences: [
            PeerPresence::idle(PairPeer::AgentA, "林澈"),
            PeerPresence::idle(PairPeer::AgentB, "知夏"),
        ],
        timeline: Vec::new(),
        preview: None,
    });
    assert_eq!(state.peer_display_name(PairPeer::AgentA), "林澈");
    assert_eq!(state.peer_display_name(PairPeer::AgentB), "知夏");
    assert_eq!(state.peer_badge_index(PairPeer::AgentA), 4);
    assert_eq!(state.peer_badge_index(PairPeer::AgentB), 7);

    // 3. 双轨时间线筛选
    let proposal = TimelineEventKind::ThoughtUpdate {
        intent: Some(wincco_pair::PeerIntentKind::Proposal),
    };
    state.timeline_filter = PairTimelineFilter::Thought;
    assert!(state.matches_timeline_filter(&proposal));
    assert!(
        !state.matches_timeline_filter(&TimelineEventKind::CodeEdit {
            rel_path: PathBuf::from("src/a.rs"),
        })
    );
    state.timeline_filter = PairTimelineFilter::Edit;
    assert!(state.matches_timeline_filter(&TimelineEventKind::CodeEdit {
        rel_path: PathBuf::from("src/a.rs"),
    }));
    assert!(!state.matches_timeline_filter(&proposal));

    // 4. 客户端标签对齐 Winc 原生词风
    assert_eq!(AgentPreset::Codex.client_label(), "Codex");
    assert_eq!(AgentPreset::Agy.client_label(), "Antigravity");

    // 5. 徽章缩写：中文取首字，拉丁取前 2 字母大写
    let cn = AgentEmployee {
        id: "linche".to_owned(),
        name: "林澈".to_owned(),
        role_title: String::new(),
        badge_index: 4,
        harness: AgentPreset::Codex,
        model: None,
        effort: None,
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
fn settings_modules_includes_pair_module_with_config_key() {
    use crate::layout::{Setting, SettingsPage};

    assert_eq!(Setting::PairModule.page(), SettingsPage::Modules);
    assert_eq!(Setting::PairModule.key(), Some("pair.enabled"));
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
fn pair_caption_controls_include_main_island_tabs_and_running_peer_pills() {
    use super::{PairHit, PairMainPage, PairSnapshot};
    use crate::app::App;
    use wincco_pair::{DualTrackState, PairSessionState};

    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.layout.window = Rect::new(0.0, 0.0, 1280.0, 800.0);
    app.relayout();

    // 1. 主编辑岛「发起结对」顶栏标签应列入 caption_controls，防止被 Win32 HTCAPTION 吞掉点击。
    app.pair.main_page = PairMainPage::Create;
    let tab_create = Rect::new(320.0, 13.0, 100.0, 26.0);
    let tab_agents = Rect::new(424.0, 13.0, 92.0, 26.0);
    app.pair
        .push_hit(tab_create, PairHit::OpenMainPage(PairMainPage::Create));
    app.pair
        .push_hit(tab_agents, PairHit::OpenMainPage(PairMainPage::Employee));
    let controls = app.caption_controls();
    assert!(controls.contains(&tab_create));
    assert!(controls.contains(&tab_agents));
    // 顶栏右侧空白仍可用于双击最大化与拖拽窗口。
    assert!(app.title_bar_double_click_zooms(900.0));

    // 2. 运行态下顶栏伙伴跟随胶囊也必须列入 caption_controls。
    app.pair.main_page = PairMainPage::Editor;
    app.pair.snapshot = Some(PairSnapshot {
        dev_worktree: PathBuf::from("dev"),
        base_oid: "abc1234".to_owned(),
        target_branch: "feat/test".to_owned(),
        agent_a_name: "凌风".to_owned(),
        agent_a_role: String::new(),
        agent_a_badge: 5,
        agent_a_preset: AgentPreset::Codex,
        agent_a_model: None,
        agent_b_name: "织雾".to_owned(),
        agent_b_role: String::new(),
        agent_b_badge: 4,
        agent_b_preset: AgentPreset::Agy,
        agent_b_model: None,
        state: PairSessionState::Active,
        dual_track: DualTrackState::default(),
        presences: [
            PeerPresence::idle(PairPeer::AgentA, "凌风"),
            PeerPresence::idle(PairPeer::AgentB, "织雾"),
        ],
        timeline: Vec::new(),
        preview: None,
    });
    let pill_a = Rect::new(980.0, 14.0, 72.0, 22.0);
    let pill_b = Rect::new(1058.0, 14.0, 72.0, 22.0);
    app.pair.top_bar_pills = vec![(pill_a, PairPeer::AgentA), (pill_b, PairPeer::AgentB)];
    let live_controls = app.caption_controls();
    assert!(live_controls.contains(&pill_a));
    assert!(live_controls.contains(&pill_b));
}

#[test]
fn pair_cursor_icon_and_hover_redraw_work_on_main_island_and_modals() {
    use super::{PairFieldId, PairHit, PairMainPage, PairModal};
    use crate::app::App;
    use winit::window::CursorIcon;

    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.layout.window = Rect::new(0.0, 0.0, 1280.0, 800.0);
    app.layout.top_bar = Rect::new(303.0, 6.0, 971.0, 40.0);
    app.layout.editor = Rect::new(303.0, 46.0, 971.0, 728.0);
    app.pair.main_page = PairMainPage::Create;
    app.pointer.cursor_inside = true;

    let field_rect = Rect::new(360.0, 120.0, 400.0, 110.0);
    let btn_rect = Rect::new(660.0, 520.0, 100.0, 30.0);
    app.pair
        .push_hit(field_rect, PairHit::Field(PairFieldId::Requirement));
    app.pair.push_hit(btn_rect, PairHit::SubmitCreate);

    // 输入框显示 Text，按钮与主岛空白区域显示 Default（绝不能错误显示 I-beam）。
    assert_eq!(app.pair_cursor_icon(400.0, 150.0), Some(CursorIcon::Text));
    assert_eq!(
        app.pair_cursor_icon(700.0, 535.0),
        Some(CursorIcon::Default)
    );
    assert_eq!(
        app.pair_cursor_icon(500.0, 350.0),
        Some(CursorIcon::Default)
    );

    // 鼠标移入按钮时立即触发重绘，移出按钮时也立即触发重绘。
    app.frame.dirty = false;
    app.pair_on_mouse_move(500.0, 350.0, 700.0, 535.0);
    assert!(app.frame.dirty);

    app.frame.dirty = false;
    app.pair_on_mouse_move(700.0, 535.0, 500.0, 350.0);
    assert!(app.frame.dirty);

    // 模态框打开时非输入框区域返回 Default。
    app.pair.modal = Some(PairModal::ModelPicker);
    assert_eq!(
        app.pair_cursor_icon(500.0, 350.0),
        Some(CursorIcon::Default)
    );
}

#[test]
fn pair_cancel_employee_restores_draft_and_closes_agent_page() {
    use super::{EmployeeDraft, PairHit, PairMainPage, PairSnapshot};
    use crate::app::App;
    use wincco_pair::{DualTrackState, PairSessionState};

    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.pair.roster = super::roster::default_employees();
    app.pair.roster_loaded = true;
    let first = app.pair.roster[0].clone();
    app.pair.employee_draft = EmployeeDraft::from_employee(&first);
    app.pair.employee_draft.name.set_text("临时改名");
    app.pair.main_page = PairMainPage::Employee;

    // 空闲态点击取消：恢复原名称并关闭 Agent 配置页回到「发起结对」。
    app.execute_pair_hit(PairHit::CancelEmployee, 0.0, 0.0);
    assert_eq!(app.pair.main_page, PairMainPage::Create);
    assert_eq!(app.pair.employee_draft.name.text(), first.name);

    // 存在活跃结对会话时点击取消：关闭 Agent 配置页返回实时代码编辑器。
    app.pair.snapshot = Some(PairSnapshot {
        dev_worktree: PathBuf::from("dev"),
        base_oid: "abc1234".to_owned(),
        target_branch: "feat/test".to_owned(),
        agent_a_name: "凌风".to_owned(),
        agent_a_role: String::new(),
        agent_a_badge: 5,
        agent_a_preset: AgentPreset::Codex,
        agent_a_model: None,
        agent_b_name: "织雾".to_owned(),
        agent_b_role: String::new(),
        agent_b_badge: 4,
        agent_b_preset: AgentPreset::Agy,
        agent_b_model: None,
        state: PairSessionState::Active,
        dual_track: DualTrackState::default(),
        presences: [
            PeerPresence::idle(PairPeer::AgentA, "凌风"),
            PeerPresence::idle(PairPeer::AgentB, "织雾"),
        ],
        timeline: Vec::new(),
        preview: None,
    });
    app.pair.main_page = PairMainPage::Employee;
    app.execute_pair_hit(PairHit::CancelEmployee, 0.0, 0.0);
    assert_eq!(app.pair.main_page, PairMainPage::Editor);
}

#[test]
fn short_quota_summary_falls_back_to_weekly_window_without_duplication() {
    use super::PairState;
    use wincco_agent::{AgentKind, HarnessTelemetry, QuotaWindow};

    let mut state = PairState::default();
    let codex_emp = super::roster::default_employees()
        .into_iter()
        .find(|e| e.harness == AgentPreset::Codex)
        .unwrap();

    // 仅含周窗口（无 5h 窗口）的 Codex 订阅：侧栏应回退显示「周余 99%」，且标记为回退防止双份重复。
    state.codex_telemetry = Some(HarnessTelemetry {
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
        models: Vec::new(),
        error: None,
    });

    let (text, warn, is_weekly_fallback) = state.short_quota_summary_with_kind(&codex_emp);
    assert_eq!(text, "周余 99%");
    assert!(!warn);
    assert!(is_weekly_fallback);
}

#[test]
fn client_model_effort_pickers_open_dropdowns_and_align_native_efforts() {
    use super::{PairHit, PairMainPage, PairModal, PairState};
    use crate::app::App;
    use wincco_agent::{AgentKind, DiscoveredModel, HarnessTelemetry};

    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.pair.main_page = PairMainPage::Employee;
    app.pair.employee_draft.harness = AgentPreset::Codex;
    app.pair.employee_draft.model = Some("gpt-6.3-astra".to_owned());
    app.pair.employee_draft.effort = Some("ultra".to_owned());

    app.pair.codex_telemetry = Some(HarnessTelemetry {
        kind: AgentKind::Codex,
        installed: true,
        signed_in: true,
        version: Some("0.1.0".to_owned()),
        plan_label: Some("ChatGPT Pro".to_owned()),
        account_email: None,
        credits_label: None,
        quotas: Vec::new(),
        models: vec![DiscoveredModel {
            id: "gpt-6.3-astra".to_owned(),
            display_name: "GPT-6.3-Astra".to_owned(),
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
        }],
        error: None,
    });
    app.pair.agy_telemetry = Some(HarnessTelemetry {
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
                default_effort: Some("high".to_owned()),
                supported_efforts: vec![
                    "low".into(),
                    "medium".into(),
                    "high".into(),
                    "xhigh".into(),
                ],
            },
            DiscoveredModel {
                id: "gemini-4-carbon".to_owned(),
                display_name: "Gemini 4 Carbon".to_owned(),
                default_effort: Some("medium".to_owned()),
                supported_efforts: vec!["low".into(), "medium".into(), "high".into()],
            },
            DiscoveredModel {
                id: "gemini-pro-orchestrator-neon".to_owned(),
                display_name: "Orchestrator (Neon)".to_owned(),
                default_effort: None,
                supported_efforts: Vec::new(),
            },
        ],
        error: None,
    });

    // 1. 点击「客户端」「模型」「推理强度」三行均打开下拉菜单，绝不直接盲切草稿值。
    app.execute_pair_hit(PairHit::OpenClientPicker, 0.0, 0.0);
    assert_eq!(app.pair.modal, Some(PairModal::ClientPicker));
    assert_eq!(app.pair.employee_draft.harness, AgentPreset::Codex);

    app.execute_pair_hit(PairHit::OpenModelPicker, 0.0, 0.0);
    assert_eq!(app.pair.modal, Some(PairModal::ModelPicker));
    assert_eq!(
        app.pair.employee_draft.model.as_deref(),
        Some("gpt-6.3-astra")
    );

    app.execute_pair_hit(PairHit::OpenEffortPicker, 0.0, 0.0);
    assert_eq!(app.pair.modal, Some(PairModal::EffortPicker));
    assert_eq!(app.pair.employee_draft.effort.as_deref(), Some("ultra"));

    // 2. 推理强度标签严格保持客户端原生英文原词，绝不翻译为中文。
    assert_eq!(PairState::effort_label(Some("low")), "low");
    assert_eq!(PairState::effort_label(Some("medium")), "medium");
    assert_eq!(PairState::effort_label(Some("high")), "high");
    assert_eq!(PairState::effort_label(Some("xhigh")), "xhigh");
    assert_eq!(PairState::effort_label(Some("ultra")), "ultra");
    assert_eq!(PairState::effort_label(Some("persistent")), "persistent");
    assert_eq!(PairState::effort_label(None), "default");

    // 3. 切换客户端为 Antigravity：自动切到默认基础模型（Gemini 4 Neon）并对齐其默认强度（high）。
    app.execute_pair_hit(PairHit::PickClient(AgentPreset::Agy), 0.0, 0.0);
    assert_eq!(app.pair.modal, None);
    assert_eq!(app.pair.employee_draft.harness, AgentPreset::Agy);
    assert_eq!(
        app.pair.employee_draft.model.as_deref(),
        Some("gemini-4-neon")
    );
    assert_eq!(app.pair.employee_draft.effort.as_deref(), Some("high"));

    // 选中 xhigh 后切换到不支持 xhigh 的 Gemini 4 Carbon：自动回落到 Carbon 的默认强度 medium。
    app.execute_pair_hit(PairHit::PickEffort(Some("xhigh".to_owned())), 0.0, 0.0);
    assert_eq!(app.pair.employee_draft.effort.as_deref(), Some("xhigh"));
    app.execute_pair_hit(
        PairHit::PickModel(Some("gemini-4-carbon".to_owned())),
        0.0,
        0.0,
    );
    assert_eq!(
        app.pair.employee_draft.model.as_deref(),
        Some("gemini-4-carbon")
    );
    assert_eq!(app.pair.employee_draft.effort.as_deref(), Some("medium"));

    // 切换到无独立思考强度变体的 Orchestrator (Neon)：effort 自动归为 None（仅显示 default）。
    app.execute_pair_hit(
        PairHit::PickModel(Some("gemini-pro-orchestrator-neon".to_owned())),
        0.0,
        0.0,
    );
    assert_eq!(app.pair.employee_draft.effort, None);
    assert_eq!(
        app.pair
            .effort_options_for(AgentPreset::Agy, Some("gemini-pro-orchestrator-neon")),
        vec![None]
    );
}

#[test]
fn legacy_agy_variant_profile_normalizes_to_base_model_and_effort() {
    use super::EmployeeDraft;
    use super::roster::{AgentEmployee, load_roster_existing, save_employee};

    let tmp = std::env::temp_dir().join(format!("winc-pair-legacy-agy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    // 模拟旧版持久化档案：Agy 模型字段带有 `-medium` 后缀且 `effort` 为空。
    let legacy = AgentEmployee {
        id: "legacy-agy".to_owned(),
        name: "织雾".to_owned(),
        role_title: String::new(),
        badge_index: 4,
        harness: AgentPreset::Agy,
        model: Some("gemini-4-carbon-medium".to_owned()),
        effort: None,
        soul_markdown: "# 织雾\n".to_owned(),
    };
    save_employee(&tmp, &legacy).unwrap();

    let loaded = load_roster_existing(&tmp);
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].model.as_deref(), Some("gemini-4-carbon"));
    assert_eq!(loaded[0].effort.as_deref(), Some("medium"));

    // 打开编辑草稿时同样自动归一化。
    let draft = EmployeeDraft::from_employee(&legacy);
    assert_eq!(draft.model.as_deref(), Some("gemini-4-carbon"));
    assert_eq!(draft.effort.as_deref(), Some("medium"));

    let _ = std::fs::remove_dir_all(&tmp);
}
