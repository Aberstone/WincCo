//! 实时双智能体结对编程会话控制器与界面状态。
//!
//! 本模块以低侵入插件方式挂载到 [`App`]，提供三阶段完整生命周期：
//! 1. **创建结对**：在侧栏或居中模态框中填写需求、选择 Agent A/B（`Codex` / `Agy`）、目标分支与可选验证命令；
//! 2. **一起开发**：后台线程托管 [`wincco_pair::PairSession`]，实时同步 `dev-worktree/` 与两位伙伴副本，
//!    驱动双轨状态（思考主导 + 实际编辑）、统一时间线跳转、代码选区补充以及 Zed 风格远端协同叠加层与跟随模式；
//! 3. **完成开发 · 交付分支**：后台收尾收敛并执行验证命令，弹出交付预览对话框，支持「继续开发」或
//!    「创建本地分支」并自动切回用户原始主仓库。

pub(crate) mod adapter;
pub(crate) mod follow;
pub(crate) mod multiline;
pub(crate) mod roster;
pub(crate) mod runtime;
pub(crate) mod sources;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::time::Instant;

use cpui_render::Rect;
use winc_core::Lines;
use winc_editor::Changes;
use winc_i18n::t;
use wincco_agent::HarnessTelemetry;
use wincco_pair::{JumpLocation, PairPeer, PeerPresence, SelectionContext, TargetPeer};
use winit::event::{ElementState, KeyEvent, MouseButton};
use winit::keyboard::{Key, NamedKey};

pub(crate) use adapter::AgentPreset;
pub(crate) use follow::FollowController;
pub(crate) use multiline::PairMultilineField;
pub(crate) use roster::{
    AgentEmployee, agents_root_dir, default_employees, delete_employee, employee_soul_path,
    load_or_seed_roster, match_saved_employee_soul, save_employee,
};
pub(crate) use runtime::{PairCommand, PairRuntimeHandle, PairSnapshot, PairUiMessage};
pub(crate) use sources::{
    AttachedFile, GitHubIssueDetail, GitHubIssueSummary, RequirementTab,
    assemble_requirement_brief, load_attached_file, suggested_branch_for_issue,
};

use super::{App, Focus, NoticeKind};
use crate::field::TextField;
use crate::layout::SidebarView;

/// 结对模块中当前激活的模态对话框类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PairModal {
    /// 第一阶段：「创建结对」居中对话框。
    Create,
    /// 第三阶段：「完成开发 · 交付分支」验证预览对话框。
    Delivery,
}

/// 结对模块中正在后台执行的耗时操作阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PairBusy {
    /// 正在创建三目录沙盒并启动双智能体。
    Starting,
    /// 正在收尾收敛并运行验证命令。
    Finishing,
    /// 正在生成单提交本地分支并清理沙盒。
    Delivering,
}

/// 结对界面中可持有 [`Focus::Pair`] 的输入框标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum PairFieldId {
    /// 创建表单：需求描述。
    #[default]
    Requirement,
    /// 创建表单：目标分支名。
    TargetBranch,
    /// 创建表单：可选验证命令。
    VerifyCommand,
    /// 侧栏底部：补充指令输入框。
    Composer,
    /// 交付预览模态框：提交信息输入框。
    CommitMessage,
}

/// 结对界面中记录的可点击命中目标（侧栏与模态框共用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PairHit {
    /// 聚焦指定输入框。
    Field(PairFieldId),
    /// 切换 Agent A 预设（Codex / Agy）。
    ToggleAgentA,
    /// 切换 Agent B 预设（Codex / Agy）。
    ToggleAgentB,
    /// 提交创建结对表单。
    SubmitCreate,
    /// 关闭当前结对模态框。
    CloseModal,
    /// 打开「完成开发」验证交付流程。
    RequestFinish,
    /// 中止当前结对会话并清理沙盒。
    AbortSession,
    /// 点击时间线中带跳转位置的条目（打开 `dev-worktree/` 文件并跳到目标行）。
    Jump(JumpLocation),
    /// 点击同步冲突条目（在编辑器中打开冲突文件以审阅合并）。
    OpenConflict(PathBuf),
    /// 切换补充指令的目标伙伴（双方 / Agent A / Agent B）。
    SetTarget(TargetPeer),
    /// 发送底部补充指令（有选区时连同选区上下文一并发送）。
    SendComposer,
    /// 点击交付预览中的变更文件（在编辑器中打开或选中查看差异）。
    DeliveryOpenFile(PathBuf),
    /// 交付预览中的「继续开发」按钮。
    DeliveryResume,
    /// 交付预览中的「创建本地分支」按钮。
    DeliveryCommit,
    /// 模态框卡片主体（用于拦截点击防止穿透到背景遮罩）。
    ModalSurface,
    /// 模态框外部遮罩区域（点击关闭非忙碌状态的模态框）。
    ModalScrim,
}

/// 第一阶段「创建结对」多来源需求表单状态。
pub(crate) struct PairCreateForm {
    /// 当前激活的需求来源标签页（描述 / 文件 / GitHub Issue）。
    #[allow(
        dead_code,
        reason = "供即将接入的新版 Agent 结对多来源工作台切换标签页"
    )]
    pub(crate) tab: RequirementTab,
    /// 多行开发需求输入框。
    pub(crate) requirement: PairMultilineField,
    /// 已关联的本地参考文档/代码文件列表。
    pub(crate) attached_files: Vec<AttachedFile>,
    /// GitHub Issue 检索输入框（`#123` / `owner/repo#123` / URL）。
    #[allow(
        dead_code,
        reason = "供即将接入的新版 Agent 结对 GitHub Issue 来源标签页绑定"
    )]
    pub(crate) issue_query: TextField,
    /// 当前仓库最近开放的 GitHub Issue 列表缓存。
    pub(crate) issues_list: Vec<GitHubIssueSummary>,
    /// 当前已拉取并选中的 GitHub Issue 完整详情。
    pub(crate) selected_issue: Option<GitHubIssueDetail>,
    /// 是否正在后台拉取仓库开放 Issue 列表。
    pub(crate) issues_loading: bool,
    /// 是否正在后台拉取单条 Issue 详情。
    pub(crate) issue_loading: bool,
    /// GitHub Issue 加载失败或未安装 `gh` 时的友好错误提示。
    pub(crate) issue_error: Option<String>,
    /// 目标本地分支名输入框。
    pub(crate) target_branch: TextField,
    /// 可选验证命令输入框。
    pub(crate) verify_command: TextField,
    /// 选中的 Agent A 员工 ID（对应 `PairState::roster`）。
    pub(crate) selected_employee_a: String,
    /// 选中的 Agent B 员工 ID（对应 `PairState::roster`）。
    pub(crate) selected_employee_b: String,
    /// Agent A 预设（与选中员工同步，默认 `Codex`）。
    pub(crate) agent_a: AgentPreset,
    /// Agent B 预设（与选中员工同步，默认 `Agy`）。
    pub(crate) agent_b: AgentPreset,
    /// 表单校验或启动错误提示。
    pub(crate) error: Option<String>,
}

impl Default for PairCreateForm {
    fn default() -> Self {
        let mut target_branch = TextField::default();
        target_branch.set_text("feature/pair-task");
        Self {
            tab: RequirementTab::Description,
            requirement: PairMultilineField::new(),
            attached_files: Vec::new(),
            issue_query: TextField::default(),
            issues_list: Vec::new(),
            selected_issue: None,
            issues_loading: false,
            issue_loading: false,
            issue_error: None,
            target_branch,
            verify_command: TextField::default(),
            selected_employee_a: "lingfeng".to_owned(),
            selected_employee_b: "zhiwu".to_owned(),
            agent_a: AgentPreset::Codex,
            agent_b: AgentPreset::Agy,
            error: None,
        }
    }
}

/// 挂在 [`App`] 上的结对编程完整界面状态。
pub(crate) struct PairState {
    /// 后台结对运行线程句柄（首次需要时按需启动）。
    runtime: Option<PairRuntimeHandle>,
    /// 持久化 Agent 员工花名册（首次打开结对视图时按需加载或播种）。
    pub(crate) roster: Vec<AgentEmployee>,
    /// 是否已从磁盘加载过员工花名册。
    pub(crate) roster_loaded: bool,
    /// 最近一次后台探测得到的本机 Codex 订阅/配额/模型遥测。
    pub(crate) codex_telemetry: Option<HarnessTelemetry>,
    /// 最近一次后台探测得到的本机 Antigravity 订阅/配额/模型遥测。
    pub(crate) agy_telemetry: Option<HarnessTelemetry>,
    /// 是否正在后台刷新本机 Harness 遥测。
    pub(crate) telemetry_loading: bool,
    /// 当前活跃结对会话的最新只读快照。
    pub(crate) snapshot: Option<PairSnapshot>,
    /// 结对启动前用户的主仓库根目录路径。
    pub(crate) original_repo_root: Option<PathBuf>,
    /// Zed 风格跟随模式与活跃淡出控制器。
    pub(crate) follow: FollowController,
    /// 当前打开的结对模态框。
    pub(crate) modal: Option<PairModal>,
    /// 当前正在后台执行的耗时阶段。
    pub(crate) busy: Option<PairBusy>,
    /// 第一阶段创建表单。
    pub(crate) form: PairCreateForm,
    /// 侧栏底部补充指令输入框。
    pub(crate) composer: TextField,
    /// 底部补充指令发送目标。
    pub(crate) composer_target: TargetPeer,
    /// 第三阶段交付预览中的提交信息输入框。
    pub(crate) commit_message: TextField,
    /// 第三阶段交付阶段的错误提示。
    pub(crate) delivery_error: Option<String>,
    /// 当前处于焦点状态的结对输入框。
    pub(crate) active_field: PairFieldId,
    /// 统一时间线的竖直滚动偏移（逻辑像素）。
    pub(crate) timeline_scroll: f32,
    /// 交付预览差异区的竖直滚动偏移（逻辑像素）。
    pub(crate) delivery_diff_scroll: f32,
    /// 交付预览测试输出区的竖直滚动偏移（逻辑像素）。
    pub(crate) delivery_test_scroll: f32,
    /// 本帧侧栏时间线区域的矩形（用于滚轮命中）。
    pub(crate) timeline_viewport: Rect,
    /// 本帧时间线内容总高度（用于滚动范围钳制）。
    pub(crate) timeline_content_h: f32,
    /// 本帧交付模态框差异预览区域与内容高度。
    pub(crate) delivery_diff_viewport: Rect,
    pub(crate) delivery_diff_content_h: f32,
    /// 本帧交付模态框测试输出区域与内容高度。
    pub(crate) delivery_test_viewport: Rect,
    pub(crate) delivery_test_content_h: f32,
    /// 本帧记录的侧栏与模态框可点击区域（靠后者命中优先级更高）。
    pub(crate) hits: Vec<(Rect, PairHit)>,
    /// 本帧记录的顶栏伙伴在场胶囊区域。
    pub(crate) top_bar_pills: Vec<(Rect, PairPeer)>,
}

impl Default for PairState {
    fn default() -> Self {
        Self {
            runtime: None,
            roster: Vec::new(),
            roster_loaded: false,
            codex_telemetry: None,
            agy_telemetry: None,
            telemetry_loading: false,
            snapshot: None,
            original_repo_root: None,
            follow: FollowController::default(),
            modal: None,
            busy: None,
            form: PairCreateForm::default(),
            composer: TextField::default(),
            composer_target: TargetPeer::Both,
            commit_message: TextField::default(),
            delivery_error: None,
            active_field: PairFieldId::Requirement,
            timeline_scroll: 0.0,
            delivery_diff_scroll: 0.0,
            delivery_test_scroll: 0.0,
            timeline_viewport: Rect::default(),
            timeline_content_h: 0.0,
            delivery_diff_viewport: Rect::default(),
            delivery_diff_content_h: 0.0,
            delivery_test_viewport: Rect::default(),
            delivery_test_content_h: 0.0,
            hits: Vec::new(),
            top_bar_pills: Vec::new(),
        }
    }
}

impl PairState {
    /// 每帧开始绘制前清空本帧命中缓存。
    pub(crate) fn clear_hits(&mut self) {
        self.hits.clear();
        self.top_bar_pills.clear();
        self.timeline_viewport = Rect::default();
        self.delivery_diff_viewport = Rect::default();
        self.delivery_test_viewport = Rect::default();
    }

    /// 记录一条可点击命中区域。
    pub(crate) fn push_hit(&mut self, rect: Rect, target: PairHit) {
        if rect.w > 0.0 && rect.h > 0.0 {
            self.hits.push((rect, target));
        }
    }

    /// 返回当前是否有活跃的结对会话。
    #[must_use]
    pub(crate) fn is_active(&self) -> bool {
        self.snapshot.is_some()
    }

    /// 返回当前是否打开了结对模态框。
    #[must_use]
    pub(crate) fn modal_open(&self) -> bool {
        self.modal.is_some()
    }

    /// 按字段标识返回对应的可变输入框引用。
    pub(crate) fn field_mut(&mut self, id: PairFieldId) -> &mut TextField {
        match id {
            PairFieldId::Requirement => self.form.requirement.field_mut(),
            PairFieldId::TargetBranch => &mut self.form.target_branch,
            PairFieldId::VerifyCommand => &mut self.form.verify_command,
            PairFieldId::Composer => &mut self.composer,
            PairFieldId::CommitMessage => &mut self.commit_message,
        }
    }

    /// 按员工 ID 查找花名册中的员工档案。
    #[must_use]
    pub(crate) fn employee_by_id(&self, id: &str) -> Option<&AgentEmployee> {
        self.roster.iter().find(|e| e.id == id)
    }

    /// 解析当前槽位（Agent A / Agent B）对应的有效员工档案（找不到时安全回退默认员工）。
    #[must_use]
    pub(crate) fn resolve_selected_employee(&self, peer: PairPeer) -> AgentEmployee {
        let (selected_id, fallback_preset) = match peer {
            PairPeer::AgentA => (&self.form.selected_employee_a, self.form.agent_a),
            PairPeer::AgentB => (&self.form.selected_employee_b, self.form.agent_b),
        };
        if let Some(found) = self.employee_by_id(selected_id) {
            let mut emp = found.clone();
            emp.harness = fallback_preset;
            return emp;
        }
        let defaults = default_employees();
        let idx = usize::from(peer == PairPeer::AgentB);
        let mut emp = defaults
            .into_iter()
            .nth(idx)
            .unwrap_or_else(|| default_employees().remove(0));
        emp.harness = fallback_preset;
        emp
    }

    /// 返回指定伙伴在当前主题 `Palette::badges` 中的颜色下标。
    #[must_use]
    pub(crate) fn peer_badge_index(&self, peer: PairPeer) -> usize {
        if let Some(snap) = &self.snapshot {
            match peer {
                PairPeer::AgentA => snap.agent_a_badge,
                PairPeer::AgentB => snap.agent_b_badge,
            }
        } else {
            self.resolve_selected_employee(peer).badge_index
        }
    }

    /// 返回指定伙伴的展示名称（例如 `"凌风 · Codex"` 或 `"A · Codex"`）。
    #[must_use]
    pub(crate) fn peer_pill_label(&self, peer: PairPeer) -> String {
        if let Some(snap) = &self.snapshot {
            let (name, preset) = match peer {
                PairPeer::AgentA => (snap.agent_a_name.as_str(), snap.agent_a_preset),
                PairPeer::AgentB => (snap.agent_b_name.as_str(), snap.agent_b_preset),
            };
            if name.trim().is_empty() {
                preset.peer_badge_label(peer)
            } else {
                format!("{} · {}", name.trim(), preset.label())
            }
        } else {
            let preset = match peer {
                PairPeer::AgentA => self.form.agent_a,
                PairPeer::AgentB => self.form.agent_b,
            };
            preset.peer_badge_label(peer)
        }
    }
}

impl App {
    /// 结对编程模块是否开启（默认开启，可通过配置 `pair.enabled = false` 关闭）。
    #[must_use]
    pub(crate) fn pair_enabled(&self) -> bool {
        self.config.module_pair != Some(false)
    }

    /// 结对编程模块开关变化后的清理与布局刷新：关闭时隐藏结对侧栏并关闭打开的结对对话框。
    pub(in crate::app) fn pair_module_changed(&mut self) {
        if !self.pair_enabled() {
            self.pair.modal = None;
            self.pair.follow.detach();
            if self.panels.sidebar.view == SidebarView::Pair {
                self.set_sidebar_view(SidebarView::Files);
            }
            if self.focus == Focus::Pair {
                self.set_focus(Focus::Editor);
            }
        }
        self.relayout();
        self.request_redraw();
    }

    /// 当前是否处于活跃结对会话中。
    #[must_use]
    pub(crate) fn pair_active(&self) -> bool {
        self.pair_enabled() && self.pair.is_active()
    }

    /// 当前是否打开了结对模态对话框。
    #[must_use]
    pub(crate) fn pair_modal_open(&self) -> bool {
        self.pair.modal_open()
    }

    /// 返回当前持有焦点的结对输入框（供 `App::focused_field` 统一委托）。
    pub(in crate::app) fn pair_focused_field(&mut self) -> Option<&mut TextField> {
        let id = self.pair.active_field;
        Some(self.pair.field_mut(id))
    }

    /// 确保后台结对运行线程已启动并返回发送句柄引用。
    fn ensure_pair_runtime(&mut self) -> &PairRuntimeHandle {
        if self.pair.runtime.is_none() {
            let proxy = self.link.proxy.clone();
            self.pair.runtime = Some(PairRuntimeHandle::spawn(proxy));
        }
        self.pair.runtime.as_ref().expect("刚初始化")
    }

    /// 懒加载（或首次自动播种）持久化 Agent 员工花名册。
    pub(in crate::app) fn pair_ensure_roster(&mut self) {
        if self.pair.roster_loaded {
            return;
        }
        self.pair.roster_loaded = true;
        self.pair.roster = match agents_root_dir() {
            Some(dir) => load_or_seed_roster(&dir),
            None => default_employees(),
        };
        if let Some(first) = self.pair.roster.first()
            && self
                .pair
                .employee_by_id(&self.pair.form.selected_employee_a)
                .is_none()
        {
            self.pair.form.selected_employee_a = first.id.clone();
            self.pair.form.agent_a = first.harness;
        }
        if let Some(second) = self.pair.roster.get(1).or_else(|| self.pair.roster.first())
            && self
                .pair
                .employee_by_id(&self.pair.form.selected_employee_b)
                .is_none()
        {
            self.pair.form.selected_employee_b = second.id.clone();
            self.pair.form.agent_b = second.harness;
        }
    }

    /// 触发后台刷新 Codex 与 Antigravity 的实时订阅、配额与模型列表遥测。
    pub(in crate::app) fn pair_refresh_telemetry(&mut self) {
        if self.pair.telemetry_loading {
            return;
        }
        self.pair.telemetry_loading = true;
        self.ensure_pair_runtime()
            .send(PairCommand::RefreshTelemetry);
        self.request_redraw();
    }

    /// 保存（新建或更新）一位 Agent 员工档案及 `CO-SOUL.md` 到磁盘，并同步内存花名册。
    #[allow(dead_code, reason = "供即将接入的新版 Agent 员工招募/编辑视图调用")]
    pub(in crate::app) fn pair_save_employee(
        &mut self,
        employee: AgentEmployee,
    ) -> Result<PathBuf, String> {
        self.pair_ensure_roster();
        let root = agents_root_dir().ok_or_else(|| "无法定位 Winc 用户配置目录".to_owned())?;
        let soul_path =
            save_employee(&root, &employee).map_err(|e| format!("保存员工档案失败：{e}"))?;
        if let Some(existing) = self.pair.roster.iter_mut().find(|e| e.id == employee.id) {
            *existing = employee;
        } else {
            self.pair.roster.push(employee);
        }
        self.request_redraw();
        Ok(soul_path)
    }

    /// 删除一位 Agent 员工（至少保留 1 名员工以免花名册为空）。
    #[allow(dead_code, reason = "供即将接入的新版 Agent 员工管理视图调用")]
    pub(in crate::app) fn pair_delete_employee(&mut self, id: &str) -> Result<(), String> {
        self.pair_ensure_roster();
        if self.pair.roster.len() <= 1 {
            return Err("至少需要保留一名 Agent 员工".to_owned());
        }
        let root = agents_root_dir().ok_or_else(|| "无法定位 Winc 用户配置目录".to_owned())?;
        delete_employee(&root, id).map_err(|e| format!("删除员工档案失败：{e}"))?;
        self.pair.roster.retain(|e| e.id != id);
        if let Some(first) = self.pair.roster.first() {
            if self.pair.form.selected_employee_a == id {
                self.pair.form.selected_employee_a = first.id.clone();
                self.pair.form.agent_a = first.harness;
            }
            if self.pair.form.selected_employee_b == id {
                let fallback = self.pair.roster.get(1).unwrap_or(first);
                self.pair.form.selected_employee_b = fallback.id.clone();
                self.pair.form.agent_b = fallback.harness;
            }
        }
        self.request_redraw();
        Ok(())
    }

    /// 在 Winc 主编辑器中直接打开指定员工的 `CO-SOUL.md` 文件，保存时将自动热重载到花名册。
    #[allow(
        dead_code,
        reason = "供即将接入的新版 Agent 员工编辑器「在编辑器中打开 CO-SOUL.md」按钮调用"
    )]
    pub(in crate::app) fn pair_open_employee_soul(&mut self, id: &str) {
        self.pair_ensure_roster();
        let Some(root) = agents_root_dir() else {
            return;
        };
        if let Some(emp) = self.pair.employee_by_id(id).cloned() {
            let _ = save_employee(&root, &emp);
        }
        let path = employee_soul_path(&root, id);
        self.open_path(&path);
        self.request_redraw();
    }

    /// 为指定结对槽位（Agent A 或 B）选择一名花名册员工。
    #[allow(dead_code, reason = "供即将接入的新版结对工作台员工选择器调用")]
    pub(in crate::app) fn pair_select_employee(&mut self, peer: PairPeer, employee_id: &str) {
        self.pair_ensure_roster();
        let Some((emp_id, harness)) = self
            .pair
            .employee_by_id(employee_id)
            .map(|e| (e.id.clone(), e.harness))
        else {
            return;
        };
        match peer {
            PairPeer::AgentA => {
                self.pair.form.selected_employee_a = emp_id;
                self.pair.form.agent_a = harness;
            }
            PairPeer::AgentB => {
                self.pair.form.selected_employee_b = emp_id;
                self.pair.form.agent_b = harness;
            }
        }
        self.request_redraw();
    }

    /// 将本地磁盘上的某份文本文件关联到本次结对任务的多来源需求中（自动去重）。
    pub(in crate::app) fn pair_attach_file(&mut self, path: &Path) {
        let repo_root = self.git.root.as_deref().or_else(|| self.editor.root());
        if self.pair.form.attached_files.iter().any(|f| f.path == path) {
            return;
        }
        match load_attached_file(path, repo_root) {
            Ok(attached) => {
                self.pair.form.attached_files.push(attached);
                self.pair.form.error = None;
            }
            Err(err) => {
                self.notify(NoticeKind::Warning, err);
            }
        }
        self.request_redraw();
    }

    /// 一键关联 Winc 编辑器中当前正打开的活动文件。
    #[allow(
        dead_code,
        reason = "供即将接入的新版多来源工作台「关联当前打开文件」按钮调用"
    )]
    pub(in crate::app) fn pair_attach_active_file(&mut self) {
        let Some(path) = self.editor.active().and_then(|doc| doc.path.clone()) else {
            self.notify(NoticeKind::Warning, "当前没有可关联的已保存文件");
            return;
        };
        self.pair_attach_file(&path);
    }

    /// 从本次结对任务中移除指定下标的关联文件。
    #[allow(dead_code, reason = "供即将接入的新版多来源工作台移除文件芯片调用")]
    pub(in crate::app) fn pair_remove_attached_file(&mut self, index: usize) {
        if index < self.pair.form.attached_files.len() {
            self.pair.form.attached_files.remove(index);
            self.request_redraw();
        }
    }

    /// 触发后台列出当前仓库的开放 GitHub Issues（`gh issue list`）。
    #[allow(
        dead_code,
        reason = "供即将接入的新版多来源工作台 GitHub Issue 标签页调用"
    )]
    pub(in crate::app) fn pair_list_github_issues(&mut self) {
        if self.pair.form.issues_loading {
            return;
        }
        let Some(repo_root) = self
            .git
            .root
            .clone()
            .or_else(|| self.editor.root().map(Path::to_path_buf))
        else {
            self.pair.form.issue_error = Some(t!("pair-no-folder").to_owned());
            self.request_redraw();
            return;
        };
        self.pair.form.issues_loading = true;
        self.pair.form.issue_error = None;
        self.ensure_pair_runtime()
            .send(PairCommand::ListGitHubIssues { repo_root });
        self.request_redraw();
    }

    /// 触发后台拉取单条 GitHub Issue 的完整正文与评论（`gh issue view`）。
    #[allow(
        dead_code,
        reason = "供即将接入的新版多来源工作台拉取指定 GitHub Issue 调用"
    )]
    pub(in crate::app) fn pair_fetch_github_issue(&mut self, reference: &str) {
        let trimmed = reference.trim();
        if trimmed.is_empty() || self.pair.form.issue_loading {
            return;
        }
        let Some(repo_root) = self
            .git
            .root
            .clone()
            .or_else(|| self.editor.root().map(Path::to_path_buf))
        else {
            self.pair.form.issue_error = Some(t!("pair-no-folder").to_owned());
            self.request_redraw();
            return;
        };
        self.pair.form.issue_loading = true;
        self.pair.form.issue_error = None;
        self.ensure_pair_runtime()
            .send(PairCommand::FetchGitHubIssue {
                repo_root,
                reference: trimmed.to_owned(),
            });
        self.request_redraw();
    }

    /// 展开侧栏并切换到「结对」视图。
    pub(in crate::app) fn show_pair(&mut self) {
        if !self.pair_enabled() {
            return;
        }
        self.pair_ensure_roster();
        if self.pair.codex_telemetry.is_none() && self.pair.agy_telemetry.is_none() {
            self.pair_refresh_telemetry();
        }
        self.set_sidebar(true);
        self.set_sidebar_view(SidebarView::Pair);
        self.pair.active_field = if self.pair.is_active() {
            PairFieldId::Composer
        } else {
            PairFieldId::Requirement
        };
        self.set_focus(Focus::Pair);
        self.request_redraw();
    }

    /// 打开第一阶段「创建结对」居中模态框（命令面板 `Action::CreatePair`）。
    pub(in crate::app) fn open_pair_create_modal(&mut self) {
        if !self.pair_enabled() {
            return;
        }
        self.pair_ensure_roster();
        if self.pair.codex_telemetry.is_none() && self.pair.agy_telemetry.is_none() {
            self.pair_refresh_telemetry();
        }
        self.pair.form.error = None;
        self.pair.modal = Some(PairModal::Create);
        self.pair.active_field = PairFieldId::Requirement;
        self.set_focus(Focus::Pair);
        self.request_redraw();
    }

    /// 将当前编辑器选区聚焦到结对侧栏底部补充输入框中，供用户输入指示并发送。
    pub(in crate::app) fn pair_send_selection(&mut self) {
        if !self.pair_active() {
            self.notify(NoticeKind::Warning, t!("pair-err-no-session"));
            return;
        }
        if self.pair_active_selection().is_none() {
            self.notify(NoticeKind::Warning, t!("pair-err-no-selection"));
            return;
        }
        self.set_sidebar(true);
        self.set_sidebar_view(SidebarView::Pair);
        self.pair.active_field = PairFieldId::Composer;
        self.set_focus(Focus::Pair);
        self.request_redraw();
    }

    /// 从当前活动编辑器文档提取相对于 `dev-worktree/` 的代码选区上下文。
    #[must_use]
    pub(crate) fn pair_active_selection(&self) -> Option<SelectionContext> {
        let snap = self.pair.snapshot.as_ref()?;
        let doc = self.editor.active()?;
        let path = doc.path.as_deref()?;
        if doc.selection.is_empty() {
            return None;
        }
        let rel = path.strip_prefix(&snap.dev_worktree).ok()?.to_path_buf();
        let text = doc.text();
        let (from, to) = (doc.selection.from(), doc.selection.to());
        let start_line = text.line_of(from) + 1;
        let end_line = text.line_of(to) + 1;
        let selected_text = text.substring(from, to);
        if selected_text.is_empty() {
            return None;
        }
        Some(SelectionContext {
            rel_path: rel,
            start_line,
            end_line,
            selected_text,
        })
    }

    /// 返回当前主仓库名称与基线分支/提交描述，供第一阶段创建界面的仓库信息行展示。
    #[must_use]
    pub(crate) fn pair_repo_summary(&self) -> Option<(String, String)> {
        let root = self
            .pair
            .original_repo_root
            .as_deref()
            .or(self.git.root.as_deref())
            .or_else(|| self.editor.root())?;
        let repo = winc_editor::display_name(root).into_owned();
        let base = self
            .git
            .status
            .as_ref()
            .and_then(|s| s.head.as_ref())
            .map(|h| match h {
                winc_editor::git::Head::Branch(name) => name.clone(),
                winc_editor::git::Head::Detached(sha) => sha.clone(),
            })
            .or_else(|| {
                self.pair
                    .snapshot
                    .as_ref()
                    .map(|s| s.base_oid.chars().take(7).collect())
            })
            .unwrap_or_else(|| "HEAD".to_owned());
        Some((repo, base))
    }

    /// 校验表单并向后台线程发起「创建结对」请求。
    pub(in crate::app) fn submit_pair_create(&mut self) {
        if self.pair.busy.is_some() {
            return;
        }
        self.pair_ensure_roster();
        let Some(requirement) = assemble_requirement_brief(
            self.pair.form.requirement.text(),
            &self.pair.form.attached_files,
            self.pair.form.selected_issue.as_ref(),
        ) else {
            self.pair.form.error = Some(t!("pair-err-empty-requirement").to_owned());
            self.pair.active_field = PairFieldId::Requirement;
            self.set_focus(Focus::Pair);
            self.request_redraw();
            return;
        };
        let target_branch = self.pair.form.target_branch.text().trim().to_owned();
        if target_branch.is_empty() {
            self.pair.form.error = Some(t!("pair-err-empty-branch").to_owned());
            self.pair.active_field = PairFieldId::TargetBranch;
            self.set_focus(Focus::Pair);
            self.request_redraw();
            return;
        }
        let Some(repo_root) = self
            .git
            .root
            .clone()
            .or_else(|| self.editor.root().map(Path::to_path_buf))
        else {
            self.pair.form.error = Some(t!("pair-no-folder").to_owned());
            self.request_redraw();
            return;
        };

        let verify_raw = self.pair.form.verify_command.text().trim().to_owned();
        let verify_command = (!verify_raw.is_empty()).then_some(verify_raw);
        let employee_a = self.pair.resolve_selected_employee(PairPeer::AgentA);
        let employee_b = self.pair.resolve_selected_employee(PairPeer::AgentB);

        self.pair.form.error = None;
        self.pair.busy = Some(PairBusy::Starting);
        self.pair.original_repo_root = Some(repo_root.clone());

        self.ensure_pair_runtime().send(PairCommand::Start {
            repo_root,
            target_branch,
            requirement,
            employee_a: Box::new(employee_a),
            employee_b: Box::new(employee_b),
            verify_command,
        });
        self.request_redraw();
    }

    /// 发起「完成开发」后台验证流程（`Action::PairFinish` 或侧栏按钮）。
    pub(in crate::app) fn pair_request_finish(&mut self) {
        if !self.pair_active() {
            self.notify(NoticeKind::Warning, t!("pair-err-no-session"));
            return;
        }
        if self.pair.busy.is_some() {
            return;
        }
        self.pair.busy = Some(PairBusy::Finishing);
        self.pair.delivery_error = None;
        let test_cmd = self.pair.form.verify_command.text().trim().to_owned();
        let test_command = (!test_cmd.is_empty()).then_some(test_cmd);
        self.ensure_pair_runtime()
            .send(PairCommand::RequestFinish { test_command });
        self.request_redraw();
    }

    /// 中止当前结对会话并清理沙盒。
    pub(in crate::app) fn pair_abort_session(&mut self) {
        if !self.pair.is_active() || self.pair.busy.is_some() {
            return;
        }
        self.pair.modal = None;
        self.pair.follow.reset();
        self.ensure_pair_runtime().send(PairCommand::Abort);
        self.request_redraw();
    }

    /// 切换 Zed 风格「跟随伙伴」模式（顶部栏胶囊点击或命令面板 `Action::PairFollowA/B`）。
    pub(in crate::app) fn pair_toggle_follow(&mut self, peer: PairPeer) {
        if !self.pair_active() {
            return;
        }
        let next = self.pair.follow.toggle(peer);
        if let Some(followed) = next {
            let label = self.pair.peer_pill_label(followed);
            self.flash(t!("pair-following-badge", peer = label));
            self.pair_apply_follow_jump();
        }
        self.request_redraw();
    }

    /// 当用户在编辑器中进行手动滚动、点击文本区或键盘移动/输入时，立即自动解除跟随模式。
    pub(in crate::app) fn pair_detach_follow(&mut self) {
        if self.pair.follow.detach() {
            self.request_redraw();
        }
    }

    /// 用户在编辑器中保存了某个文件时调用：
    /// 1. 若文件为 `<config_dir>/agents/<id>/CO-SOUL.md`，自动热重载对应员工的灵魂设定；
    /// 2. 若文件位于活跃会话的 `dev-worktree/`，立即通知 CRDT 引擎同步。
    pub(in crate::app) fn pair_file_saved(&mut self, path: Option<&Path>) {
        let Some(path) = path else {
            return;
        };
        if let Some(root) = agents_root_dir()
            && let Some((emp_id, updated_soul)) = match_saved_employee_soul(&root, path)
            && let Some(emp) = self.pair.roster.iter_mut().find(|e| e.id == emp_id)
        {
            emp.soul_markdown = updated_soul;
            self.request_redraw();
        }
        let Some(snap) = &self.pair.snapshot else {
            return;
        };
        if !path.starts_with(&snap.dev_worktree) {
            return;
        }
        if let Some(runtime) = &self.pair.runtime {
            runtime.send(PairCommand::NotifyDevSaved(path.to_path_buf()));
        }
    }

    /// 响应 [`super::UserEvent::Pair`]：排空后台线程消息、刷新文件树/已打开干净缓冲区与跟随跳转。
    pub(in crate::app) fn pair_poll_events(&mut self) {
        let messages = match &self.pair.runtime {
            Some(runtime) => runtime.drain(),
            None => return,
        };
        if messages.is_empty() {
            return;
        }

        for msg in messages {
            match msg {
                PairUiMessage::TelemetryReady { codex, agy } => {
                    self.pair.telemetry_loading = false;
                    self.pair.codex_telemetry = Some(*codex);
                    self.pair.agy_telemetry = Some(*agy);
                }
                PairUiMessage::GitHubIssuesListed(res) => {
                    self.pair.form.issues_loading = false;
                    match res {
                        Ok(list) => {
                            self.pair.form.issues_list = list;
                            self.pair.form.issue_error = None;
                        }
                        Err(err) => {
                            self.pair.form.issue_error = Some(err);
                        }
                    }
                }
                PairUiMessage::GitHubIssueFetched(res) => {
                    self.pair.form.issue_loading = false;
                    match res {
                        Ok(detail) => {
                            let cur_branch = self.pair.form.target_branch.text().trim();
                            if cur_branch.is_empty() || cur_branch == "feature/pair-task" {
                                self.pair
                                    .form
                                    .target_branch
                                    .set_text(&suggested_branch_for_issue(detail.number));
                            }
                            self.pair.form.selected_issue = Some(detail);
                            self.pair.form.issue_error = None;
                        }
                        Err(err) => {
                            self.pair.form.issue_error = Some(err);
                        }
                    }
                }
                PairUiMessage::Started(snapshot) => {
                    let dev_worktree = snapshot.dev_worktree.clone();
                    self.pair.busy = None;
                    self.pair.modal = None;
                    self.pair.form.error = None;
                    self.pair.follow.reset();
                    self.pair.timeline_scroll = 0.0;
                    self.pair.snapshot = Some(*snapshot);
                    self.switch_folder(&dev_worktree);
                    self.set_sidebar(true);
                    self.set_sidebar_view(SidebarView::Pair);
                    self.pair.active_field = PairFieldId::Composer;
                    self.set_focus(Focus::Pair);
                }
                PairUiMessage::Updated {
                    snapshot,
                    dev_paths_changed,
                    new_conflicts,
                } => {
                    let presences = snapshot.presences.clone();
                    self.pair.snapshot = Some(*snapshot);

                    if !dev_paths_changed.is_empty() {
                        self.pair_reload_synced_files(dev_paths_changed);
                    }
                    for rel in new_conflicts {
                        let path = rel.display().to_string();
                        self.notify(NoticeKind::Warning, t!("pair-notice-conflict", path = path));
                    }

                    let jump = self.pair.follow.update_presence(&presences, Instant::now());
                    if let Some((rel, line)) = jump {
                        self.pair_jump_to_rel(&rel, line);
                    }
                }
                PairUiMessage::FinishReady { snapshot, preview } => {
                    let branch = preview.target_branch.clone();
                    let req = self.pair.form.requirement.text().trim().to_owned();
                    let default_msg = if req.is_empty() {
                        format!("feat: complete {branch}")
                    } else {
                        let first_line = req.lines().next().unwrap_or(&req).trim();
                        format!("feat: {first_line}")
                    };
                    self.pair.commit_message.set_text(&default_msg);
                    self.pair.delivery_error = None;
                    self.pair.delivery_diff_scroll = 0.0;
                    self.pair.delivery_test_scroll = 0.0;
                    self.pair.busy = None;
                    self.pair.snapshot = Some(*snapshot);
                    self.pair.modal = Some(PairModal::Delivery);
                    self.pair.active_field = PairFieldId::CommitMessage;
                    self.set_focus(Focus::Pair);
                }
                PairUiMessage::Resumed(snapshot) => {
                    self.pair.busy = None;
                    self.pair.modal = None;
                    self.pair.delivery_error = None;
                    self.pair.snapshot = Some(*snapshot);
                    self.pair.active_field = PairFieldId::Composer;
                    self.set_focus(Focus::Pair);
                }
                PairUiMessage::Delivered(delivered) => {
                    self.pair.busy = None;
                    self.pair.modal = None;
                    self.pair.snapshot = None;
                    self.pair.follow.reset();
                    let repo_root = self
                        .pair
                        .original_repo_root
                        .take()
                        .unwrap_or_else(|| delivered.repo_root.clone());
                    self.switch_folder(&repo_root);
                    self.git_refresh();
                    let sha: String = delivered.commit_oid.chars().take(7).collect();
                    self.notify(
                        NoticeKind::Info,
                        t!(
                            "pair-notice-delivered",
                            branch = delivered.target_branch,
                            sha = sha
                        ),
                    );
                }
                PairUiMessage::Aborted { repo_root } => {
                    self.pair.busy = None;
                    self.pair.modal = None;
                    self.pair.snapshot = None;
                    self.pair.follow.reset();
                    let target = self.pair.original_repo_root.take().unwrap_or(repo_root);
                    self.switch_folder(&target);
                    self.flash(t!("pair-notice-aborted"));
                }
                PairUiMessage::Error { context, message } => {
                    self.pair.busy = None;
                    match context {
                        "start" => {
                            self.pair.form.error = Some(message.clone());
                        }
                        "deliver" | "finish" | "resume" => {
                            self.pair.delivery_error = Some(message.clone());
                        }
                        _ => {}
                    }
                    self.notify(NoticeKind::Error, message);
                }
            }
        }
        self.relayout();
        self.request_redraw();
    }

    /// 当三向 CRDT 引擎把 Agent A / B 的改动合并写入 `dev-worktree/` 后，刷新文件树并平滑重读
    /// 已打开的干净文档（不跟随时保留当前视口滚动位置）。
    fn pair_reload_synced_files(&mut self, paths: Vec<PathBuf>) {
        let saved_scroll = self
            .editor
            .active()
            .map(|d| (d.id, d.scroll_line, d.scroll_x));
        self.apply_changes(Changes {
            paths,
            ..Changes::default()
        });
        if self.pair.follow.following().is_none()
            && let Some((id, scroll_line, scroll_x)) = saved_scroll
            && let Some(doc) = self.editor.document_mut(id)
        {
            doc.scroll_line = scroll_line;
            doc.scroll_x = scroll_x;
        }
    }

    /// 立即按当前被跟随伙伴的在场位置执行一次跳转。
    fn pair_apply_follow_jump(&mut self) {
        let Some(snap) = &self.pair.snapshot else {
            return;
        };
        let presences = snap.presences.clone();
        if let Some((rel, line)) = self.pair.follow.update_presence(&presences, Instant::now()) {
            self.pair_jump_to_rel(&rel, line);
        }
    }

    /// 打开 `dev-worktree/<rel>` 并平滑滚动到 1-based `line`。
    #[allow(
        clippy::disallowed_methods,
        reason = "结对沙盒 dev-worktree 始终位于本机磁盘"
    )]
    pub(in crate::app) fn pair_jump_to_rel(&mut self, rel: &Path, line: usize) {
        let Some(snap) = &self.pair.snapshot else {
            return;
        };
        let abs = snap.dev_worktree.join(rel);
        if !abs.exists() {
            return;
        }
        let already_open = self
            .editor
            .active()
            .and_then(|d| d.path.as_deref())
            .is_some_and(|p| p == abs);
        if !already_open {
            self.open_path(&abs);
        }
        let target_line = line.saturating_sub(1);
        self.scroll_to_line(target_line, 0.35, false);
        self.request_redraw();
    }

    /// 发送侧栏底部的补充指令（当前活动文档有 `dev-worktree/` 选区时自动携带选区上下文）。
    fn pair_dispatch_composer(&mut self) {
        let instruction = self.pair.composer.text().trim().to_owned();
        if instruction.is_empty() || !self.pair_active() {
            return;
        }
        let target = self.pair.composer_target;
        let selection = self.pair_active_selection();
        self.pair.composer.set_text("");
        let cmd = match selection {
            Some(selection) => PairCommand::SendSelection {
                selection,
                instruction,
                target,
            },
            None => PairCommand::SendPrompt {
                instruction,
                target,
            },
        };
        self.ensure_pair_runtime().send(cmd);
        self.request_redraw();
    }

    /// 处理顶栏伙伴胶囊、结对侧栏与结对模态框的鼠标点击；命中并消费时返回 `true`。
    pub(in crate::app) fn pair_handle_click(
        &mut self,
        x: f32,
        y: f32,
        button: MouseButton,
    ) -> bool {
        if button != MouseButton::Left {
            return self.pair.modal_open();
        }

        // 1. 模态框打开时优先消费一切点击。
        if self.pair.modal_open() {
            if let Some(hit) = self
                .pair
                .hits
                .iter()
                .rev()
                .find(|(rect, _)| rect.contains(x, y))
                .map(|(_, h)| h.clone())
            {
                self.execute_pair_hit(hit);
            }
            return true;
        }

        // 2. 顶栏伙伴在场胶囊：点击切换 Follow Peer 模式。
        if let Some(peer) = self
            .pair
            .top_bar_pills
            .iter()
            .find(|(rect, _)| rect.contains(x, y))
            .map(|(_, p)| *p)
        {
            self.pair_toggle_follow(peer);
            return true;
        }

        // 3. 侧栏结对视图命中项。
        if self.panels.sidebar.view == SidebarView::Pair
            && self.layout.sidebar.contains(x, y)
            && let Some(hit) = self
                .pair
                .hits
                .iter()
                .rev()
                .find(|(rect, _)| rect.contains(x, y))
                .map(|(_, h)| h.clone())
        {
            self.execute_pair_hit(hit);
            return true;
        }

        false
    }

    /// 执行一条命中的 [`PairHit`] 动作。
    fn execute_pair_hit(&mut self, hit: PairHit) {
        match hit {
            PairHit::Field(id) => {
                self.pair.active_field = id;
                self.set_focus(Focus::Pair);
            }
            PairHit::ToggleAgentA => {
                self.pair.form.agent_a = self.pair.form.agent_a.toggle();
            }
            PairHit::ToggleAgentB => {
                self.pair.form.agent_b = self.pair.form.agent_b.toggle();
            }
            PairHit::SubmitCreate => self.submit_pair_create(),
            PairHit::CloseModal | PairHit::ModalScrim => {
                if self.pair.busy.is_none() {
                    self.pair.modal = None;
                    self.set_focus(Focus::Editor);
                }
            }
            PairHit::RequestFinish => self.pair_request_finish(),
            PairHit::AbortSession => self.pair_abort_session(),
            PairHit::Jump(loc) => {
                self.pair_detach_follow();
                self.pair_jump_to_rel(&loc.rel_path, loc.line);
            }
            PairHit::OpenConflict(rel) => {
                self.pair_detach_follow();
                self.pair_jump_to_rel(&rel, 1);
            }
            PairHit::SetTarget(target) => {
                self.pair.composer_target = target;
            }
            PairHit::SendComposer => self.pair_dispatch_composer(),
            PairHit::DeliveryOpenFile(rel) => {
                self.pair.modal = None;
                self.pair_jump_to_rel(&rel, 1);
            }
            PairHit::DeliveryResume => {
                if self.pair.busy.is_none() {
                    self.ensure_pair_runtime()
                        .send(PairCommand::ResumeDevelopment { extra_prompt: None });
                }
            }
            PairHit::DeliveryCommit => {
                if self.pair.busy.is_none() {
                    let msg = self.pair.commit_message.text().trim().to_owned();
                    let msg = if msg.is_empty() {
                        format!(
                            "feat: complete {}",
                            self.pair
                                .snapshot
                                .as_ref()
                                .map_or("pair-task", |s| s.target_branch.as_str())
                        )
                    } else {
                        msg
                    };
                    self.pair.busy = Some(PairBusy::Delivering);
                    self.pair.delivery_error = None;
                    self.ensure_pair_runtime().send(PairCommand::DeliverBranch {
                        commit_message: msg,
                    });
                }
            }
            PairHit::ModalSurface => {}
        }
        self.request_redraw();
    }

    /// 处理结对模态框和 `Focus::Pair` 下的特殊按键（`Escape` / `Enter` / `Tab`）；消费时返回 `true`。
    pub(in crate::app) fn pair_handle_key(&mut self, event: &KeyEvent) -> bool {
        if event.state != ElementState::Pressed {
            return false;
        }
        let modal = self.pair.modal;
        if modal.is_none() && self.focus != Focus::Pair {
            return false;
        }

        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                if modal.is_some() {
                    if self.pair.busy.is_none() {
                        self.pair.modal = None;
                        self.set_focus(Focus::Editor);
                        self.request_redraw();
                    }
                    return true;
                }
                if self.focus == Focus::Pair {
                    self.set_focus(Focus::Editor);
                    self.request_redraw();
                    return true;
                }
                false
            }
            Key::Named(NamedKey::Tab) => {
                let next = match (modal, self.pair.active_field) {
                    (Some(PairModal::Create), PairFieldId::Requirement) => {
                        PairFieldId::TargetBranch
                    }
                    (Some(PairModal::Create), PairFieldId::TargetBranch) => {
                        PairFieldId::VerifyCommand
                    }
                    (Some(PairModal::Create), _) => PairFieldId::Requirement,
                    (None, PairFieldId::Requirement) => PairFieldId::TargetBranch,
                    (None, PairFieldId::TargetBranch) => PairFieldId::VerifyCommand,
                    (None, PairFieldId::VerifyCommand) => PairFieldId::Requirement,
                    _ => self.pair.active_field,
                };
                self.pair.active_field = next;
                self.set_focus(Focus::Pair);
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::Enter) => match self.pair.active_field {
                PairFieldId::Composer => {
                    self.pair_dispatch_composer();
                    true
                }
                PairFieldId::Requirement => {
                    if self.pointer.modifiers.control_key() || self.pointer.modifiers.super_key() {
                        self.submit_pair_create();
                    } else {
                        self.pair.form.requirement.insert_newline();
                        self.request_redraw();
                    }
                    true
                }
                PairFieldId::TargetBranch | PairFieldId::VerifyCommand => {
                    self.submit_pair_create();
                    true
                }
                PairFieldId::CommitMessage if modal == Some(PairModal::Delivery) => {
                    self.execute_pair_hit(PairHit::DeliveryCommit);
                    true
                }
                _ => modal.is_some(),
            },
            _ => false,
        }
    }

    /// 处理结对时间线与交付预览模态框中的滚轮事件；消费时返回 `true`。
    pub(in crate::app) fn pair_handle_wheel(&mut self, x: f32, y: f32, dy: f32) -> bool {
        if self.pair.modal == Some(PairModal::Delivery) {
            if self.pair.delivery_test_viewport.contains(x, y) {
                let max = (self.pair.delivery_test_content_h - self.pair.delivery_test_viewport.h)
                    .max(0.0);
                self.pair.delivery_test_scroll =
                    (self.pair.delivery_test_scroll + dy).clamp(0.0, max);
                self.request_redraw();
                return true;
            }
            if self.pair.delivery_diff_viewport.contains(x, y) {
                let max = (self.pair.delivery_diff_content_h - self.pair.delivery_diff_viewport.h)
                    .max(0.0);
                self.pair.delivery_diff_scroll =
                    (self.pair.delivery_diff_scroll + dy).clamp(0.0, max);
                self.request_redraw();
                return true;
            }
            return true;
        }
        if self.pair.modal == Some(PairModal::Create) {
            return true;
        }
        if self.panels.sidebar.view == SidebarView::Pair
            && self.pair.timeline_viewport.contains(x, y)
        {
            let max = (self.pair.timeline_content_h - self.pair.timeline_viewport.h).max(0.0);
            self.pair.timeline_scroll = (self.pair.timeline_scroll + dy).clamp(0.0, max);
            self.request_redraw();
            return true;
        }
        false
    }

    /// 返回当前打开的文档若位于 `dev-worktree/` 时的相对路径，供编辑器协同叠加层匹配伙伴在场状态。
    #[must_use]
    pub(crate) fn pair_doc_rel_path(&self, index: usize) -> Option<PathBuf> {
        let snap = self.pair.snapshot.as_ref()?;
        let path = self.editor.documents.get(index)?.path.as_deref()?;
        path.strip_prefix(&snap.dev_worktree)
            .ok()
            .map(Path::to_path_buf)
    }

    /// 返回指定伙伴是否处于活跃协作中（用于状态展示）。
    #[must_use]
    pub(crate) fn pair_presences(&self) -> Option<&[PeerPresence; 2]> {
        self.pair.snapshot.as_ref().map(|s| &s.presences)
    }
}
