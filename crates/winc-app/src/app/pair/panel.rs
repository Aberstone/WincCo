//! Agent 结对右侧停靠面板状态、几何布局、多标签生命周期与时间线粘底自动滚动管理。
//!
//! 严格遵循定稿桌面 UX 规范（`winc-agent-pair-ux-spec.md`）：
//! - 固定停靠在主编辑器右侧（`P.y = l.top_bar.y = 6.0`，`TOP_BAR = 40.0` 顶栏无底边线）；
//! - 排版顺序：`Layout::compute -> place_git_panel -> place_pair_panel -> place_terminal`；
//!   Git 日志横跨底部先缩短整列高度，随后右侧切出 `PairPanel`，最后由 `Terminal` 使用剩余编辑列；
//! - `panel_width: Option<f32>` 默认 `392.0`，最小 `310.0`，最大 `760.0`，优先为中间列保留 `720.0`
//!   （硬下限 `terminal::EDITOR_MIN_WIDTH = 360.0`，`C.w < 676.0` 时临时隐藏并保留任务与记忆宽度）；
//! - 不支持最大化（无 `panel_full`），仅支持显示/收起、6px `pair_divider` 拖动调宽与双击复位；
//! - 每个任务标签按筛选项（全部 / 思考主导 / 实际编辑）独立维护粘底自动滚动状态与未读计数。

use std::path::PathBuf;

use cpui_render::Rect;
use winc_i18n::t;
use wincco_pair::{DeliveredBranch, PairSessionState, TargetPeer, TimelineEntry};

use super::{
    AgentPreset, PairBusy, PairCreateForm, PairFieldId, PairModal, PairMultilineField,
    PairSessionDelta, PairSnapshot, PairTimelineFilter, TimelineLayoutCache,
};
use crate::app::{App, Focus};
use crate::field::TextField;
use crate::theme::{ISLAND_GAP, TOP_BAR};

/// 右侧面板标题标签栏高度（逻辑像素，与主编辑器及右侧终端对齐，无底边线）。
pub(crate) const PAIR_PANEL_HEADER: f32 = TOP_BAR;

/// 右侧面板默认宽度（逻辑像素）。
pub(crate) const PAIR_PANEL_DEFAULT_WIDTH: f32 = 392.0;

/// 右侧面板最小宽度（逻辑像素）。
pub(crate) const PAIR_PANEL_MIN_WIDTH: f32 = 310.0;

/// 右侧面板最大宽度（逻辑像素）。
pub(crate) const PAIR_PANEL_MAX_WIDTH: f32 = 760.0;

/// 调宽时优先为中间编辑列保留的舒适宽度（逻辑像素）。
pub(crate) const PAIR_CENTER_PREFERRED_WIDTH: f32 = 720.0;

/// 中间编辑列硬下限宽度（逻辑像素，复用终端面板定义 `360.0`）。
pub(crate) const PAIR_EDITOR_MIN_WIDTH: f32 = crate::app::terminal::EDITOR_MIN_WIDTH;

/// 停靠右侧面板所需的编辑列最小总宽（`360 + 6 + 310 = 676`）。
pub(crate) const PAIR_REQUIRED_COLUMN_WIDTH: f32 =
    PAIR_EDITOR_MIN_WIDTH + ISLAND_GAP + PAIR_PANEL_MIN_WIDTH;

/// 单个时间线筛选视图下的阅读与粘底自动滚动状态。
#[derive(Debug, Clone)]
pub(crate) struct TimelineScrollState {
    /// 是否正跟随底部最新事件（默认 `true`）。
    pub(crate) pinned_to_bottom: bool,
    /// 当前纵向滚动偏移（逻辑像素）。
    pub(crate) scroll: f32,
    /// 暂停跟随时首条可见事件的稳定 `seq` 锚点。
    pub(crate) anchor_seq: Option<u64>,
    /// 暂停跟随时首条可见事件相对视口顶部的像素偏移（`entry_top - scroll`）。
    pub(crate) anchor_offset: f32,
    /// 暂停跟随期间新到达且匹配当前筛选的事件数。
    pub(crate) unread: usize,
    /// 该筛选视图上次观测到的最大事件序号，用于去重统计未读。
    pub(crate) last_seen_seq: u64,
}

impl Default for TimelineScrollState {
    fn default() -> Self {
        Self {
            pinned_to_bottom: true,
            scroll: 0.0,
            anchor_seq: None,
            anchor_offset: 0.0,
            unread: 0,
            last_seen_seq: 0,
        }
    }
}

/// 单个 Agent 结对任务标签页的完整独立状态（与稳定 `id` 绑定，后台异步事件按 `id` 路由写回）。
#[derive(Debug, Clone)]
pub(crate) struct PairTaskTab {
    /// 稳定任务标识，用于异步回执（Issue 拉取、启动、CRDT 轮询、验证、交付）精准路由。
    pub(crate) id: u64,
    /// 草稿序号（1 显示为「新建结对」，2+ 显示为「新建结对 2」）。
    pub(crate) draft_index: usize,
    /// 「发起结对」草稿表单（多行需求、附件、Issue、双 Agent 席位、分支、验证命令）。
    pub(crate) form: PairCreateForm,
    /// 已启动会话的实时快照（`None` 表示尚处于「发起结对」草稿阶段或已交付完毕）。
    pub(crate) snapshot: Option<PairSnapshot>,
    /// 已成功交付的本地分支摘要（用于「已交付」阶段展示分支与提交号）。
    pub(crate) delivered: Option<DeliveredBranch>,
    /// 启动前记录的主仓库根目录（供延后退役沙盒清理与仓库上下文展示使用）。
    pub(crate) original_repo_root: Option<PathBuf>,
    /// 正在后台执行的耗时操作阶段。
    pub(crate) busy: Option<PairBusy>,
    /// 实时结对时间线的轨道筛选器。
    pub(crate) timeline_filter: PairTimelineFilter,
    /// 按三个筛选项（全部 / 思考主导 / 实际编辑）独立保存的时间线滚动、锚点与未读状态。
    pub(crate) timeline_views: [TimelineScrollState; 3],
    /// 时间线事件视口与增量折行排版/三筛选前缀和缓存（供虚拟化绘制、滚动条与 `O(log N)` 锚点查询共用）。
    pub(crate) timeline_viewport: Rect,
    pub(crate) timeline_cache: TimelineLayoutCache,
    /// 实时结对底部紧凑输入卡（`Enter` 换行、`Ctrl+Enter` 发送）。
    pub(crate) composer: PairMultilineField,
    /// 补充要求接收人（双方 / Agent A / Agent B）。
    pub(crate) composer_target: TargetPeer,
    /// 用户是否手动移除了当前活动编辑器选区芯片（当选区变化时自动恢复显示）。
    pub(crate) dismissed_selection_key: Option<(PathBuf, usize, usize)>,
    /// 交付阶段可编辑的目标分支输入框（在 `FinishReady` 时预填 `snap.target_branch`）。
    pub(crate) delivery_branch: TextField,
    /// 交付阶段「提交信息」输入框。
    pub(crate) commit_message: TextField,
    /// 交付阶段错误提示。
    pub(crate) delivery_error: Option<String>,
    /// 交付阶段「更改的文件」与「验证输出」各自的滚动状态与视口。
    pub(crate) files_scroll: f32,
    pub(crate) files_viewport: Rect,
    pub(crate) files_content_h: f32,
    pub(crate) output_scroll: f32,
    pub(crate) output_viewport: Rect,
    pub(crate) output_content_h: f32,
    /// 整个面板正文区域在短窗口或「新建结对」内容溢出时的纵向滚动偏移、视口与总高。
    pub(crate) body_scroll: f32,
    pub(crate) body_viewport: Rect,
    pub(crate) body_content_h: f32,
}

/// 任务标签所处的界面阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PairTaskStage {
    /// 发起结对草稿。
    Create,
    /// 实时结对开发中。
    Live,
    /// 收尾验证与待交付。
    Delivery,
    /// 已交付本地分支。
    Delivered,
}

impl PairTaskTab {
    /// 构造一张全新的空白「发起结对」草稿标签。
    #[must_use]
    pub(crate) fn new_draft(
        id: u64,
        draft_index: usize,
        default_a: (String, AgentPreset),
        default_b: (String, AgentPreset),
        default_branch: &str,
    ) -> Self {
        let mut form = PairCreateForm {
            selected_employee_a: default_a.0,
            agent_a: default_a.1,
            selected_employee_b: default_b.0,
            agent_b: default_b.1,
            ..PairCreateForm::default()
        };
        form.target_branch.set_text(default_branch);
        Self {
            id,
            draft_index,
            form,
            snapshot: None,
            delivered: None,
            original_repo_root: None,
            busy: None,
            timeline_filter: PairTimelineFilter::All,
            timeline_views: std::array::from_fn(|_| TimelineScrollState::default()),
            timeline_viewport: Rect::default(),
            timeline_cache: TimelineLayoutCache::default(),
            composer: PairMultilineField::default(),
            composer_target: TargetPeer::Both,
            dismissed_selection_key: None,
            delivery_branch: TextField::default(),
            commit_message: TextField::default(),
            delivery_error: None,
            files_scroll: 0.0,
            files_viewport: Rect::default(),
            files_content_h: 0.0,
            output_scroll: 0.0,
            output_viewport: Rect::default(),
            output_content_h: 0.0,
            body_scroll: 0.0,
            body_viewport: Rect::default(),
            body_content_h: 0.0,
        }
    }

    /// 返回当前任务标签所处的界面阶段。
    #[must_use]
    pub(crate) fn stage(&self) -> PairTaskStage {
        if self.delivered.is_some() {
            return PairTaskStage::Delivered;
        }
        let Some(snap) = &self.snapshot else {
            return PairTaskStage::Create;
        };
        match snap.state {
            PairSessionState::Active => PairTaskStage::Live,
            PairSessionState::Finishing | PairSessionState::ReadyForDelivery => {
                PairTaskStage::Delivery
            }
        }
    }

    /// 返回标签栏上展示的标题：草稿期显示「新建结对」（多份草稿带序号），启动后显示分支名。
    #[must_use]
    pub(crate) fn tab_title(&self) -> String {
        if let Some(delivered) = &self.delivered {
            return delivered.target_branch.clone();
        }
        if let Some(snap) = &self.snapshot {
            return snap.target_branch.clone();
        }
        if self.draft_index <= 1 {
            t!("pair-draft-untitled").to_owned()
        } else {
            format!("{} {}", t!("pair-draft-untitled"), self.draft_index)
        }
    }

    /// 返回该标签是否存在尚未交付的活跃/验证会话（关闭前需要显式确认停止并清理沙盒）。
    #[must_use]
    pub(crate) fn needs_close_confirmation(&self) -> bool {
        self.delivered.is_none() && (self.snapshot.is_some() || self.busy.is_some())
    }

    /// 返回当前筛选视图对应的索引（0 = 全部，1 = 思考主导，2 = 实际编辑）。
    #[must_use]
    pub(crate) const fn filter_index(filter: PairTimelineFilter) -> usize {
        match filter {
            PairTimelineFilter::All => 0,
            PairTimelineFilter::Thought => 1,
            PairTimelineFilter::Edit => 2,
        }
    }

    /// 返回当前时间线筛选视图的滚动与粘底状态。
    #[must_use]
    pub(crate) fn timeline_state(&self) -> &TimelineScrollState {
        &self.timeline_views[Self::filter_index(self.timeline_filter)]
    }

    /// 返回当前时间线筛选视图的可变滚动与粘底状态。
    pub(crate) fn timeline_state_mut(&mut self) -> &mut TimelineScrollState {
        &mut self.timeline_views[Self::filter_index(self.timeline_filter)]
    }

    /// 返回当前筛选视图下时间线的总内容高度（逻辑像素，直接读取缓存前缀和）。
    #[must_use]
    pub(crate) fn timeline_content_h(&self) -> f32 {
        self.timeline_cache.content_h(self.timeline_filter)
    }

    /// 增量同步时间线折行排版与三筛选前缀和缓存（零克隆，稳态 `O(1)`，追加 `O(ΔN)`）。
    pub(crate) fn sync_timeline_layout(
        &mut self,
        text_w: f32,
        ui_font_size: f32,
        measure: impl FnMut(&str) -> f32,
    ) -> usize {
        let Some(snap) = self.snapshot.as_ref() else {
            self.timeline_cache.clear();
            return 0;
        };
        self.timeline_cache
            .sync(&snap.timeline, text_w, ui_font_size, measure)
    }

    /// 应用完整会话快照（`Started` 重置缓存与滚动状态；`FinishReady`/`Resumed` 保留匹配前缀缓存）。
    pub(crate) fn apply_full_snapshot(&mut self, snap: PairSnapshot, reset_session: bool) {
        if reset_session {
            self.timeline_filter = PairTimelineFilter::All;
            self.timeline_views = std::array::from_fn(|_| TimelineScrollState::default());
            self.timeline_cache.clear();
            self.note_timeline_entries(&snap.timeline);
            self.snapshot = Some(snap);
            return;
        }
        let matching_prefix_len = self.snapshot.as_ref().and_then(|prev| {
            let prev_len = prev.timeline.len();
            if prev_len > snap.timeline.len() {
                return None;
            }
            if prev_len == 0
                || (prev.timeline[0].seq == snap.timeline[0].seq
                    && prev.timeline[prev_len - 1].seq == snap.timeline[prev_len - 1].seq)
            {
                Some(prev_len)
            } else {
                None
            }
        });
        if let Some(prev_len) = matching_prefix_len {
            self.note_timeline_entries(&snap.timeline[prev_len..]);
        } else {
            self.timeline_cache.clear();
            self.note_timeline_entries(&snap.timeline);
        }
        self.snapshot = Some(snap);
    }

    /// 增量应用后台推送的 [`PairSessionDelta`]，仅追加严格单调递增的新时间线条目并在 `O(ΔN)` 内更新未读数。
    pub(crate) fn apply_delta(&mut self, delta: PairSessionDelta) {
        let Some(snap) = self.snapshot.as_mut() else {
            return;
        };
        snap.state = delta.state;
        if delta.state == PairSessionState::Active {
            snap.preview = None;
        }
        snap.dual_track = delta.dual_track;
        snap.presences = delta.presences;
        if delta.new_entries.is_empty() {
            return;
        }
        let prev_len = snap.timeline.len();
        let mut last_seq = snap.timeline.last().map_or(0, |e| e.seq);
        for entry in delta.new_entries {
            if entry.seq > last_seq {
                last_seq = entry.seq;
                snap.timeline.push(entry);
            }
        }
        if snap.timeline.len() > prev_len {
            note_timeline_views(&mut self.timeline_views, &snap.timeline[prev_len..]);
        }
    }

    /// 收到新追加的时间线条目切片时，单趟 `O(ΔN)` 更新三个筛选视图的未读计数（按 `seq` 去重）。
    pub(crate) fn note_timeline_entries(&mut self, new_entries: &[TimelineEntry]) {
        note_timeline_views(&mut self.timeline_views, new_entries);
    }

    /// 将当前筛选视图手动滚动至目标像素偏移 `target_scroll`（`O(log N)` 更新粘底标记、锚点与未读数）。
    pub(crate) fn set_timeline_scroll(&mut self, target_scroll: f32) {
        let content_h = self.timeline_content_h();
        let max_scroll = (content_h - self.timeline_viewport.h).max(0.0);
        let clamped = target_scroll.clamp(0.0, max_scroll);
        let pinned = max_scroll <= 0.5 || clamped >= max_scroll - 0.5;
        let anchor = if pinned {
            None
        } else {
            self.timeline_cache
                .rows_for(self.timeline_filter)
                .first_visible_anchor(clamped)
        };
        let state = self.timeline_state_mut();
        state.scroll = clamped;
        state.pinned_to_bottom = pinned;
        if pinned {
            state.unread = 0;
            state.anchor_seq = None;
            state.anchor_offset = 0.0;
        } else if let Some((seq, offset)) = anchor {
            state.anchor_seq = Some(seq);
            state.anchor_offset = offset;
        }
    }

    /// 立即跳到当前筛选视图的最新事件并恢复粘底自动跟随。
    pub(crate) fn jump_timeline_latest(&mut self) {
        let max_scroll = (self.timeline_content_h() - self.timeline_viewport.h).max(0.0);
        let state = self.timeline_state_mut();
        state.scroll = max_scroll;
        state.pinned_to_bottom = true;
        state.unread = 0;
        state.anchor_seq = None;
        state.anchor_offset = 0.0;
    }

    /// 根据增量排版缓存中的前缀和行表，以 `O(log N)` 同步或恢复当前筛选视图的滚动位置。
    pub(crate) fn reconcile_timeline_scroll(&mut self) {
        let content_h = self.timeline_content_h();
        let max_scroll = (content_h - self.timeline_viewport.h).max(0.0);
        let idx = Self::filter_index(self.timeline_filter);
        if max_scroll <= 0.5 {
            let state = &mut self.timeline_views[idx];
            state.scroll = 0.0;
            state.pinned_to_bottom = true;
            state.unread = 0;
            state.anchor_seq = None;
            state.anchor_offset = 0.0;
            return;
        }
        let pinned = self.timeline_views[idx].pinned_to_bottom;
        let anchor_seq = self.timeline_views[idx].anchor_seq;
        let anchor_offset = self.timeline_views[idx].anchor_offset;
        if pinned {
            let state = &mut self.timeline_views[idx];
            state.scroll = max_scroll;
            state.unread = 0;
        } else if let Some(seq) = anchor_seq
            && let Some(top) = self
                .timeline_cache
                .rows_for(self.timeline_filter)
                .find_seq_top(seq)
        {
            self.timeline_views[idx].scroll = (top - anchor_offset).clamp(0.0, max_scroll);
        } else {
            self.timeline_views[idx].scroll =
                self.timeline_views[idx].scroll.clamp(0.0, max_scroll);
        }
    }
}

/// 单趟 `O(ΔN)` 按三个筛选视图分别统计新增未读事件（按单调 `seq` 自动去重）。
fn note_timeline_views(views: &mut [TimelineScrollState; 3], new_entries: &[TimelineEntry]) {
    if new_entries.is_empty() {
        return;
    }
    const FILTERS: [PairTimelineFilter; 3] = [
        PairTimelineFilter::All,
        PairTimelineFilter::Thought,
        PairTimelineFilter::Edit,
    ];
    let prev_seen = [
        views[0].last_seen_seq,
        views[1].last_seen_seq,
        views[2].last_seen_seq,
    ];
    let mut max_seen = prev_seen;
    let mut added = [0usize; 3];
    for entry in new_entries {
        for idx in 0..3 {
            if entry.seq > max_seen[idx] {
                if super::PairState::matches_timeline_filter(FILTERS[idx], &entry.kind) {
                    added[idx] += 1;
                }
                max_seen[idx] = entry.seq;
            }
        }
    }
    for idx in 0..3 {
        let state = &mut views[idx];
        if prev_seen[idx] > 0 && !state.pinned_to_bottom && added[idx] > 0 {
            state.unread = state.unread.saturating_add(added[idx]);
        }
        state.last_seen_seq = max_seen[idx];
    }
}

/// 根据给定编辑列宽 `column_w` 计算右侧 `PairPanel` 的宽度上限（优先留 `720px` 给中间列，硬下限 `360px`）。
#[must_use]
pub(crate) fn pair_panel_width_limit(column_w: f32) -> f32 {
    let hard_max = (column_w - ISLAND_GAP - PAIR_EDITOR_MIN_WIDTH).max(PAIR_PANEL_MIN_WIDTH);
    let preferred = (column_w - ISLAND_GAP - PAIR_CENTER_PREFERRED_WIDTH)
        .clamp(PAIR_PANEL_MIN_WIDTH, PAIR_PANEL_MAX_WIDTH);
    preferred.min(hard_max)
}

impl App {
    /// 右侧 Agent 结对面板当前露出的比例（0 = 隐藏，1 = 展开，过渡中平滑插值）。
    #[must_use]
    pub(crate) fn pair_panel_share(&self) -> f32 {
        let target = f32::from(self.pair.panel_open);
        match self.pair.panel_motion {
            Some((from, clock)) => clock.between(from, target),
            None => target,
        }
    }

    /// 右侧 Agent 结对面板当前是否处于可见状态（模块开启、未收起且至少有一张任务标签）。
    #[must_use]
    pub(crate) fn pair_panel_shown(&self) -> bool {
        self.pair_enabled() && self.pair.panel_open && !self.pair.tabs.is_empty()
    }

    /// 排版时将 Agent 结对面板停靠在主编辑器右侧：
    /// - 在 `place_git_panel` 之后、`place_terminal` 之前调用；
    /// - 纵向自 `l.top_bar.y`（6px）延伸至 `l.editor.bottom()`（底部 `GitPanel` 上沿 - 6px 或状态栏上沿）；
    /// - 宽度记忆在 `pair.panel_width`（默认 392，范围 `310..=760`），`C.w < 676` 时临时隐去但保留任务与记忆宽度。
    pub(in crate::app) fn place_pair_panel(&mut self) {
        let share = self.pair_panel_share();
        let shown = self.pair_enabled() && share > 0.0 && !self.pair.tabs.is_empty();
        let saved_width = self.pair.panel_width;
        let l = &mut self.layout;
        l.pair.panel = Rect::default();
        l.pair.divider = Rect::default();
        if !shown {
            return;
        }
        let col = Rect::new(
            l.top_bar.x,
            l.top_bar.y,
            l.top_bar.w,
            (l.editor.bottom() - l.top_bar.y).max(0.0),
        );
        if col.w < PAIR_REQUIRED_COLUMN_WIDTH || col.h <= PAIR_PANEL_HEADER {
            return;
        }
        let limit = pair_panel_width_limit(col.w);
        let w = saved_width
            .unwrap_or(PAIR_PANEL_DEFAULT_WIDTH)
            .clamp(PAIR_PANEL_MIN_WIDTH, limit)
            .round();
        let cut = ((w + ISLAND_GAP) * share).round();

        l.top_bar.w = (l.top_bar.w - cut).max(0.0);
        l.tabs.w = (l.tabs.w - cut).max(0.0);
        l.editor.w = (l.editor.w - cut).max(0.0);
        l.text.w = (l.text.w - cut).max(0.0);
        l.search.x -= cut;

        l.pair.panel = Rect::new(col.right() - cut + ISLAND_GAP, col.y, w, col.h);
        if share >= 1.0 {
            l.pair.divider = Rect::new(col.right() - cut, col.y, ISLAND_GAP, col.h);
        }
    }

    /// 以平滑动画展开或收起右侧 Agent 结对面板。
    pub(in crate::app) fn set_pair_panel_open(&mut self, open: bool) {
        if self.pair.panel_open == open {
            return;
        }
        let from = self.pair_panel_share();
        self.pair.panel_open = open;
        self.pair.panel_motion = self
            .clock(crate::app::animation::SIDEBAR_ANIMATION)
            .map(|c| (from, c));
        if !open {
            self.pair.modal = None;
            if self.focus == Focus::Pair {
                self.set_focus(Focus::Editor);
            }
        }
        self.relayout();
        self.request_redraw();
    }

    /// 点击窗口右上角固定 `pair_button`（或命令面板「显示 Agent 结对面板」）：
    /// - 收起时展开（若所有标签均已关闭，则自动创建一张空白「新建结对」草稿标签）；
    /// - 展开时收起（完整保留全部标签、草稿、选区、时间线阅读位置与后台运行会话）。
    pub(in crate::app) fn click_pair_panel_button(&mut self) {
        if !self.pair_enabled() {
            return;
        }
        self.pair_ensure_roster();
        if self.pair.panel_open && !self.pair.tabs.is_empty() {
            self.hide_pair_panel();
        } else {
            if self.pair.tabs.is_empty() {
                self.pair_new_tab();
            }
            self.set_pair_panel_open(true);
            if self.pair.codex_telemetry.is_none() && self.pair.agy_telemetry.is_none() {
                self.pair_refresh_telemetry_full();
            }
        }
    }

    /// 收起右侧 Agent 结对面板：保留所有标签、未发送草稿、阅读状态与后台运行会话，绝不中止任何任务。
    pub(in crate::app) fn hide_pair_panel(&mut self) {
        self.set_pair_panel_open(false);
    }

    /// 当前是否正在拖动右侧 Agent 结对面板左缘分隔条。
    #[must_use]
    pub(crate) fn pair_divider_dragging(&self) -> bool {
        matches!(self.pointer.drag, crate::app::Drag::PairPanelDivider { .. })
    }

    /// 拖动 `pair_divider` 调整右侧面板宽度至 `wanted`（逻辑像素），限制在 `310..=limit`。
    pub(in crate::app) fn drag_pair_panel(&mut self, wanted: f32) {
        let col_w = self.layout.top_bar.w + self.layout.pair.panel.w + ISLAND_GAP;
        let limit = pair_panel_width_limit(col_w.max(PAIR_REQUIRED_COLUMN_WIDTH));
        let w = wanted.clamp(PAIR_PANEL_MIN_WIDTH, limit).round();
        self.pair.panel_width = Some(w);
        self.relayout();
        self.request_redraw();
    }

    /// 键盘步进微调右侧面板宽度（`delta` 正数加宽、负数变窄，每次 `±12px`）。
    #[allow(dead_code)]
    pub(in crate::app) fn nudge_pair_panel_width(&mut self, delta: f32) {
        let cur = self.pair.panel_width.unwrap_or(PAIR_PANEL_DEFAULT_WIDTH);
        self.drag_pair_panel(cur + delta);
    }

    /// 双击分隔条或按 `Home` 恢复默认宽度（`392.0`）。
    pub(in crate::app) fn reset_pair_panel_width(&mut self) {
        self.pair.panel_width = None;
        self.relayout();
        self.request_redraw();
    }

    /// 返回当前活动任务的时间线滚动区 `(viewport, scroll, content_h)`，供 Winc 原生快速滚动条使用。
    #[must_use]
    pub(crate) fn pair_timeline_extent(&self) -> Option<(Rect, f32, f32)> {
        if !self.pair_panel_shown() || self.settings.open || self.pair_modal_open() {
            return None;
        }
        let tab = self.pair.active_tab()?;
        if tab.stage() != PairTaskStage::Live {
            return None;
        }
        let v = tab.timeline_viewport;
        let content_h = tab.timeline_content_h();
        if v.w <= 0.0 || v.h <= 0.0 || content_h <= v.h + 0.5 {
            return None;
        }
        Some((v, tab.timeline_state().scroll, content_h))
    }

    /// 将当前活动任务的时间线滚动到像素偏移 `px`（由 Winc 原生滚动条点击/拖动调用）。
    pub(in crate::app) fn scroll_pair_timeline_to(&mut self, px: f32) {
        if let Some(tab) = self.pair.active_tab_mut() {
            tab.set_timeline_scroll(px);
        }
        self.request_redraw();
    }

    /// 在标签栏末尾新建一张空白「新建结对」草稿标签并选中它，不干扰已有运行中标签。
    pub(in crate::app) fn pair_new_tab(&mut self) -> u64 {
        self.pair_ensure_roster();
        let default_a = self
            .pair
            .roster
            .first()
            .map(|e| (e.id.clone(), e.harness))
            .unwrap_or_else(|| ("codex".to_owned(), AgentPreset::Codex));
        let default_b = self
            .pair
            .roster
            .get(1)
            .or_else(|| self.pair.roster.first())
            .map(|e| (e.id.clone(), e.harness))
            .unwrap_or_else(|| ("agy".to_owned(), AgentPreset::Agy));
        let id = self.pair.next_tab_id;
        self.pair.next_tab_id = self.pair.next_tab_id.saturating_add(1);
        let draft_index = self
            .pair
            .tabs
            .iter()
            .filter(|t| t.snapshot.is_none() && t.delivered.is_none())
            .map(|t| t.draft_index)
            .max()
            .unwrap_or(0)
            + 1;
        let default_branch = self.next_available_pair_branch("feature/pair-task");
        let tab = PairTaskTab::new_draft(id, draft_index, default_a, default_b, &default_branch);
        self.pair.tabs.push(tab);
        self.pair.active_tab_id = id;
        self.pair.modal = None;
        self.pair.active_field = PairFieldId::Requirement;
        self.relayout();
        self.request_redraw();
        id
    }

    /// 切换到指定 ID 的任务标签（不中止任何其他标签的后台运行）。
    pub(in crate::app) fn pair_select_tab(&mut self, id: u64) {
        if self.pair.tabs.iter().any(|t| t.id == id) {
            self.pair.active_tab_id = id;
            self.pair.modal = None;
            self.relayout();
            self.request_redraw();
        }
    }

    /// 点击标签内 `×` 关闭按钮：草稿或已交付标签直接关闭；运行/验证/待交付任务弹出确认框。
    pub(in crate::app) fn pair_request_close_tab(&mut self, id: u64) {
        let Some(tab) = self.pair.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        if tab.needs_close_confirmation() {
            let branch = tab.tab_title();
            self.pair.modal = Some(PairModal::ConfirmCloseTab {
                task_id: id,
                branch,
            });
            self.request_redraw();
            return;
        }
        self.pair_remove_tab_now(id);
    }

    /// 确认停止并关闭运行中的任务标签：发送 `PairCommand::Abort`（带 `keep_dev_worktree` 保护打开的标签）再移除该标签。
    pub(in crate::app) fn pair_confirm_close_tab(&mut self, id: u64) {
        if matches!(self.pair.modal, Some(PairModal::ConfirmCloseTab { task_id, .. }) if task_id == id)
        {
            self.pair.modal = None;
        }
        let dev_worktree = self
            .pair
            .tab_by_id(id)
            .and_then(|t| t.snapshot.as_ref().map(|s| s.dev_worktree.clone()));
        let keep_dev_worktree = dev_worktree
            .as_deref()
            .is_some_and(|dev| self.pair_should_keep_dev_worktree(dev));
        if self.pair.runtime.is_some() {
            self.ensure_pair_runtime().send(super::PairCommand::Abort {
                task_id: id,
                keep_dev_worktree,
            });
        }
        self.pair_remove_tab_now(id);
    }

    /// 立即从标签列表中移除指定标签；若已无剩余标签则隐藏面板（下次点右上角按钮新建全新空白草稿）。
    pub(in crate::app) fn pair_remove_tab_now(&mut self, id: u64) {
        let Some(idx) = self.pair.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        self.pair.tabs.remove(idx);
        if self.pair.tabs.is_empty() {
            self.pair.active_tab_id = 0;
            self.pair.panel_open = false;
            self.pair.panel_motion = None;
            self.pair.modal = None;
            if self.focus == Focus::Pair {
                self.set_focus(Focus::Editor);
            }
            self.relayout();
        } else if self.pair.active_tab_id == id {
            let next_idx = idx.min(self.pair.tabs.len() - 1);
            self.pair.active_tab_id = self.pair.tabs[next_idx].id;
            self.relayout();
        }
        self.request_redraw();
    }

    /// 判断点 `(x, y)` 是否落在右侧 Agent 结对面板矩形内。
    #[must_use]
    pub(in crate::app) fn in_pair_panel(&self, x: f32, y: f32) -> bool {
        self.pair_panel_shown() && self.layout.pair.panel.contains(x, y)
    }
}
