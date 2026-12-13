//! Agent 结对底部停靠面板状态、几何布局与多标签生命周期管理。
//!
//! 参照 `app/git/panel.rs` 实现：
//! - 窗口底部全宽独立圆角岛（`6..W-6`，`PANEL_HEADER = 32.0`，默认高 `278.0`，最小高 `180.0`），
//!   与 `git_panel` 和底部 `terminal` 共同遵守 `EDITOR_MIN = 120.0` 高度预算；
//! - 支持平滑展开/收起动画、6px `pair_divider` 拖动调高与双击复位、单拥有者全屏最大化/还原；
//! - 管理多标签任务集合（`tabs: Vec<PairTaskTab>`），严格区分标签内 `×` 关闭（关闭并按需停止清理该任务）
//!   与面板 `⤓` 隐藏（完整保留全部标签、草稿、选区与后台运行会话）。

use std::path::PathBuf;

use cpui_render::Rect;
use winc_i18n::t;
use wincco_pair::{DeliveredBranch, PairSessionState, TargetPeer};

use super::{
    AgentPreset, PairBusy, PairCreateForm, PairFieldId, PairModal, PairMultilineField,
    PairSnapshot, PairTimelineFilter,
};
use crate::app::{App, Focus};
use crate::field::TextField;
use crate::theme::{ISLAND_GAP, ISLAND_MARGIN};

/// 面板标题标签栏高度（逻辑像素，与 Git 面板一致，容纳 24px 按钮与标签）。
pub(crate) const PAIR_PANEL_HEADER: f32 = 32.0;

/// 面板默认高度（逻辑像素）。
pub(crate) const PAIR_PANEL_DEFAULT_HEIGHT: f32 = 278.0;

/// 面板最小高度（逻辑像素）。
pub(crate) const PAIR_PANEL_MIN_HEIGHT: f32 = 180.0;

/// 面板打开时编辑区正文至少保留的高度（逻辑像素）。
const EDITOR_MIN: f32 = crate::app::terminal::EDITOR_MIN;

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
    /// 启动前记录的主仓库根目录（中止或交付后用于切回原仓库）。
    pub(crate) original_repo_root: Option<PathBuf>,
    /// 正在后台执行的耗时操作阶段。
    pub(crate) busy: Option<PairBusy>,
    /// 实时结对时间线的轨道筛选器。
    pub(crate) timeline_filter: PairTimelineFilter,
    /// 实时结对右栏「补充要求」多行输入框（`Enter` 换行、`Ctrl+Enter` 发送）。
    pub(crate) composer: PairMultilineField,
    /// 补充要求接收人（双方 / Agent A / Agent B）。
    pub(crate) composer_target: TargetPeer,
    /// 用户是否手动移除了当前活动编辑器选区芯片（当选区变化时自动恢复显示）。
    pub(crate) dismissed_selection_key: Option<(PathBuf, usize, usize)>,
    /// 交付阶段「提交信息」输入框。
    pub(crate) commit_message: TextField,
    /// 交付阶段错误提示。
    pub(crate) delivery_error: Option<String>,
    /// 三栏各自独立的纵向滚动偏移、视口矩形与内容总高。
    pub(crate) col_scroll: [f32; 3],
    pub(crate) col_viewport: [Rect; 3],
    pub(crate) col_content_h: [f32; 3],
    /// 窄窗（`<= 680px`）纵排模式下的整体滚动偏移、视口与内容总高。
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
    ) -> Self {
        let form = PairCreateForm {
            selected_employee_a: default_a.0,
            agent_a: default_a.1,
            selected_employee_b: default_b.0,
            agent_b: default_b.1,
            ..PairCreateForm::default()
        };
        Self {
            id,
            draft_index,
            form,
            snapshot: None,
            delivered: None,
            original_repo_root: None,
            busy: None,
            timeline_filter: PairTimelineFilter::All,
            composer: PairMultilineField::default(),
            composer_target: TargetPeer::Both,
            dismissed_selection_key: None,
            commit_message: TextField::default(),
            delivery_error: None,
            col_scroll: [0.0; 3],
            col_viewport: [Rect::default(); 3],
            col_content_h: [0.0; 3],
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

    /// 返回该标签是否存在尚未交付的活跃/验证/冲突会话（关闭前需要显式确认停止并清理沙盒）。
    #[must_use]
    pub(crate) fn needs_close_confirmation(&self) -> bool {
        self.snapshot.is_some() || self.busy.is_some()
    }

    /// 返回该标签是否正处于未交付的活跃运行或待交付状态（用于在隐藏面板时点亮状态栏小圆点）。
    #[must_use]
    pub(crate) fn has_undelivered_session(&self) -> bool {
        self.snapshot.is_some() && self.delivered.is_none()
    }
}

impl App {
    /// 返回 Agent 结对面板当前露出的过渡比例（`0.0..=1.0`）。
    #[must_use]
    pub(crate) fn pair_panel_share(&self) -> f32 {
        let target = f32::from(u8::from(self.pair.panel_open));
        self.pair
            .panel_motion
            .map_or(target, |(from, clock)| clock.between(from, target))
    }

    /// Agent 结对面板是否处于显示状态（模块开启、面板展开且分配到了正高度）。
    #[must_use]
    pub(crate) fn pair_panel_shown(&self) -> bool {
        self.pair_enabled() && self.pair.panel_open && self.layout.pair_panel.h > 0.0
    }

    /// 坐标 (`x`, `y`) 是否落在显示中的 Agent 结对面板内（不含上沿 6px 分隔条）。
    #[must_use]
    pub(in crate::app) fn in_pair_panel(&self, x: f32, y: f32) -> bool {
        self.pair_panel_shown() && self.layout.pair_panel.contains(x, y)
    }

    /// 打开或关闭 Agent 结对面板（仅改变可见性，不丢弃标签或后台会话），带 `SIDEBAR_ANIMATION` 过渡。
    pub(in crate::app) fn set_pair_panel_open(&mut self, open: bool) {
        if self.pair.panel_open == open {
            return;
        }
        let from = self.pair_panel_share();
        self.pair.panel_open = open;
        let clock = self.clock(crate::app::animation::SIDEBAR_ANIMATION);
        self.pair.panel_motion = clock.map(|clock| (from, clock));
        if open {
            self.pair_ensure_roster();
            self.pair_ensure_at_least_one_tab();
            if self.pair.codex_telemetry.is_none() && self.pair.agy_telemetry.is_none() {
                self.pair_refresh_telemetry_full();
            }
        } else {
            self.pair.panel_full = false;
            if self.focus == Focus::Pair && !self.settings.open {
                self.set_focus(Focus::Editor);
            }
        }
        self.relayout();
        self.request_redraw();
    }

    /// 状态栏点击 Agent 结对图标：展开着则隐藏（保留全部标签与会话），隐藏着则展开（无标签时新建空白草稿）。
    pub(in crate::app) fn click_pair_panel_button(&mut self) {
        if !self.pair_enabled() {
            return;
        }
        if self.pair.panel_open {
            self.hide_pair_panel();
        } else {
            self.set_pair_panel_open(true);
            self.set_focus(Focus::Pair);
        }
    }

    /// 隐藏 Agent 结对面板（不清除任何草稿、输入、选区或运行中会话）。
    pub(in crate::app) fn hide_pair_panel(&mut self) {
        self.pair.modal = None;
        self.set_pair_panel_open(false);
    }

    /// 最大化或还原 Agent 结对面板（单拥有者互斥：最大化结对面板时先还原 Git 面板）。
    pub(in crate::app) fn toggle_pair_panel_full(&mut self) {
        let next = !self.pair.panel_full;
        self.pair.panel_full = next;
        if next && self.git.panel.full {
            self.git.panel.full = false;
        }
        self.relayout();
        self.request_redraw();
    }

    /// 仅在结对面板处于最大化时将其还原，确保上方主编辑岛（代码跳转 / Diff / `CO-SOUL.md`）立即可见。
    pub(in crate::app) fn restore_pair_panel_if_full(&mut self) {
        if self.pair.panel_full {
            self.pair.panel_full = false;
            self.relayout();
        }
    }

    /// 拖动结对面板上沿分隔条：将高度限制在最小高度与编辑器最低保留高度之间。
    pub(in crate::app) fn drag_pair_panel(&mut self, wanted: f32) {
        let panel = self.layout.pair_panel;
        let room = panel.bottom() - self.layout.editor.y - EDITOR_MIN - ISLAND_GAP;
        let h = wanted.clamp(PAIR_PANEL_MIN_HEIGHT, room.max(PAIR_PANEL_MIN_HEIGHT));
        self.pair.panel_height = Some(h.round());
        self.relayout();
        self.request_redraw();
    }

    /// 双击分隔条或按 `Home` 恢复默认高度（`278.0`）。
    pub(in crate::app) fn reset_pair_panel_height(&mut self) {
        self.pair.panel_height = None;
        self.relayout();
        self.request_redraw();
    }

    /// 确保至少存在一个任务标签页（例如关闭所有标签后再次打开面板时自动创建全新的「新建结对」）。
    pub(in crate::app) fn pair_ensure_at_least_one_tab(&mut self) {
        if self.pair.tabs.is_empty() {
            self.pair_new_tab();
        } else if !self
            .pair
            .tabs
            .iter()
            .any(|t| t.id == self.pair.active_tab_id)
            && let Some(first) = self.pair.tabs.first()
        {
            self.pair.active_tab_id = first.id;
        }
    }

    /// 在标签栏末尾追加一张全新的空白「新建结对」草稿标签并切换到它。
    pub(in crate::app) fn pair_new_tab(&mut self) -> u64 {
        self.pair_ensure_roster();
        let (def_a, def_b) = self.pair.default_slot_employees();
        let id = self.pair.next_tab_id;
        self.pair.next_tab_id += 1;
        let draft_index = if self.pair.tabs.is_empty() {
            1
        } else {
            self.pair
                .tabs
                .iter()
                .filter(|t| t.stage() == PairTaskStage::Create)
                .map(|t| t.draft_index)
                .max()
                .unwrap_or(0)
                + 1
        };
        let tab = PairTaskTab::new_draft(id, draft_index, def_a, def_b);
        self.pair.tabs.push(tab);
        self.pair.active_tab_id = id;
        self.pair.active_field = PairFieldId::Requirement;
        self.pair.follow.detach();
        self.request_redraw();
        id
    }

    /// 切换到指定任务标签（切换本身绝不终止任何后台会话）。
    pub(in crate::app) fn pair_select_tab(&mut self, task_id: u64) {
        if !self.pair.tabs.iter().any(|t| t.id == task_id) {
            return;
        }
        if self.pair.active_tab_id != task_id {
            self.pair.active_tab_id = task_id;
            self.pair.follow.detach();
            self.pair.modal = None;
        }
        if let Some(stage) = self.pair.active_tab().map(PairTaskTab::stage) {
            self.pair.active_field = match stage {
                PairTaskStage::Create => PairFieldId::Requirement,
                PairTaskStage::Live => PairFieldId::Composer,
                PairTaskStage::Delivery | PairTaskStage::Delivered => PairFieldId::CommitMessage,
            };
        }
        self.set_focus(Focus::Pair);
        self.request_redraw();
    }

    /// 点击标签内 `×` 关闭按钮：草稿或已交付标签直接关闭；运行/验证/冲突/待交付任务弹出确认框。
    pub(in crate::app) fn pair_request_close_tab(&mut self, task_id: u64) {
        let Some(tab) = self.pair.tab_by_id(task_id) else {
            return;
        };
        if tab.needs_close_confirmation() {
            let branch = tab.tab_title();
            self.pair.modal_scroll = 0.0;
            self.pair.modal = Some(PairModal::ConfirmCloseTab { task_id, branch });
            self.request_redraw();
            return;
        }
        self.pair_remove_tab_now(task_id);
    }

    /// 确认停止并关闭指定任务标签：停止两端智能体并清理该任务沙盒，随后移除标签。
    pub(in crate::app) fn pair_confirm_close_tab(&mut self, task_id: u64) {
        self.pair.modal = None;
        let has_running = self
            .pair
            .tab_by_id(task_id)
            .is_some_and(|t| t.snapshot.is_some() || t.busy.is_some());
        if has_running && let Some(runtime) = &self.pair.runtime {
            runtime.send(super::PairCommand::Abort { task_id });
        }
        self.pair_remove_tab_now(task_id);
    }

    /// 立即移除任务标签；若它是最后一个标签，则退出最大化并隐藏面板。
    pub(in crate::app) fn pair_remove_tab_now(&mut self, task_id: u64) {
        let Some(pos) = self.pair.tabs.iter().position(|t| t.id == task_id) else {
            return;
        };
        let was_active = self.pair.active_tab_id == task_id;
        let removed = self.pair.tabs.remove(pos);
        // 若当前工作区目录正好是该被关闭任务的 `dev-worktree/`，平滑切回原主仓库根目录。
        if let Some(snap) = &removed.snapshot
            && let Some(orig) = &removed.original_repo_root
            && self.editor.root() == Some(snap.dev_worktree.as_path())
        {
            self.switch_folder(orig);
        }
        if self.pair.tabs.is_empty() {
            self.pair.active_tab_id = 0;
            self.pair.follow.reset();
            self.pair.panel_full = false;
            self.pair.panel_open = false;
            self.pair.panel_motion = None;
            if self.focus == Focus::Pair && !self.settings.open {
                self.set_focus(Focus::Editor);
            }
            self.relayout();
        } else if was_active {
            let next_idx = pos.min(self.pair.tabs.len() - 1);
            self.pair.active_tab_id = self.pair.tabs[next_idx].id;
            self.pair.follow.detach();
        }
        self.request_redraw();
    }

    /// 返回底部终端面板当前是否处于可见状态（右侧终端不占用纵向高度预算）。
    #[must_use]
    pub(in crate::app) fn bottom_terminal_visible(&self) -> bool {
        use crate::app::terminal::Dock;
        for dock in [Dock::Primary, Dock::Other] {
            let (shown, on_right) = self.dock_shown(dock);
            if shown > 0.0 && !on_right && self.terminal.fullscreen_dock().is_none() {
                return true;
            }
        }
        false
    }

    /// 排版时放置 Agent 结对底部面板：
    /// 紧接在 `place_git_panel` 之后、终端面板之前执行。
    /// - 占窗口底部全宽（`6..W-6`），同步缩短 `editor / gutter / text / sidebar / tree / splitter`；
    /// - 当底部终端同时打开时为其预留最小高度并按超出最小高度的比例公平分配余量；
    /// - 最大化时铺满 `top_bar.bottom()..status.y`（`6..W-6`），盖在侧栏和编辑区上方；
    /// - 隐藏或动画过渡期间清空 `pair_divider` 命中。
    pub(in crate::app) fn place_pair_panel(&mut self) {
        let share = self.pair_panel_share();
        let shown = self.pair_enabled() && share > 0.0 && !self.pair.tabs.is_empty();
        let full = self.pair.panel_full;
        let wanted = self.pair.panel_height.unwrap_or(PAIR_PANEL_DEFAULT_HEIGHT);
        let term_bottom = self.bottom_terminal_visible();
        let term_want = if term_bottom {
            let th = if self.terminal.height > 0.0 {
                self.terminal.height
            } else {
                crate::app::terminal::DEFAULT_HEIGHT
            };
            th.max(crate::app::terminal::MIN_HEIGHT) + ISLAND_GAP
        } else {
            0.0
        };
        let l = &mut self.layout;
        l.pair_panel = Rect::default();
        l.pair_divider = Rect::default();
        if !shown {
            return;
        }
        let (left, right) = (ISLAND_MARGIN, l.window.right() - ISLAND_MARGIN);
        let bottom = l.editor.bottom();
        if full {
            let top = l.top_bar.bottom();
            let full_bottom = l.status.y;
            l.pair_panel = Rect::new(
                left,
                top,
                (right - left).max(0.0),
                (full_bottom - top).max(0.0),
            );
            return;
        }
        let room = l.editor.h - EDITOR_MIN - ISLAND_GAP;
        if room < PAIR_PANEL_MIN_HEIGHT {
            return;
        }
        let mut h = wanted.clamp(PAIR_PANEL_MIN_HEIGHT, room);
        if term_bottom {
            let term_min = crate::app::terminal::MIN_HEIGHT + ISLAND_GAP;
            let budget = (l.editor.h - EDITOR_MIN).max(0.0);
            let total_min = (PAIR_PANEL_MIN_HEIGHT + ISLAND_GAP) + term_min;
            let total_want = (h + ISLAND_GAP) + term_want;
            if total_want > budget && budget >= total_min {
                let extra = budget - total_min;
                let extra_want = (total_want - total_min).max(1.0);
                let pair_extra = (h - PAIR_PANEL_MIN_HEIGHT).max(0.0);
                h = (PAIR_PANEL_MIN_HEIGHT + extra * (pair_extra / extra_want))
                    .round()
                    .clamp(PAIR_PANEL_MIN_HEIGHT, room);
            }
        }
        let cut = ((h + ISLAND_GAP) * share).round();
        for rect in [
            &mut l.editor,
            &mut l.gutter,
            &mut l.text,
            &mut l.sidebar,
            &mut l.tree,
            &mut l.splitter,
        ] {
            rect.h = (rect.h - cut).max(0.0);
        }
        l.pair_panel = Rect::new(left, bottom - cut + ISLAND_GAP, (right - left).max(0.0), h);
        if share >= 1.0 {
            l.pair_divider = Rect::new(left, bottom - cut, (right - left).max(0.0), ISLAND_GAP);
        }
    }
}
