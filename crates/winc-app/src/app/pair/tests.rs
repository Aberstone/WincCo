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
    assert_eq!(winc_i18n::t!("pair-btn-create"), "创建 Agent 结对");

    let en = include_str!("../../../../winc-i18n/locales/en-US/pair.ftl");
    assert!(en.contains("pair-sidebar-tab = Agent Pair"));
    assert!(en.contains("pair-module-name = Agent Pair Programming"));
    assert!(en.contains("pair-btn-create = Start Agent Pairing"));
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
