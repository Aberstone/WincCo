//! Agent 结对长会话时间线性能与正确性单元测试：
//! 1. 增量缓存命中：追加与滚动期间历史条目 `0..cached_len` 零重复测宽；
//! 2. 宽度或字号变化时触发全量重建，重建后恢复零重复测宽；
//! 3. 基于 `crate::layout::wrap_text` 的零拷贝字节区间折行（空串、空段落、`\r\n`、长词、中英混排）；
//! 4. `All` / `Thought` / `Edit` 三筛选视图独立前缀和、未读去重与切换一致性；
//! 5. `PairUiMessage::Updated` 增量传输、重复 `seq` 保护、连续增量合并与 `FinishReady`/`Resumed` 缓存复用；
//! 6. 粘底跟随、暂停 `anchor_seq` + `anchor_offset` 稳定恢复、`unread` 与跳转最新；
//! 7. 5,000+ 条目长历史上的 `O(log N + V)` 视口窗口裁剪与 `O(log N)` 锚点查询。

use std::path::PathBuf;

use cpui_render::Rect;
use wincco_pair::{
    DualTrackState, JumpLocation, PairPeer, PairSessionState, PeerPresence, TimelineActor,
    TimelineEntry, TimelineEventKind, TrackKind,
};

use super::adapter::AgentPreset;
use super::runtime::coalesce_ui_messages;
use super::timeline::{
    TIMELINE_PAD_Y, TimelineLayoutCache, timeline_row_height, wrap_content_ranges,
};
use super::{PairHit, PairSessionDelta, PairSnapshot, PairTimelineFilter, PairUiMessage};
use crate::app::App;

fn make_snapshot(branch: &str, state: PairSessionState) -> PairSnapshot {
    PairSnapshot {
        dev_worktree: PathBuf::from("/tmp/wincco-timeline-test/dev-worktree"),
        base_oid: "0123456789abcdef".to_owned(),
        target_branch: branch.to_owned(),
        agent_a_name: "架构师".to_owned(),
        agent_a_badge: 0,
        agent_a_preset: AgentPreset::Codex,
        agent_b_name: "实现师".to_owned(),
        agent_b_badge: 3,
        agent_b_preset: AgentPreset::Agy,
        state,
        dual_track: DualTrackState::default(),
        presences: [
            PeerPresence::idle(PairPeer::AgentA, "架构师"),
            PeerPresence::idle(PairPeer::AgentB, "实现师"),
        ],
        timeline: Vec::new(),
        preview: None,
    }
}

fn make_entry(
    seq: u64,
    kind: TimelineEventKind,
    content: &str,
    jump_target: Option<JumpLocation>,
) -> TimelineEntry {
    let track = match kind {
        TimelineEventKind::CodeEdit { .. } | TimelineEventKind::ToolCall { .. } => TrackKind::Edit,
        _ => TrackKind::Thought,
    };
    TimelineEntry {
        seq,
        timestamp_ms: 1_700_000_000_000 + seq,
        track,
        actor: if seq.is_multiple_of(2) {
            TimelineActor::Peer(PairPeer::AgentB)
        } else {
            TimelineActor::Peer(PairPeer::AgentA)
        },
        kind,
        content: content.to_owned(),
        jump_target,
    }
}

fn mono_measure(text: &str) -> f32 {
    text.chars().count() as f32 * 8.0
}

#[test]
fn wrap_content_ranges_preserves_zero_copy_slices_across_edge_cases() {
    // 1. 空字符串与仅换行符：至少产生一行且区间合法。
    let empty_ranges = wrap_content_ranges("", 120.0, mono_measure);
    assert_eq!(empty_ranges, vec![0..0]);

    let blank_para = "first\n\nsecond\r\nthird";
    let ranges = wrap_content_ranges(blank_para, 200.0, mono_measure);
    let slices: Vec<&str> = ranges.iter().map(|r| &blank_para[r.clone()]).collect();
    assert_eq!(slices, vec!["first", "", "second", "third"]);

    // 2. 长英文词与中英文标点混排：每个切片均是 `content` 原位子串且不越界。
    let mixed = "优化 Agent Pair 时间线：supercalifragilisticexpialidocious 与「中文」标点。";
    let width = 10.0 * 8.0; // 每行最多 10 个等宽字符
    let wrapped = wrap_content_ranges(mixed, width, mono_measure);
    assert!(wrapped.len() >= 5);
    for r in &wrapped {
        let slice = &mixed[r.clone()];
        assert!(
            mono_measure(slice) <= width + 0.01 || slice.chars().count() == 1,
            "wrapped slice `{slice}` exceeded width {width}"
        );
    }
}

#[test]
fn cache_never_remeasures_historical_entries_on_append_or_scroll_and_rebuilds_on_resize() {
    let mut cache = TimelineLayoutCache::default();
    let mut entries: Vec<TimelineEntry> = (1..=100_u64)
        .map(|seq| {
            let kind = if seq.is_multiple_of(3) {
                TimelineEventKind::CodeEdit {
                    rel_path: PathBuf::from(format!("src/mod_{seq}.rs")),
                }
            } else {
                TimelineEventKind::ThoughtUpdate { intent: None }
            };
            let jump = seq.is_multiple_of(3).then(|| JumpLocation {
                rel_path: PathBuf::from(format!("src/mod_{seq}.rs")),
                line: seq as usize,
            });
            make_entry(
                seq,
                kind,
                &format!("Entry {seq}: incremental layout test payload"),
                jump,
            )
        })
        .collect();

    // 首次全量同步：测量 100 条。
    let mut measure_calls = 0usize;
    let newly = cache.sync(&entries, 240.0, 13.0, |s| {
        measure_calls += 1;
        mono_measure(s)
    });
    assert_eq!(newly, 100);
    assert_eq!(cache.cached_len(), 100);
    assert!(measure_calls > 0);
    assert_eq!(
        cache.entry(2).unwrap().jump_label.as_deref(),
        Some("src/mod_3.rs:3")
    );

    // 稳态滚动 / 悬停 / 输入（条目、宽度、字号均未变）：0 次测量！
    measure_calls = 0;
    let newly = cache.sync(&entries, 240.0, 13.0, |s| {
        measure_calls += 1;
        mono_measure(s)
    });
    assert_eq!(newly, 0);
    assert_eq!(measure_calls, 0);

    // 增量追加 5 条：只测量新增的 5 条，绝不触碰前 100 条。
    for seq in 101..=105 {
        entries.push(make_entry(
            seq,
            TimelineEventKind::ThoughtUpdate { intent: None },
            &format!("New {seq}"),
            None,
        ));
    }
    let mut measured_inputs: Vec<String> = Vec::new();
    let newly = cache.sync(&entries, 240.0, 13.0, |s| {
        measured_inputs.push(s.to_owned());
        mono_measure(s)
    });
    assert_eq!(newly, 5);
    assert_eq!(cache.cached_len(), 105);
    assert!(
        measured_inputs.iter().all(|s| !s.contains("payload")),
        "historical entries must never be re-measured on append"
    );

    // 拖动面板宽度变化：自动失效并重建全部 105 条。
    measure_calls = 0;
    let newly = cache.sync(&entries, 180.0, 13.0, |s| {
        measure_calls += 1;
        mono_measure(s)
    });
    assert_eq!(newly, 105);
    assert!(measure_calls > 0);
    assert_eq!(cache.key(), Some((180.0_f32.to_bits(), 13.0_f32.to_bits())));

    // 字号变化：同样重建全部 105 条，随后稳态恢复 0 次测量。
    let newly = cache.sync(&entries, 180.0, 15.0, mono_measure);
    assert_eq!(newly, 105);
    measure_calls = 0;
    let newly = cache.sync(&entries, 180.0, 15.0, |s| {
        measure_calls += 1;
        mono_measure(s)
    });
    assert_eq!(newly, 0);
    assert_eq!(measure_calls, 0);
}

#[test]
fn incremental_delta_transport_coalescing_and_filter_unread_parity() {
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.click_pair_panel_button();
    let tab_id = app.pair.active_tab_id;

    let mut initial = make_snapshot("feat/delta-test", PairSessionState::Active);
    for seq in 1..=30_u64 {
        let kind = if seq.is_multiple_of(3) {
            TimelineEventKind::CodeEdit {
                rel_path: PathBuf::from("src/lib.rs"),
            }
        } else {
            TimelineEventKind::ThoughtUpdate { intent: None }
        };
        initial
            .timeline
            .push(make_entry(seq, kind, &format!("Init {seq}"), None));
    }
    app.pair_apply_ui_message(PairUiMessage::Started {
        task_id: tab_id,
        snapshot: Box::new(initial.clone()),
    });

    let viewport = Rect::new(0.0, 0.0, 360.0, 180.0);
    {
        let tab = app.pair.active_tab_mut().unwrap();
        tab.timeline_viewport = viewport;
        assert_eq!(tab.sync_timeline_layout(280.0, 13.0, mono_measure), 30);
        tab.reconcile_timeline_scroll();
        assert_eq!(
            tab.timeline_cache
                .rows_for(PairTimelineFilter::All)
                .as_slice()
                .len(),
            30
        );
        assert_eq!(
            tab.timeline_cache
                .rows_for(PairTimelineFilter::Thought)
                .as_slice()
                .len(),
            20
        );
        assert_eq!(
            tab.timeline_cache
                .rows_for(PairTimelineFilter::Edit)
                .as_slice()
                .len(),
            10
        );

        // 在 All 与 Edit 两个视图均向上滚动暂停跟随，Thought 保持粘底。
        tab.set_timeline_scroll(120.0);
        assert!(!tab.timeline_state().pinned_to_bottom);
        tab.timeline_filter = PairTimelineFilter::Edit;
        tab.reconcile_timeline_scroll();
        tab.set_timeline_scroll(60.0);
        assert!(!tab.timeline_state().pinned_to_bottom);
        tab.timeline_filter = PairTimelineFilter::All;
    }

    // 连续两条针对同一任务的 `Updated` 增量消息（含重复 `seq=30` 与重叠同步路径）应干净合并。
    let raw_msgs = vec![
        PairUiMessage::Updated {
            task_id: tab_id,
            delta: Box::new(PairSessionDelta {
                state: PairSessionState::Active,
                dual_track: initial.dual_track.clone(),
                presences: initial.presences.clone(),
                new_entries: vec![
                    make_entry(
                        30,
                        TimelineEventKind::CodeEdit {
                            rel_path: PathBuf::from("src/lib.rs"),
                        },
                        "Duplicate 30 must be ignored",
                        None,
                    ),
                    make_entry(
                        31,
                        TimelineEventKind::ThoughtUpdate { intent: None },
                        "Thought 31",
                        None,
                    ),
                ],
            }),
            dev_paths_changed: vec![PathBuf::from("/tmp/a.rs")],
        },
        PairUiMessage::Updated {
            task_id: tab_id,
            delta: Box::new(PairSessionDelta {
                state: PairSessionState::Active,
                dual_track: initial.dual_track.clone(),
                presences: initial.presences.clone(),
                new_entries: vec![
                    make_entry(
                        32,
                        TimelineEventKind::CodeEdit {
                            rel_path: PathBuf::from("src/a.rs"),
                        },
                        "Edit 32",
                        None,
                    ),
                    make_entry(
                        33,
                        TimelineEventKind::ThoughtUpdate { intent: None },
                        "Thought 33",
                        None,
                    ),
                ],
            }),
            dev_paths_changed: vec![PathBuf::from("/tmp/a.rs"), PathBuf::from("/tmp/b.rs")],
        },
    ];
    let merged = coalesce_ui_messages(raw_msgs);
    assert_eq!(merged.len(), 1);
    if let PairUiMessage::Updated {
        dev_paths_changed,
        delta,
        ..
    } = &merged[0]
    {
        assert_eq!(dev_paths_changed.len(), 2);
        assert_eq!(delta.new_entries.len(), 4);
    } else {
        panic!("expected coalesced Updated message");
    }

    for msg in merged {
        app.pair_apply_ui_message(msg);
    }

    let tab = app.pair.active_tab_mut().unwrap();
    // 去重后只追加了 31/32/33 三条，增量测量数严格等于 3！
    assert_eq!(tab.snapshot.as_ref().unwrap().timeline.len(), 33);
    assert_eq!(tab.sync_timeline_layout(280.0, 13.0, mono_measure), 3);
    tab.reconcile_timeline_scroll();

    // All 暂停跟随 -> 未读 +3；Thought 粘底 -> 未读 0；Edit 暂停跟随 -> 仅 1 条 Edit 未读！
    assert_eq!(tab.timeline_views[0].unread, 3);
    assert_eq!(tab.timeline_views[1].unread, 0);
    assert_eq!(tab.timeline_views[2].unread, 1);

    // 切到 Edit 视图后调用「最新」，清零 Edit 未读且不影响 All 的未读与锚点。
    app.execute_pair_hit(
        PairHit::SetTimelineFilter(PairTimelineFilter::Edit),
        0.0,
        0.0,
    );
    app.execute_pair_hit(PairHit::TimelineJumpLatest, 0.0, 0.0);
    let tab = app.pair.active_tab().unwrap();
    assert!(tab.timeline_views[2].pinned_to_bottom);
    assert_eq!(tab.timeline_views[2].unread, 0);
    assert!(!tab.timeline_views[0].pinned_to_bottom);
    assert_eq!(tab.timeline_views[0].unread, 3);

    // `Resumed` 携带包含前 33 条相同前缀 + 1 条新条目的完整快照：保留前 33 条排版缓存，只测 1 条！
    let mut resumed_snap = tab.snapshot.clone().unwrap();
    resumed_snap.timeline.push(make_entry(
        34,
        TimelineEventKind::ThoughtUpdate { intent: None },
        "Resumed 34",
        None,
    ));
    app.pair_apply_ui_message(PairUiMessage::Resumed {
        task_id: tab_id,
        snapshot: Box::new(resumed_snap),
    });
    let tab = app.pair.active_tab_mut().unwrap();
    assert_eq!(tab.sync_timeline_layout(280.0, 13.0, mono_measure), 1);
    assert_eq!(tab.timeline_views[0].unread, 4);
    assert_eq!(tab.timeline_views[2].unread, 0);
}

#[test]
fn virtualization_visible_window_and_anchor_lookup_scale_to_5000_entries() {
    const TOTAL: u64 = 5_400;
    let mut app = App::for_test(
        winc_editor::Editor::default(),
        winc_config::Config::default(),
    );
    app.click_pair_panel_button();
    let tab_id = app.pair.active_tab_id;

    let mut snap = make_snapshot("perf/long-turn-5k", PairSessionState::Active);
    snap.timeline.reserve(TOTAL as usize);
    for seq in 1..=TOTAL {
        let kind = if seq.is_multiple_of(4) {
            TimelineEventKind::CodeEdit {
                rel_path: PathBuf::from(format!("crates/winc-app/src/file_{}.rs", seq % 50)),
            }
        } else {
            TimelineEventKind::ThoughtUpdate { intent: None }
        };
        // 混合单行、双行、三行正文，验证变高行表下的精确前缀和与二分窗口。
        let content = match seq % 3 {
            0 => format!("Line A {seq}\nLine B {seq}\nLine C {seq}"),
            1 => format!("Short {seq}"),
            _ => format!("Two lines {seq}\nSecond line {seq}"),
        };
        snap.timeline.push(make_entry(seq, kind, &content, None));
    }

    app.pair_apply_ui_message(PairUiMessage::Started {
        task_id: tab_id,
        snapshot: Box::new(snap),
    });

    let viewport = Rect::new(0.0, 0.0, 380.0, 400.0);
    let tab = app.pair.active_tab_mut().unwrap();
    tab.timeline_viewport = viewport;
    assert_eq!(
        tab.sync_timeline_layout(300.0, 13.0, mono_measure),
        TOTAL as usize
    );
    tab.reconcile_timeline_scroll();

    // 验证三个筛选视图的前缀和严格单调递增，且总高与累加行高完全吻合。
    for filter in [
        PairTimelineFilter::All,
        PairTimelineFilter::Thought,
        PairTimelineFilter::Edit,
    ] {
        let group = tab.timeline_cache.rows_for(filter);
        let rows = group.as_slice();
        assert!(!rows.is_empty());
        let mut expected_y = TIMELINE_PAD_Y;
        let mut prev_seq = 0;
        for r in rows {
            assert!(r.seq > prev_seq);
            assert!((r.top_y - expected_y).abs() < 0.001);
            expected_y += r.row_h;
            prev_seq = r.seq;
        }
        assert!((group.content_h() - (expected_y + TIMELINE_PAD_Y)).abs() < 0.001);
    }

    // 在顶部、中部、底部三个滚动位置验证 `visible_range` 只返回实际相交的极少数行 `V << N`，
    // 且与全量暴力遍历结果逐条完全一致。
    let all_rows = tab.timeline_cache.rows_for(PairTimelineFilter::All);
    let content_h = all_rows.content_h();
    let max_scroll = (content_h - viewport.h).max(0.0);
    for scroll in [0.0, (content_h * 0.5).floor(), max_scroll] {
        let vis = all_rows.visible_range(scroll, viewport.h);
        assert!(
            vis.len() <= 12,
            "viewport of 400px should only materialize visible rows, got {}",
            vis.len()
        );
        let brute: Vec<usize> = all_rows
            .as_slice()
            .iter()
            .enumerate()
            .filter(|(_, r)| r.top_y + r.row_h > scroll && r.top_y <= scroll + viewport.h)
            .map(|(idx, _)| idx)
            .collect();
        let fast: Vec<usize> = vis.collect();
        assert_eq!(fast, brute, "visible_range mismatch at scroll={scroll}");
    }

    // 验证中段滚动定位锚点 -> 追加 200 条新事件 -> 锚点 `seq` 与滚动像素纹丝不动 -> 调宽后锚点仍跟随！
    let mid_scroll = (content_h * 0.45).floor();
    tab.set_timeline_scroll(mid_scroll);
    let anchor_seq = tab
        .timeline_state()
        .anchor_seq
        .expect("mid scroll must capture anchor_seq");
    let anchor_offset = tab.timeline_state().anchor_offset;
    assert!(!tab.timeline_state().pinned_to_bottom);
    assert_eq!(
        tab.timeline_cache
            .rows_for(PairTimelineFilter::All)
            .find_seq_top(anchor_seq),
        Some(mid_scroll + anchor_offset)
    );

    // 增量追加 200 条新事件：只测 200 条，未读 +200，滚动位置精确保持在 `mid_scroll`。
    let extra: Vec<TimelineEntry> = (TOTAL + 1..=TOTAL + 200)
        .map(|seq| {
            make_entry(
                seq,
                TimelineEventKind::ThoughtUpdate { intent: None },
                &format!("Streamed {seq}"),
                None,
            )
        })
        .collect();
    let state = tab.snapshot.as_ref().unwrap().state;
    let dual_track = tab.snapshot.as_ref().unwrap().dual_track.clone();
    let presences = tab.snapshot.as_ref().unwrap().presences.clone();
    tab.apply_delta(PairSessionDelta {
        state,
        dual_track,
        presences,
        new_entries: extra,
    });
    assert_eq!(tab.sync_timeline_layout(300.0, 13.0, mono_measure), 200);
    tab.reconcile_timeline_scroll();
    assert_eq!(tab.timeline_state().unread, 200);
    assert!((tab.timeline_state().scroll - mid_scroll).abs() < 0.01);

    // 缩窄文本宽度导致前置条目折行变高：重排后仍按 `anchor_seq` 精确还原该条目的视口相对偏移！
    assert_eq!(
        tab.sync_timeline_layout(72.0, 13.0, mono_measure),
        (TOTAL + 200) as usize
    );
    tab.reconcile_timeline_scroll();
    let new_anchor_top = tab
        .timeline_cache
        .rows_for(PairTimelineFilter::All)
        .find_seq_top(anchor_seq)
        .expect("anchor_seq still exists after resize");
    let expected_scroll = (new_anchor_top - anchor_offset).clamp(
        0.0,
        (tab.timeline_content_h() - tab.timeline_viewport.h).max(0.0),
    );
    assert!((tab.timeline_state().scroll - expected_scroll).abs() < 0.01);

    // 单行高常数 sanity 检查，确保缓存条目与原生时间线行高公式一致。
    assert_eq!(timeline_row_height(1), 53.0);
    assert_eq!(timeline_row_height(3), 91.0);
    for r in tab
        .timeline_cache
        .rows_for(PairTimelineFilter::All)
        .as_slice()
    {
        assert_eq!(
            tab.timeline_cache.entry(r.entry_idx).unwrap().row_h,
            r.row_h
        );
    }
}
