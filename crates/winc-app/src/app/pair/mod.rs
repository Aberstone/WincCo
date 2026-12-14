//! 实时双 Agent 结对编程会话控制器与界面状态（V3 统一架构）。
//!
//! 职责清晰解耦为三层：
//! 1. **底部停靠多标签面板（`PairPanel`）**：独立圆角岛位于文件树与主编辑岛下方，管理多张可关闭的任务标签
//!    （`[新建结对 ×]` / `[<branch> ×]` + `+` 新建），三栏水平展示「发起结对」「实时结对」「交付/已交付」；
//!    绝不劫持左侧文件树或主编辑岛代码标签；
//! 2. **唯一配置入口（`设置 › Agent 结对`）**：位于原生 `800×560` 设置卡片内，主列表管理 Agent 与实时
//!    「订阅与用量」（60fps 平滑旋转刷新图标 + 快速 `query_*_usage_only`），详情子页配置名称、颜色、客户端、
//!    模型、原生推理强度、Codex `速度`（`service_tier` / `Fast`）与 `CO-SOUL.md`；
//! 3. **主编辑岛协同叠加层（`editor_overlay` + `top_bar`）**：仅在活跃任务运行期间为主编辑岛中的
//!    `dev-worktree/` 代码文档叠加 Winc CPUI 实时协同伙伴光标、姓名旗标、7% 编辑范围底色、滚动条刻度与顶栏跟随胶囊。

pub(crate) mod adapter;
pub(crate) mod branches;
pub(crate) mod follow;
#[cfg(test)]
mod layout_tests;
pub(crate) mod multiline;
pub(crate) mod panel;
pub(crate) mod roster;
pub(crate) mod runtime;
pub(crate) mod sources;
#[cfg(test)]
mod tests;

use std::path::{Component, Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use cpui_render::Rect;
use winc_core::Lines;
use winc_editor::Changes;
use winc_i18n::t;
use wincco_agent::{HarnessTelemetry, ServiceTierOption, format_reset_clock};
use wincco_pair::{
    JumpLocation, PairPeer, PeerPresence, SelectionContext, TargetPeer, TimelineEventKind,
};
use winit::event::{ElementState, KeyEvent, MouseButton};
use winit::keyboard::{Key, NamedKey};

pub(crate) use adapter::AgentPreset;
pub(crate) use branches::{DiscoveredBranches, discover_from_git_state, merge_branch_sources};
pub(crate) use follow::FollowController;
pub(crate) use multiline::PairMultilineField;
pub(crate) use panel::{PAIR_PANEL_HEADER, PairTaskStage, PairTaskTab};
pub(crate) use roster::{
    AgentEmployee, agents_root_dir, allocate_employee_id, default_employees, delete_employee,
    employee_soul_path, load_or_seed_roster, match_saved_employee_soul, normalize_model_and_effort,
    normalize_service_tier, save_employee,
};
pub(crate) use runtime::{PairCommand, PairRuntimeHandle, PairSnapshot, PairUiMessage};
pub(crate) use sources::{
    AttachedFile, GitHubIssueDetail, GitHubIssueSummary, assemble_requirement_brief,
    load_attached_file, suggested_branch_for_issue,
};

use super::animation::Clock;
use super::workspace::files::Pick;
use super::{App, Focus, NoticeKind};
use crate::field::TextField;
use crate::layout::SettingsPage;

/// 刷新图标顺时针旋转速度（每秒 1.25 圈，即 800ms 一圈）。
pub(crate) const REFRESH_SPIN_SPEED: f32 = 1.25;

/// 结对运行态时间线的轨道筛选状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum PairTimelineFilter {
    /// 显示全部事件。
    #[default]
    All,
    /// 仅显示思考主导相关事件（方案、反例、约定、用户指令等）。
    Thought,
    /// 仅显示实际编辑活动相关事件（代码编辑）。
    Edit,
}

/// 「添加文件」选择器弹窗内的三个来源分段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum FilePickerTab {
    /// 当前在 Winc 编辑器中打开的标签页。
    #[default]
    OpenTabs,
    /// 当前仓库工作目录内的文本文件。
    ProjectFiles,
    /// 通过系统文件对话框挑选的本机文本文件。
    LocalFile,
}

/// 来源预览或移除操作所指向的条目类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceKind {
    /// 已关联的 GitHub Issue。
    Issue,
    /// 已关联的本地/项目文件在 `attached_files` 中的下标。
    File(usize),
}

/// 「设置 › Agent 结对」页面当前所处的视图层级。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SettingsAgentView {
    /// 查看/编辑已有 Agent（以稳定 ID 定位）。
    Existing(String),
    /// 新建 Agent 空白表单。
    New,
}

/// 结对模块当前激活的浮层或锚定下拉菜单类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PairModal {
    /// 设置详情页内锚定下拉：客户端（`Codex` / `Antigravity`）。
    ClientPicker,
    /// 设置详情页内锚定下拉：模型。
    ModelPicker,
    /// 设置详情页内锚定下拉：客户端原生推理强度。
    EffortPicker,
    /// 设置详情页内锚定下拉：Codex 服务加速档位（如 `默认` / `Fast`）。
    ServiceTierPicker,
    /// 右侧面板「发起结对」内锚定下拉：为指定席位选择 Agent（底部含 `+ 新建 Agent`）。
    AgentSlotDropdown(PairPeer),
    /// 右侧面板「发起结对」内锚定下拉：选择创建工作树沙盒所基于的 Git 基线分支。
    BaseBranchDropdown,
    /// 右侧面板「实时结对」补充要求底栏下拉：选择接收人（`双方` / Agent A / Agent B）。
    RecipientDropdown,
    /// `560px` 模态框：添加需求文件（打开的标签 / 项目文件 / 本地文件）。
    FilePicker,
    /// `560px` 模态框：检索并添加 GitHub Issue。
    IssuePicker,
    /// `560px` 模态框：只读查看单条已添加来源的正文或任务需求摘要。
    SourcePreview(SourceKind),
    /// `560px` 模态框：只读查看当前任务的完整需求原文。
    RequirementPreview,
    /// `460px` 模态框：只读查看当前任务 RGA CRDT 三副本自动收敛同步状态。
    SyncStatus,
    /// `460px` 模态框：关闭运行中/待交付标签前的停止与清理确认。
    ConfirmCloseTab { task_id: u64, branch: String },
}

impl PairModal {
    /// 该浮层是否属于「设置 › Agent 结对」内部弹出的下拉菜单（绘制于设置卡片之上并由设置优先消费）。
    #[must_use]
    pub(crate) const fn is_settings_dropdown(&self) -> bool {
        matches!(
            self,
            Self::ClientPicker | Self::ModelPicker | Self::EffortPicker | Self::ServiceTierPicker
        )
    }

    /// 该浮层是否为无全屏深色遮罩的轻量锚定下拉菜单。
    #[must_use]
    pub(crate) const fn is_anchored_dropdown(&self) -> bool {
        matches!(
            self,
            Self::ClientPicker
                | Self::ModelPicker
                | Self::EffortPicker
                | Self::ServiceTierPicker
                | Self::AgentSlotDropdown(_)
                | Self::BaseBranchDropdown
                | Self::RecipientDropdown
        )
    }
}

/// 结对任务中正在后台执行的耗时操作阶段。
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
    /// 底部面板「发起结对」：多行需求描述。
    #[default]
    Requirement,
    /// 底部面板「发起结对」：分支名称。
    TargetBranch,
    /// 底部面板「发起结对」：验证命令。
    VerifyCommand,
    /// 底部/右侧面板「实时结对」：多行补充要求输入框。
    Composer,
    /// 右侧面板「交付」：可编辑的目标分支输入框。
    DeliveryBranch,
    /// 右侧面板「交付」：提交信息输入框。
    CommitMessage,
    /// 设置详情页「Agent」：名称输入框。
    EmployeeName,
    /// 「添加文件」弹窗：路径过滤输入框。
    FileFilter,
    /// 「GitHub Issue」弹窗：编号 / URL 输入框。
    IssueQuery,
}

/// 结对面板、设置页与浮层的统一可点击命中目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PairHit {
    /// 聚焦指定输入框。
    Field(PairFieldId),
    /// 底部面板标签栏：切换到指定任务标签。
    Tab(u64),
    /// 底部面板标签栏：点击标签内 `×` 关闭该任务标签。
    CloseTab(u64),
    /// 面板标签栏：点击 `+` 新建空白「新建结对」草稿标签。
    NewTab,
    /// 面板「结对 Agent」栏头：点击「管理」打开「设置 › Agent 结对」。
    OpenPairSettings,
    /// 底部面板「发起结对」：打开席位 A/B 的 Agent 选择下拉菜单。
    OpenAgentSlotDropdown(PairPeer),
    /// 底部面板「发起结对」：打开「基于」基线分支选择下拉菜单。
    OpenBaseBranchDropdown,
    /// 底部面板「发起结对」：选中基线分支（`None` 表示跟随当前仓库 `HEAD`）。
    SelectBaseBranch(Option<String>),
    /// 底部面板「发起结对」：为指定席位指派 Agent ID。
    AssignEmployee { peer: PairPeer, id: String },
    /// 跳转到「设置 › Agent 结对 › 新建 Agent」（可选保存后回填指定任务席位）。
    OpenNewAgentInSettings(Option<(u64, PairPeer)>),
    /// 打开「添加文件」弹窗。
    OpenFilePicker,
    /// 切换「添加文件」弹窗中的来源分段。
    SetFilePickerTab(FilePickerTab),
    /// 关联指定路径的文件到当前任务需求。
    AttachFilePath(PathBuf),
    /// 打开系统原生文件选择器（`Pick::PairAttachment`）。
    BrowseLocalFile,
    /// 打开「GitHub Issue」弹窗。
    OpenIssuePicker,
    /// 按输入框中的引用拉取 GitHub Issue。
    FetchIssueFromInput,
    /// 点击列表中的某条开放 Issue 编号进行拉取关联。
    FetchIssueNumber(u64),
    /// 预览某项已添加来源。
    PreviewSource(SourceKind),
    /// 预览当前运行/交付任务的完整需求正文。
    PreviewRequirement,
    /// 移除某项已添加来源。
    RemoveSource(SourceKind),
    /// 提交创建结对表单。
    SubmitCreate,
    /// 面板「实时结对」：点击伙伴行切换编辑器内跟随状态。
    ToggleFollowPeer(PairPeer),
    /// 面板「实时结对」：点击「✓ 已同步」打开只读 RGA CRDT 三副本同步状态弹窗。
    OpenSyncStatus,
    /// 面板「实时结对」：点击时间线标题旁「最新」按钮立即跳至底部并恢复粘底跟随。
    TimelineJumpLatest,
    /// 面板「实时结对」：切换时间线轨道筛选器。
    SetTimelineFilter(PairTimelineFilter),
    /// 面板「实时结对」：移除当前活动编辑器选区芯片。
    DismissSelectionChip,
    /// 底部面板「实时结对」：打开接收人下拉菜单。
    OpenRecipientDropdown,
    /// 底部面板「实时结对」：设置补充要求接收人。
    SetTarget(TargetPeer),
    /// 底部面板「实时结对」：发送补充要求。
    SendComposer,
    /// 底部面板「实时结对」：进入「完成开发」收敛与验证流程。
    RequestFinish,
    /// 底部面板「交付」：重新运行验证命令。
    Reverify,
    /// 底部面板「实时结对 / 交付」：点击时间线条目定位上方主编辑器文件与行号。
    Jump(JumpLocation),
    /// 底部面板「交付」：点击变更文件在主编辑器打开该文件/差异。
    DeliveryOpenFile(PathBuf),
    /// 底部面板「交付」：恢复继续开发。
    DeliveryResume,
    /// 底部面板「交付」：创建单提交本地分支。
    DeliveryCommit,
    /// 底部面板「已交付」：打开 Git 日志定位已交付分支。
    LocateDeliveredBranch,
    /// 确认停止并关闭运行中的任务标签。
    ConfirmCloseTab(u64),
    /// 设置页主列表：点击某位 Agent 进入详情子页。
    SettingsSelectAgent(String),
    /// 设置页详情：点击面包屑「Agent 结对」返回主列表。
    SettingsBackToList,
    /// 设置页详情：选择徽章颜色下标。
    SetEmployeeBadge(usize),
    /// 设置页详情：打开「客户端」下拉菜单。
    OpenClientPicker,
    /// 设置页详情：选中客户端。
    PickClient(AgentPreset),
    /// 设置页详情：打开「模型」下拉菜单。
    OpenModelPicker,
    /// 设置页详情：选中模型。
    PickModel(Option<String>),
    /// 设置页详情：打开「推理强度」下拉菜单。
    OpenEffortPicker,
    /// 设置页详情：选中客户端原生推理强度。
    PickEffort(Option<String>),
    /// 设置页详情：打开 Codex「速度」下拉菜单。
    OpenServiceTierPicker,
    /// 设置页详情：选中 Codex 服务加速档位（`None` 为默认档位）。
    PickServiceTier(Option<String>),
    /// 设置页：手动快速刷新订阅与用量（`None` 刷新全部，`Some` 仅刷新指定客户端）。
    RefreshTelemetryUsage(Option<AgentPreset>),
    /// 设置页详情：点击 `CO-SOUL.md` 的「编辑」关闭设置并在主编辑器打开原生 Markdown 标签。
    OpenEmployeeSoul,
    /// 设置页详情：保存新建或修改后的 Agent。
    SaveEmployee,
    /// 设置页详情：取消编辑返回主列表。
    CancelEmployee,
    /// 设置页详情：点击「移除」进入原位确认态。
    AskRemoveEmployee,
    /// 设置页详情：取消原位移除确认。
    CancelRemoveEmployee,
    /// 设置页详情：确认移除该 Agent。
    ConfirmRemoveEmployee,
    /// 关闭当前弹窗或下拉菜单。
    CloseModal,
    /// 浮层卡片主体（拦截点击防止穿透到背景遮罩）。
    ModalSurface,
    /// 浮层外部遮罩区域（点击仅关闭当前浮层或下拉菜单）。
    ModalScrim,
}

/// 「设置 › Agent 结对 › <Name>」编辑草稿。
#[derive(Debug, Clone)]
pub(crate) struct EmployeeDraft {
    /// `Some(id)` 编辑已有 Agent；`None` 表示新建 Agent。
    pub(crate) editing_id: Option<String>,
    /// 名称输入框。
    pub(crate) name: TextField,
    /// 角色定位（兼容后端字段保留）。
    pub(crate) role_title: String,
    /// 徽章色下标（`0..winc_config::BADGE_COLORS`）。
    pub(crate) badge_index: usize,
    /// 绑定的客户端（`Codex` / `Antigravity`）。
    pub(crate) harness: AgentPreset,
    /// 固定基础模型 ID（`None` 表示使用客户端默认）。
    pub(crate) model: Option<String>,
    /// 客户端原生推理强度（`None` 表示 `"default"`）。
    pub(crate) effort: Option<String>,
    /// Codex 服务加速档位 ID（如 `"priority"` 表示 `Fast`；非 Codex 或默认档位为 `None`）。
    pub(crate) service_tier: Option<String>,
    /// `CO-SOUL.md` 提示词内容缓存。
    pub(crate) soul_markdown: String,
    /// 校验失败时的简短错误提示。
    pub(crate) error: Option<String>,
}

impl Default for EmployeeDraft {
    fn default() -> Self {
        Self::new_agent(0)
    }
}

impl EmployeeDraft {
    /// 从已有 Agent 档案初始化编辑草稿（自动归一化旧版 Agy 变体 ID 与 Codex 速度档位）。
    #[must_use]
    pub(crate) fn from_employee(emp: &AgentEmployee) -> Self {
        let mut name = TextField::default();
        name.set_text(&emp.name);
        let (model, effort) =
            normalize_model_and_effort(emp.harness, emp.model.clone(), emp.effort.clone());
        let service_tier = normalize_service_tier(emp.harness, emp.service_tier.clone());
        Self {
            editing_id: Some(emp.id.clone()),
            name,
            role_title: emp.role_title.clone(),
            badge_index: emp.badge_index % winc_config::BADGE_COLORS,
            harness: emp.harness,
            model,
            effort,
            service_tier,
            soul_markdown: emp.soul_markdown.clone(),
            error: None,
        }
    }

    /// 创建空白「新建 Agent」草稿。
    #[must_use]
    pub(crate) fn new_agent(badge_index: usize) -> Self {
        Self {
            editing_id: None,
            name: TextField::default(),
            role_title: String::new(),
            badge_index: badge_index % winc_config::BADGE_COLORS,
            harness: AgentPreset::Codex,
            model: None,
            effort: Some("high".to_owned()),
            service_tier: None,
            soul_markdown: concat!(
                "# 工作约定\n",
                "\n",
                "- 先确认验收条件，再提出可验证的方案。\n",
                "- 仅在方案影响同伴时，发送简短提议或反例。\n",
                "- 结束前说明改动范围、测试结果与剩余风险。\n",
            )
            .to_owned(),
            error: None,
        }
    }

    /// 构造用于预览徽章头像的临时 [`AgentEmployee`]。
    #[must_use]
    pub(crate) fn preview_employee(&self) -> AgentEmployee {
        let name = self.name.text().trim();
        AgentEmployee {
            id: self.editing_id.clone().unwrap_or_else(|| "new".to_owned()),
            name: if name.is_empty() {
                "Agent".to_owned()
            } else {
                name.to_owned()
            },
            role_title: self.role_title.clone(),
            badge_index: self.badge_index % winc_config::BADGE_COLORS,
            harness: self.harness,
            model: self.model.clone(),
            effort: self.effort.clone(),
            service_tier: self.service_tier.clone(),
            soul_markdown: self.soul_markdown.clone(),
        }
    }
}

/// 单个任务标签的「发起结对」组合需求表单状态。
#[derive(Debug, Clone)]
pub(crate) struct PairCreateForm {
    /// 多行需求描述文本（原生支持回车换行与光标编辑）。
    pub(crate) requirement: PairMultilineField,
    /// 已关联的本地/项目/已打开文件列表。
    pub(crate) attached_files: Vec<AttachedFile>,
    /// 已关联的 GitHub Issue 详情（最多 1 条）。
    pub(crate) selected_issue: Option<GitHubIssueDetail>,
    /// 「添加文件」弹窗当前分段。
    pub(crate) file_picker_tab: FilePickerTab,
    /// 「添加文件」弹窗路径搜索框。
    pub(crate) file_filter: TextField,
    /// 「GitHub Issue」弹窗输入框（支持 `#123`、`owner/repo#123`、完整 URL）。
    pub(crate) issue_query: TextField,
    /// 后台加载的仓库开放 Issue 列表。
    pub(crate) issues_list: Vec<GitHubIssueSummary>,
    /// 是否正在加载开放 Issue 列表。
    pub(crate) issues_loading: bool,
    /// 是否正在拉取单个 GitHub Issue 详情。
    pub(crate) issue_loading: bool,
    /// GitHub Issue 拉取失败提示。
    pub(crate) issue_error: Option<String>,
    /// 席位 A 选中的 Agent 档案 ID。
    pub(crate) selected_employee_a: String,
    /// 席位 B 选中的 Agent 档案 ID。
    pub(crate) selected_employee_b: String,
    /// 席位 A/B 的客户端回退值。
    pub(crate) agent_a: AgentPreset,
    pub(crate) agent_b: AgentPreset,
    /// 用户显式选择的基线分支/引用（`None` 表示跟随当前仓库 `HEAD`）。
    pub(crate) base_ref: Option<String>,
    /// 选定 `base_ref` 时对应的仓库根目录，用于在切换工作区仓库后自动复位。
    pub(crate) base_ref_repo: Option<PathBuf>,
    /// 目标本地交付分支名。
    pub(crate) target_branch: TextField,
    /// 可选验证命令。
    pub(crate) verify_command: TextField,
    /// 表单校验或启动失败的错误提示。
    pub(crate) error: Option<String>,
}

impl Default for PairCreateForm {
    fn default() -> Self {
        let mut target_branch = TextField::default();
        target_branch.set_text("feature/pair-task");
        Self {
            requirement: PairMultilineField::default(),
            attached_files: Vec::new(),
            selected_issue: None,
            file_picker_tab: FilePickerTab::OpenTabs,
            file_filter: TextField::default(),
            issue_query: TextField::default(),
            issues_list: Vec::new(),
            issues_loading: false,
            issue_loading: false,
            issue_error: None,
            selected_employee_a: "lingfeng".to_owned(),
            selected_employee_b: "zhiwu".to_owned(),
            agent_a: AgentPreset::Codex,
            agent_b: AgentPreset::Agy,
            base_ref: None,
            base_ref_repo: None,
            target_branch,
            verify_command: TextField::default(),
            error: None,
        }
    }
}

/// 挂载到 [`App`] 的完整结对编程界面状态。
pub struct PairState {
    /// 后台工作线程句柄（懒启动）。
    pub(crate) runtime: Option<PairRuntimeHandle>,
    /// 右侧停靠面板是否展开。
    pub(crate) panel_open: bool,
    /// 用户拖动设置的右侧面板宽度（逻辑像素）；`None` 使用默认宽度 `392.0`。
    pub(crate) panel_width: Option<f32>,
    /// 面板展开/收起平滑动画（起始露出比例与时钟）。
    pub(crate) panel_motion: Option<(f32, Clock)>,
    /// 记录产生过退役沙盒的主仓库根目录，供关闭 `.pair/` 编辑器标签时异步清扫。
    pub(crate) retired_repo_roots: Vec<PathBuf>,
    /// 底部面板管理的多张任务标签页。
    pub(crate) tabs: Vec<PairTaskTab>,
    /// 当前选中的任务标签 ID。
    pub(crate) active_tab_id: u64,
    /// 下一张新建任务标签的稳定 ID。
    pub(crate) next_tab_id: u64,
    /// 已加载的持久化 Agent 列表。
    pub(crate) roster: Vec<AgentEmployee>,
    /// 是否已完成首次懒加载。
    pub(crate) roster_loaded: bool,
    /// 当前「设置 › Agent 结对」子页路由（`None` 为主列表，`Some` 为详情或新建）。
    pub(crate) settings_detail: Option<SettingsAgentView>,
    /// 详情页标题右侧「移除」原位确认状态。
    pub(crate) settings_confirm_remove: bool,
    /// 若用户从任务席位下拉点击「+ 新建 Agent」进入设置，保存后自动回填该 `(task_id, peer)`。
    pub(crate) settings_return_slot: Option<(u64, PairPeer)>,
    /// 设置详情页当前编辑草稿。
    pub(crate) employee_draft: EmployeeDraft,
    /// 设置「Agent 结对」页内容总高度（供原生设置滚动条与滚轮裁剪使用）。
    pub(crate) settings_content_h: f32,
    /// 实时探测到的 Codex / Antigravity 订阅、配额与模型快照。
    pub(crate) codex_telemetry: Option<HarnessTelemetry>,
    pub(crate) agy_telemetry: Option<HarnessTelemetry>,
    /// Codex / Antigravity 在途刷新开始时刻（`Some` 时以 60fps 顺时针旋转刷新图标，完成即清零）。
    pub(crate) codex_refresh_started: Option<Instant>,
    pub(crate) agy_refresh_started: Option<Instant>,
    /// 当前项目目录扫描缓存的候选文件路径（`(abs_path, rel_display)`）。
    pub(crate) project_files: Vec<(PathBuf, String)>,
    /// 当前仓库后台探测到的基线分支缓存（即使 `config.git_enabled` 关闭也可用）。
    pub(crate) base_branches_repo: Option<PathBuf>,
    pub(crate) base_branches: DiscoveredBranches,
    pub(crate) base_branches_loading: bool,
    /// 伙伴跟随控制器（用于主编辑器顶栏胶囊与自动跳转）。
    pub(crate) follow: FollowController,
    /// 当前打开的模态对话框或锚定下拉菜单。
    pub(crate) modal: Option<PairModal>,
    /// 当前获得 [`Focus::Pair`] 的输入框标识。
    pub(crate) active_field: PairFieldId,
    /// 当前打开的下拉菜单键盘高亮下标（支持 `↑`/`↓`/`Enter` 选择）。
    pub(crate) dropdown_index: Option<usize>,
    /// 当前锚定下拉菜单的锚点矩形。
    pub(crate) dropdown_anchor: Rect,
    /// 模态对话框或下拉菜单内部滚动状态。
    pub(crate) modal_scroll: f32,
    pub(crate) modal_viewport: Rect,
    pub(crate) modal_content_h: f32,
    /// 需求多行框与补充要求多行框本帧矩形（用于优先响应内部滚动）。
    pub(crate) requirement_rect: Rect,
    pub(crate) composer_rect: Rect,
    /// 各控件本帧锚点矩形（供点击打开锚定下拉菜单时对齐位置）。
    pub(crate) client_row_rect: Rect,
    pub(crate) model_row_rect: Rect,
    pub(crate) effort_row_rect: Rect,
    pub(crate) service_tier_row_rect: Rect,
    pub(crate) agent_slot_rects: [Rect; 2],
    pub(crate) base_branch_rect: Rect,
    pub(crate) recipient_rect: Rect,
    /// 本帧记录的底部面板可点击区域（仅当面板可见且未被隐藏时收集）。
    pub(crate) panel_hits: Vec<(Rect, PairHit)>,
    /// 本帧记录的「设置 › Agent 结对」页面可点击区域（与底部面板完全隔离）。
    pub(crate) settings_hits: Vec<(Rect, PairHit)>,
    /// 本帧记录的顶层浮层/下拉菜单可点击区域（优先级最高，仅含视口内可见行）。
    pub(crate) dropdown_hits: Vec<(Rect, PairHit)>,
    /// 本帧锚定下拉菜单的完整可选条目（含视口外滚动行，格式 `(content_top, content_bottom, hit)`），
    /// 保证键盘 `↑`/`↓`/`Enter` 索引、高亮行与自动滚入视口完全一致。
    pub(crate) dropdown_items: Vec<(f32, f32, PairHit)>,
    /// 本帧记录的主编辑器顶栏伙伴在场胶囊区域。
    pub(crate) top_bar_pills: Vec<(Rect, PairPeer)>,
}

impl Default for PairState {
    fn default() -> Self {
        Self {
            runtime: None,
            panel_open: false,
            panel_width: None,
            panel_motion: None,
            retired_repo_roots: Vec::new(),
            tabs: Vec::new(),
            active_tab_id: 0,
            next_tab_id: 1,
            roster: Vec::new(),
            roster_loaded: false,
            settings_detail: None,
            settings_confirm_remove: false,
            settings_return_slot: None,
            employee_draft: EmployeeDraft::default(),
            settings_content_h: 0.0,
            codex_telemetry: None,
            agy_telemetry: None,
            codex_refresh_started: None,
            agy_refresh_started: None,
            project_files: Vec::new(),
            base_branches_repo: None,
            base_branches: DiscoveredBranches::default(),
            base_branches_loading: false,
            follow: FollowController::default(),
            modal: None,
            active_field: PairFieldId::Requirement,
            dropdown_index: None,
            dropdown_anchor: Rect::default(),
            modal_scroll: 0.0,
            modal_viewport: Rect::default(),
            modal_content_h: 0.0,
            requirement_rect: Rect::default(),
            composer_rect: Rect::default(),
            client_row_rect: Rect::default(),
            model_row_rect: Rect::default(),
            effort_row_rect: Rect::default(),
            service_tier_row_rect: Rect::default(),
            agent_slot_rects: [Rect::default(); 2],
            base_branch_rect: Rect::default(),
            recipient_rect: Rect::default(),
            panel_hits: Vec::new(),
            settings_hits: Vec::new(),
            dropdown_hits: Vec::new(),
            dropdown_items: Vec::new(),
            top_bar_pills: Vec::new(),
        }
    }
}

impl PairState {
    /// 每帧开始绘制前清空本帧命中缓存。
    pub(crate) fn clear_hits(&mut self) {
        self.panel_hits.clear();
        self.settings_hits.clear();
        self.dropdown_hits.clear();
        self.dropdown_items.clear();
        self.top_bar_pills.clear();
        self.modal_viewport = Rect::default();
        self.requirement_rect = Rect::default();
        self.composer_rect = Rect::default();
        self.client_row_rect = Rect::default();
        self.model_row_rect = Rect::default();
        self.effort_row_rect = Rect::default();
        self.service_tier_row_rect = Rect::default();
        self.agent_slot_rects = [Rect::default(); 2];
        self.base_branch_rect = Rect::default();
        self.recipient_rect = Rect::default();
        for tab in &mut self.tabs {
            tab.timeline_viewport = Rect::default();
            tab.files_viewport = Rect::default();
            tab.output_viewport = Rect::default();
            tab.body_viewport = Rect::default();
        }
    }

    /// 记录底部面板内的一条命中区域。
    pub(crate) fn push_panel_hit(&mut self, rect: Rect, target: PairHit) {
        if rect.w > 0.0 && rect.h > 0.0 {
            self.panel_hits.push((rect, target));
        }
    }

    /// 记录「设置 › Agent 结对」内的一条命中区域。
    pub(crate) fn push_settings_hit(&mut self, rect: Rect, target: PairHit) {
        if rect.w > 0.0 && rect.h > 0.0 {
            self.settings_hits.push((rect, target));
        }
    }

    /// 记录当前浮层或下拉菜单内的一条命中区域。
    pub(crate) fn push_dropdown_hit(&mut self, rect: Rect, target: PairHit) {
        if rect.w > 0.0 && rect.h > 0.0 {
            self.dropdown_hits.push((rect, target));
        }
    }

    /// 返回当前活动任务标签的不可变引用。
    #[must_use]
    pub(crate) fn active_tab(&self) -> Option<&PairTaskTab> {
        self.tabs
            .iter()
            .find(|t| t.id == self.active_tab_id)
            .or_else(|| self.tabs.first())
    }

    /// 返回当前活动任务标签的可变引用。
    pub(crate) fn active_tab_mut(&mut self) -> Option<&mut PairTaskTab> {
        let active_id = self.active_tab_id;
        if let Some(pos) = self.tabs.iter().position(|t| t.id == active_id) {
            return self.tabs.get_mut(pos);
        }
        self.tabs.first_mut()
    }

    /// 按稳定任务 ID 查找任务标签。
    #[must_use]
    pub(crate) fn tab_by_id(&self, id: u64) -> Option<&PairTaskTab> {
        self.tabs.iter().find(|t| t.id == id)
    }

    /// 按稳定任务 ID 查找可变任务标签。
    pub(crate) fn tab_by_id_mut(&mut self, id: u64) -> Option<&mut PairTaskTab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    /// 返回当前活动标签的活跃会话快照（供主编辑器协同叠加层与顶栏跟随胶囊使用）。
    #[must_use]
    pub(crate) fn active_snapshot(&self) -> Option<&PairSnapshot> {
        self.active_tab().and_then(|t| t.snapshot.as_ref())
    }

    /// 返回是否存在任意一个尚未交付的活跃或忙碌任务会话（供右上角按钮收起时的 4px 强调色圆点使用）。
    #[must_use]
    pub(crate) fn has_active_or_busy_session(&self) -> bool {
        self.tabs.iter().any(PairTaskTab::needs_close_confirmation)
    }

    /// 返回是否存在任意一个尚未交付的活跃任务会话（与 [`Self::has_active_or_busy_session`] 一致）。
    #[must_use]
    #[allow(dead_code)]
    pub(crate) fn has_active_session(&self) -> bool {
        self.has_active_or_busy_session()
    }

    /// 返回当前活动标签是否正在运行活跃结对会话。
    #[must_use]
    pub(crate) fn is_active(&self) -> bool {
        self.active_snapshot().is_some()
    }

    /// 返回当前是否打开了任意结对浮层或下拉菜单。
    #[must_use]
    pub(crate) fn modal_open(&self) -> bool {
        self.modal.is_some()
    }

    /// 返回当前是否打开了属于「设置 › Agent 结对」内部的下拉菜单。
    #[must_use]
    pub(crate) fn settings_dropdown_open(&self) -> bool {
        self.modal
            .as_ref()
            .is_some_and(PairModal::is_settings_dropdown)
    }

    /// 返回当前是否打开了属于工作区/底部面板的模态框或下拉菜单（不含设置内部下拉）。
    #[must_use]
    pub(crate) fn workspace_modal_open(&self) -> bool {
        self.modal
            .as_ref()
            .is_some_and(|m| !m.is_settings_dropdown())
    }

    /// 返回指定客户端（或全部）当前是否正在刷新「订阅与用量」。
    #[must_use]
    pub(crate) fn is_telemetry_loading(&self, target: Option<AgentPreset>) -> bool {
        match target {
            Some(AgentPreset::Codex) => self.codex_refresh_started.is_some(),
            Some(AgentPreset::Agy) => self.agy_refresh_started.is_some(),
            None => self.codex_refresh_started.is_some() || self.agy_refresh_started.is_some(),
        }
    }

    /// 返回正在刷新中的旋转圈数（顺时针 1.25 圈/秒，即 800ms/圈）；空闲时返回 `None`。
    #[must_use]
    pub(crate) fn refresh_turn(&self, target: Option<AgentPreset>) -> Option<f32> {
        let started = match target {
            Some(AgentPreset::Codex) => self.codex_refresh_started,
            Some(AgentPreset::Agy) => self.agy_refresh_started,
            None => match (self.codex_refresh_started, self.agy_refresh_started) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            },
        }?;
        Some(started.elapsed().as_secs_f32() * REFRESH_SPIN_SPEED)
    }

    /// 按字段标识返回对应的可变输入框引用。
    pub(crate) fn field_mut(&mut self, id: PairFieldId) -> Option<&mut TextField> {
        match id {
            PairFieldId::EmployeeName => Some(&mut self.employee_draft.name),
            PairFieldId::Requirement => self
                .active_tab_mut()
                .map(|t| t.form.requirement.field_mut()),
            PairFieldId::TargetBranch => self.active_tab_mut().map(|t| &mut t.form.target_branch),
            PairFieldId::VerifyCommand => self.active_tab_mut().map(|t| &mut t.form.verify_command),
            PairFieldId::Composer => self.active_tab_mut().map(|t| t.composer.field_mut()),
            PairFieldId::DeliveryBranch => self.active_tab_mut().map(|t| &mut t.delivery_branch),
            PairFieldId::CommitMessage => self.active_tab_mut().map(|t| &mut t.commit_message),
            PairFieldId::FileFilter => self.active_tab_mut().map(|t| &mut t.form.file_filter),
            PairFieldId::IssueQuery => self.active_tab_mut().map(|t| &mut t.form.issue_query),
        }
    }

    /// 返回新任务草稿的默认双席位 Agent `(id, harness)`。
    #[must_use]
    pub(crate) fn default_slot_employees(&self) -> ((String, AgentPreset), (String, AgentPreset)) {
        let defaults = default_employees();
        let a = self.roster.first().unwrap_or(&defaults[0]);
        let b = self
            .roster
            .get(1)
            .or_else(|| self.roster.first())
            .unwrap_or(&defaults[1]);
        ((a.id.clone(), a.harness), (b.id.clone(), b.harness))
    }

    /// 按 ID 查找花名册中的 Agent 档案。
    #[must_use]
    pub(crate) fn employee_by_id(&self, id: &str) -> Option<&AgentEmployee> {
        self.roster.iter().find(|e| e.id == id)
    }

    /// 解析当前活动任务槽位（Agent A / Agent B）对应的有效 Agent 档案。
    #[must_use]
    pub(crate) fn resolve_selected_employee(&self, peer: PairPeer) -> AgentEmployee {
        let (selected_id, fallback_preset) = match self.active_tab() {
            Some(tab) => match peer {
                PairPeer::AgentA => (tab.form.selected_employee_a.as_str(), tab.form.agent_a),
                PairPeer::AgentB => (tab.form.selected_employee_b.as_str(), tab.form.agent_b),
            },
            None => match peer {
                PairPeer::AgentA => ("lingfeng", AgentPreset::Codex),
                PairPeer::AgentB => ("zhiwu", AgentPreset::Agy),
            },
        };
        if let Some(found) = self.employee_by_id(selected_id) {
            return found.clone();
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
        if let Some(snap) = self.active_snapshot() {
            match peer {
                PairPeer::AgentA => snap.agent_a_badge,
                PairPeer::AgentB => snap.agent_b_badge,
            }
        } else {
            self.resolve_selected_employee(peer).badge_index
        }
    }

    /// 返回指定伙伴的真实名称（用于顶栏跟随胶囊、编辑器远端姓名旗标、时间线与接收人选择）。
    #[must_use]
    pub(crate) fn peer_display_name(&self, peer: PairPeer) -> String {
        if let Some(snap) = self.active_snapshot() {
            let name = match peer {
                PairPeer::AgentA => snap.agent_a_name.trim(),
                PairPeer::AgentB => snap.agent_b_name.trim(),
            };
            if !name.is_empty() {
                return name.to_owned();
            }
            let preset = match peer {
                PairPeer::AgentA => snap.agent_a_preset,
                PairPeer::AgentB => snap.agent_b_preset,
            };
            return preset.peer_badge_label(peer);
        }
        self.resolve_selected_employee(peer)
            .display_name()
            .to_owned()
    }

    /// 返回指定伙伴用于顶栏胶囊与编辑器旗标的简洁标签。
    #[must_use]
    pub(crate) fn peer_pill_label(&self, peer: PairPeer) -> String {
        self.peer_display_name(peer)
    }

    /// 返回指定客户端的实时遥测快照。
    #[must_use]
    pub(crate) fn telemetry_for(&self, harness: AgentPreset) -> Option<&HarnessTelemetry> {
        match harness {
            AgentPreset::Codex => self.codex_telemetry.as_ref(),
            AgentPreset::Agy => self.agy_telemetry.as_ref(),
        }
    }

    /// 返回指定客户端的可用基础模型列表（首项为 `(None, 默认)`）。
    #[must_use]
    pub(crate) fn model_options(&self, harness: AgentPreset) -> Vec<(Option<String>, String)> {
        let mut out = vec![(None, t!("pair-model-default").to_owned())];
        if let Some(tele) = self.telemetry_for(harness)
            && !tele.models.is_empty()
        {
            for m in &tele.models {
                out.push((Some(m.id.clone()), m.display_name.clone()));
            }
            return out;
        }
        let fallback: &[(&str, &str)] = match harness {
            AgentPreset::Codex => &[("gpt-6.3-astra", "GPT-6.3-Astra"), ("gpt-5.4", "GPT-5.4")],
            AgentPreset::Agy => &[
                ("gemini-4-neon", "Gemini 4 Neon"),
                ("gemini-4-carbon", "Gemini 4 Carbon"),
                ("claude-opus-5-5", "Claude Opus 5.5"),
            ],
        };
        for (id, label) in fallback {
            out.push((Some((*id).to_owned()), (*label).to_owned()));
        }
        out
    }

    /// 返回指定客户端的默认基础模型 ID（优先取 `is_default == true`，其次列表首项，离线返回 `None`）。
    #[must_use]
    pub(crate) fn default_model_for(&self, harness: AgentPreset) -> Option<String> {
        let tele = self.telemetry_for(harness)?;
        tele.models
            .iter()
            .find(|m| m.is_default)
            .or_else(|| tele.models.first())
            .map(|m| m.id.clone())
    }

    /// 返回某客户端指定模型对应的 [`wincco_agent::DiscoveredModel`]（`model == None` 时取默认模型）。
    #[must_use]
    pub(crate) fn discovered_model_for(
        &self,
        harness: AgentPreset,
        model: Option<&str>,
    ) -> Option<&wincco_agent::DiscoveredModel> {
        let tele = self.telemetry_for(harness)?;
        if tele.models.is_empty() {
            return None;
        }
        match model.map(str::trim).filter(|s| !s.is_empty()) {
            Some(id) => tele.models.iter().find(|m| m.id == id),
            None => tele
                .models
                .iter()
                .find(|m| m.is_default)
                .or_else(|| tele.models.first()),
        }
    }

    /// 返回 Agent 当前所选模型的展示名。
    #[must_use]
    pub(crate) fn model_display_name(&self, harness: AgentPreset, model: Option<&str>) -> String {
        let Some(model_id) = model.map(str::trim).filter(|s| !s.is_empty()) else {
            return t!("pair-model-default").to_owned();
        };
        if let Some(tele) = self.telemetry_for(harness)
            && let Some(found) = tele.models.iter().find(|m| m.id == model_id)
        {
            return found.display_name.clone();
        }
        model_id.to_owned()
    }

    /// 查询某客户端指定模型探测到的原生 `supported_efforts`。
    #[must_use]
    pub(crate) fn model_supported_efforts(
        &self,
        harness: AgentPreset,
        model: Option<&str>,
    ) -> Option<Vec<String>> {
        let target = self.discovered_model_for(harness, model)?;
        Some(target.supported_efforts.clone())
    }

    /// 返回指定客户端与模型对应的默认原生推理强度原词。
    #[must_use]
    pub(crate) fn default_effort_for(
        &self,
        harness: AgentPreset,
        model: Option<&str>,
    ) -> Option<String> {
        if let Some(m) = self.discovered_model_for(harness, model) {
            if m.supported_efforts.is_empty() {
                return None;
            }
            if let Some(def) = m.default_effort.as_deref()
                && m.supported_efforts.iter().any(|e| e == def)
            {
                return Some(def.to_owned());
            }
            return m.supported_efforts.first().cloned();
        }
        match harness {
            AgentPreset::Codex => Some("high".to_owned()),
            AgentPreset::Agy => Some("medium".to_owned()),
        }
    }

    /// 返回当前客户端与模型可选的客户端原生推理强度列表（原样英文标识，绝不翻译）。
    #[must_use]
    pub(crate) fn effort_options_for(
        &self,
        harness: AgentPreset,
        model: Option<&str>,
    ) -> Vec<Option<String>> {
        if let Some(supported) = self.model_supported_efforts(harness, model) {
            if supported.is_empty() {
                return vec![None];
            }
            let mut out = Vec::with_capacity(supported.len() + 1);
            if model.map(str::trim).is_none_or(str::is_empty) {
                out.push(None);
            }
            out.extend(supported.into_iter().map(Some));
            return out;
        }
        let fallback: &[&str] = match harness {
            AgentPreset::Codex => &["low", "medium", "high", "xhigh", "max", "ultra"],
            AgentPreset::Agy => &["low", "medium", "high", "xhigh"],
        };
        let mut out = Vec::with_capacity(fallback.len() + 1);
        if model.map(str::trim).is_none_or(str::is_empty) {
            out.push(None);
        }
        out.extend(fallback.iter().map(|s| Some((*s).to_owned())));
        out
    }

    /// 将推理强度值格式化为客户端原生英文原词（未指定时返回 `"default"`）。
    #[must_use]
    pub(crate) fn effort_label(effort: Option<&str>) -> String {
        match effort.map(str::trim) {
            Some(raw) if !raw.is_empty() => raw.to_owned(),
            _ => "default".to_owned(),
        }
    }

    /// 返回指定客户端与模型可用的 Codex 服务加速档位列表；非 Codex 或模型无 `service_tiers` 时返回空。
    #[must_use]
    pub(crate) fn service_tier_options_for(
        &self,
        harness: AgentPreset,
        model: Option<&str>,
    ) -> Vec<ServiceTierOption> {
        if harness != AgentPreset::Codex {
            return Vec::new();
        }
        let Some(m) = self.discovered_model_for(harness, model) else {
            return Vec::new();
        };
        m.service_tiers.clone()
    }

    /// 将 `service_tier` ID（如 `"priority"`）解析为界面展示名（如 `"Fast"`）；默认档位返回 `None`。
    #[must_use]
    pub(crate) fn service_tier_display_name(
        &self,
        harness: AgentPreset,
        model: Option<&str>,
        tier_id: Option<&str>,
    ) -> Option<String> {
        if harness != AgentPreset::Codex {
            return None;
        }
        let raw = tier_id.map(str::trim).filter(|s| !s.is_empty())?;
        if let Some(found) = self
            .service_tier_options_for(harness, model)
            .into_iter()
            .find(|t| t.id.eq_ignore_ascii_case(raw))
        {
            return Some(found.name);
        }
        if raw.eq_ignore_ascii_case("priority") || raw.eq_ignore_ascii_case("fast") {
            Some("Fast".to_owned())
        } else {
            Some(raw.to_owned())
        }
    }

    /// 构造 Agent 的单行能力摘要，例如 `Codex · GPT-6.3-Astra · max · Fast` 或 `Antigravity · Gemini 4 Carbon · medium`。
    #[must_use]
    pub(crate) fn agent_summary(&self, emp: &AgentEmployee) -> String {
        let model = self.model_display_name(emp.harness, emp.model.as_deref());
        let mut parts = vec![emp.harness.client_label().to_owned(), model];
        if let Some(eff) = emp
            .effort
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(eff.to_owned());
        }
        if let Some(tier) = self.service_tier_display_name(
            emp.harness,
            emp.model.as_deref(),
            emp.service_tier.as_deref(),
        ) {
            parts.push(tier);
        }
        parts.join(" · ")
    }

    /// 在切换客户端或模型后校验并自动对齐 `employee_draft.effort` 与 `employee_draft.service_tier`。
    pub(crate) fn align_draft_capabilities(&mut self) {
        let harness = self.employee_draft.harness;
        let model = self.employee_draft.model.clone();
        match self.model_supported_efforts(harness, model.as_deref()) {
            Some(supported) if supported.is_empty() => {
                self.employee_draft.effort = None;
            }
            Some(supported) => {
                let valid = self
                    .employee_draft
                    .effort
                    .as_deref()
                    .is_some_and(|cur| supported.iter().any(|e| e == cur));
                if !valid {
                    self.employee_draft.effort = self.default_effort_for(harness, model.as_deref());
                }
            }
            None => {
                let opts = self.effort_options_for(harness, model.as_deref());
                if !opts.contains(&self.employee_draft.effort) {
                    self.employee_draft.effort = self.default_effort_for(harness, model.as_deref());
                }
            }
        }

        // 速度档位仅在 Codex 且目标模型支持该档位时保留，否则自动清空。
        if harness != AgentPreset::Codex {
            self.employee_draft.service_tier = None;
        } else if let Some(cur_tier) = self.employee_draft.service_tier.as_deref() {
            let tiers = self.service_tier_options_for(harness, model.as_deref());
            let still_valid = tiers.iter().any(|t| t.id.eq_ignore_ascii_case(cur_tier));
            if !still_valid {
                self.employee_draft.service_tier = None;
            }
        }
    }

    /// 返回某位 Agent 的短配额文本、是否预警以及是否回退为周窗口（无进度条）。
    #[must_use]
    pub(crate) fn short_quota_summary_with_kind(
        &self,
        emp: &AgentEmployee,
    ) -> (String, bool, bool) {
        let Some(tele) = self.telemetry_for(emp.harness) else {
            return (String::new(), false, false);
        };
        if !tele.installed || !tele.signed_in {
            return (t!("pair-quota-signed-out").to_owned(), true, false);
        }
        if let Some(win) = matching_quota_window(tele, emp.model.as_deref(), false) {
            let pct = win.remaining_percent.round() as u32;
            return (t!("pair-quota-5h-short", pct = pct), pct <= 10, false);
        }
        if let Some(win) = matching_quota_window(tele, emp.model.as_deref(), true) {
            let pct = win.remaining_percent.round() as u32;
            return (t!("pair-quota-week-short", pct = pct), pct <= 10, true);
        }
        (String::new(), false, false)
    }

    /// 返回某位 Agent 的短配额文本与是否预警。
    #[must_use]
    pub(crate) fn short_quota_summary(&self, emp: &AgentEmployee) -> (String, bool) {
        let (text, warn, _) = self.short_quota_summary_with_kind(emp);
        (text, warn)
    }

    /// 返回指定命中列表在 `(x, y)` 处最上层条目的下标。
    #[must_use]
    pub(crate) fn hit_index_in(hits: &[(Rect, PairHit)], x: f32, y: f32) -> Option<usize> {
        hits.iter()
            .enumerate()
            .rev()
            .find(|(_, (rect, _))| rect.contains(x, y))
            .map(|(idx, _)| idx)
    }

    /// 返回某位置命中 `top_bar_pills` 的下标。
    #[must_use]
    pub(crate) fn pair_pill_index_at(&self, x: f32, y: f32) -> Option<usize> {
        self.top_bar_pills
            .iter()
            .position(|(rect, _)| rect.contains(x, y))
    }

    /// 判断一条时间线事件是否通过当前活动任务的轨道筛选器。
    #[must_use]
    pub(crate) fn matches_timeline_filter(
        filter: PairTimelineFilter,
        kind: &TimelineEventKind,
    ) -> bool {
        match filter {
            PairTimelineFilter::All => true,
            PairTimelineFilter::Thought => !matches!(kind, TimelineEventKind::CodeEdit { .. }),
            PairTimelineFilter::Edit => matches!(kind, TimelineEventKind::CodeEdit { .. }),
        }
    }

    /// 校验当前 Agent 草稿，返回首个阻断错误（无错时返回 `None`）。
    #[must_use]
    pub(crate) fn validate_employee_draft(&self) -> Option<String> {
        let trimmed = self.employee_draft.name.text().trim();
        let len = trimmed.chars().count();
        if len == 0 || len > 16 {
            return Some(t!("pair-err-employee-name-len").to_owned());
        }
        let dup = self.roster.iter().any(|e| {
            self.employee_draft.editing_id.as_deref() != Some(e.id.as_str())
                && e.name.trim().eq_ignore_ascii_case(trimmed)
        });
        if dup {
            return Some(t!("pair-err-employee-name-dup").to_owned());
        }
        None
    }
}

/// 在 `HarnessTelemetry::quotas` 中查找对应模型池的 5 小时或每周窗口。
fn matching_quota_window<'a>(
    tele: &'a HarnessTelemetry,
    model: Option<&str>,
    weekly: bool,
) -> Option<&'a wincco_agent::QuotaWindow> {
    let want_3p = model.is_some_and(|m| {
        let lower = m.to_ascii_lowercase();
        lower.contains("claude") || lower.contains("gpt")
    });
    let is_weekly_label = |label: &str| {
        let l = label.to_ascii_lowercase();
        l.contains('周') || l.contains("week")
    };
    let is_5h_label = |label: &str| {
        let l = label.to_ascii_lowercase();
        l.contains("5h") || l.contains("5 小时") || l.contains("5 hour")
    };

    let mut fallback = None;
    for q in &tele.quotas {
        let kind_match = if weekly {
            is_weekly_label(&q.label)
        } else {
            is_5h_label(&q.label)
        };
        if !kind_match {
            continue;
        }
        if fallback.is_none() {
            fallback = Some(q);
        }
        if tele.kind == wincco_agent::AgentKind::Agy {
            let lower = q.label.to_ascii_lowercase();
            let pool_match = if want_3p {
                lower.contains("claude") || lower.contains("gpt")
            } else {
                lower.contains("gemini")
            };
            if pool_match {
                return Some(q);
            }
        } else {
            return Some(q);
        }
    }
    fallback
}

/// 将配额重置时间格式化为本地（北京时间 UTC+8）时钟文本。
#[must_use]
pub(crate) fn format_quota_reset_display(window: &wincco_agent::QuotaWindow) -> String {
    let zh = winc_i18n::t!("pair-sidebar-tab").contains('结');
    if let Some(ts) = window.reset_epoch_secs {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let clock = format_reset_clock(ts, now, 8 * 3600, zh);
        return t!("pair-quota-reset-at", time = clock);
    }
    window
        .reset_in
        .clone()
        .unwrap_or_else(|| t!("pair-quota-reset-unknown").to_owned())
}

impl App {
    /// Agent 结对模块是否开启（默认开启，可通过配置 `pair.enabled = false` 关闭）。
    #[must_use]
    pub(crate) fn pair_enabled(&self) -> bool {
        self.config.module_pair != Some(false)
    }

    /// Agent 结对模块当前是否有正在进行的动画（面板滑入/滑出，或设置页可见且「订阅与用量」正在刷新）。
    #[must_use]
    pub(in crate::app) fn pair_animating(&self) -> bool {
        if self.pair.panel_motion.is_some() {
            return true;
        }
        if self.settings.open
            && self.settings.selected.page() == SettingsPage::Pair
            && !self.settings_searching()
        {
            let target = self
                .pair
                .settings_detail
                .is_some()
                .then_some(self.pair.employee_draft.harness);
            return self.pair.is_telemetry_loading(target);
        }
        false
    }

    /// 结对模块开关变化后的清理与布局刷新：关闭时隐藏底部面板与浮层（保留磁盘上的 Agent 档案）。
    pub(in crate::app) fn pair_module_changed(&mut self) {
        if !self.pair_enabled() {
            self.pair.modal = None;
            self.pair.panel_open = false;
            self.pair.panel_motion = None;
            self.pair.follow.detach();
            if self.focus == Focus::Pair {
                self.set_focus(Focus::Editor);
            }
            if self.settings.open && self.settings.selected.page() == SettingsPage::Pair {
                self.settings_show_page(SettingsPage::Modules);
            }
        }
        self.relayout();
        self.request_redraw();
    }

    /// 当前活动任务标签是否正在运行活跃的结对会话（供主编辑器协同叠加层与顶栏胶囊判断）。
    #[must_use]
    pub(crate) fn pair_active(&self) -> bool {
        self.pair_enabled() && self.pair.is_active()
    }

    /// 当前是否打开了任意结对浮层或下拉菜单。
    #[must_use]
    pub(crate) fn pair_modal_open(&self) -> bool {
        self.pair.modal_open()
    }

    /// 返回当前持有焦点的结对输入框（供 `App::focused_field` 统一委托，支持完整 IME 组合）。
    pub(in crate::app) fn pair_focused_field(&mut self) -> Option<&mut TextField> {
        let id = self.pair.active_field;
        self.pair.field_mut(id)
    }

    /// 确保后台结对运行线程已启动并返回发送句柄引用。
    fn ensure_pair_runtime(&mut self) -> &PairRuntimeHandle {
        if self.pair.runtime.is_none() {
            let proxy = self.link.proxy.clone();
            let shell = self.format.formatter.shell().clone();
            self.pair.runtime = Some(PairRuntimeHandle::spawn(proxy, shell));
        }
        self.pair.runtime.as_ref().expect("刚初始化")
    }

    /// 懒加载（或首次自动播种）持久化 Agent 列表。
    pub(crate) fn pair_ensure_roster(&mut self) {
        if self.pair.roster_loaded {
            return;
        }
        self.pair.roster_loaded = true;
        self.pair.roster = match agents_root_dir() {
            Some(dir) => load_or_seed_roster(&dir),
            None => default_employees(),
        };
    }

    /// 首次进入时执行完整的订阅、配额与模型清单发现（自动去重在途请求）。
    pub(in crate::app) fn pair_refresh_telemetry_full(&mut self) {
        if self.pair.is_telemetry_loading(None) {
            return;
        }
        let now = Instant::now();
        self.pair.codex_refresh_started = Some(now);
        self.pair.agy_refresh_started = Some(now);
        let proxy = self.link.proxy.clone();
        self.ensure_pair_runtime()
            .send(PairCommand::RefreshTelemetry {
                proxy,
                usage_only: false,
                target: None,
                cached_codex_models: Vec::new(),
                cached_agy_models: Vec::new(),
            });
        self.request_redraw();
    }

    /// 手动点击「订阅与用量」刷新图标时触发快速用量刷新（复用已缓存模型列表、按客户端去重在途请求）。
    pub(in crate::app) fn pair_refresh_telemetry_usage(&mut self, target: Option<AgentPreset>) {
        let now = Instant::now();
        let dispatch_target = match target {
            Some(AgentPreset::Codex) => {
                if self.pair.codex_refresh_started.is_some() {
                    return;
                }
                self.pair.codex_refresh_started = Some(now);
                Some(AgentPreset::Codex)
            }
            Some(AgentPreset::Agy) => {
                if self.pair.agy_refresh_started.is_some() {
                    return;
                }
                self.pair.agy_refresh_started = Some(now);
                Some(AgentPreset::Agy)
            }
            None => {
                let need_codex = self.pair.codex_refresh_started.is_none();
                let need_agy = self.pair.agy_refresh_started.is_none();
                if !need_codex && !need_agy {
                    return;
                }
                if need_codex {
                    self.pair.codex_refresh_started = Some(now);
                }
                if need_agy {
                    self.pair.agy_refresh_started = Some(now);
                }
                match (need_codex, need_agy) {
                    (true, true) => None,
                    (true, false) => Some(AgentPreset::Codex),
                    (false, true) => Some(AgentPreset::Agy),
                    (false, false) => return,
                }
            }
        };

        let cached_codex_models = self
            .pair
            .codex_telemetry
            .as_ref()
            .map(|t| t.models.clone())
            .unwrap_or_default();
        let cached_agy_models = self
            .pair
            .agy_telemetry
            .as_ref()
            .map(|t| t.models.clone())
            .unwrap_or_default();
        let proxy = self.link.proxy.clone();
        self.ensure_pair_runtime()
            .send(PairCommand::RefreshTelemetry {
                proxy,
                usage_only: true,
                target: dispatch_target,
                cached_codex_models,
                cached_agy_models,
            });
        self.request_redraw();
    }

    /// 打开原生设置浮层并直接定位到「设置 › Agent 结对」主列表。
    pub(in crate::app) fn open_pair_settings(&mut self) {
        if !self.pair_enabled() {
            return;
        }
        self.pair_ensure_roster();
        self.pair.modal = None;
        self.pair.settings_detail = None;
        self.pair.settings_confirm_remove = false;
        self.pair.settings_return_slot = None;
        if !self.settings.open {
            self.open_settings();
        }
        self.settings_show_page(SettingsPage::Pair);
        if self.pair.codex_telemetry.is_none() && self.pair.agy_telemetry.is_none() {
            self.pair_refresh_telemetry_full();
        }
    }

    /// 打开原生设置浮层并直接进入「设置 › Agent 结对 › 新建 Agent」子页。
    pub(in crate::app) fn open_pair_settings_new_agent(
        &mut self,
        return_slot: Option<(u64, PairPeer)>,
    ) {
        if !self.pair_enabled() {
            return;
        }
        self.pair_ensure_roster();
        let next_color = self.pair.roster.len() % winc_config::BADGE_COLORS;
        let mut draft = EmployeeDraft::new_agent(next_color);
        draft.model = self.pair.default_model_for(draft.harness);
        draft.effort = self
            .pair
            .default_effort_for(draft.harness, draft.model.as_deref());
        self.pair.employee_draft = draft;
        self.pair.modal = None;
        self.pair.settings_detail = Some(SettingsAgentView::New);
        self.pair.settings_confirm_remove = false;
        self.pair.settings_return_slot = return_slot;
        if !self.settings.open {
            self.open_settings();
        }
        self.settings_show_page(SettingsPage::Pair);
        self.settings.scroll = 0.0;
        self.pair.active_field = PairFieldId::EmployeeName;
        self.set_focus(Focus::Pair);
        if self.pair.codex_telemetry.is_none() && self.pair.agy_telemetry.is_none() {
            self.pair_refresh_telemetry_full();
        }
        self.request_redraw();
    }

    /// 在「设置 › Agent 结对」内进入指定 Agent 的详情子页。
    pub(in crate::app) fn pair_settings_open_agent(&mut self, id: &str) {
        self.pair_ensure_roster();
        if let Some(emp) = self.pair.employee_by_id(id).cloned() {
            self.pair.employee_draft = EmployeeDraft::from_employee(&emp);
            self.pair.settings_detail = Some(SettingsAgentView::Existing(emp.id));
            self.pair.settings_confirm_remove = false;
            self.pair.modal = None;
            self.settings.scroll = 0.0;
            self.pair.active_field = PairFieldId::EmployeeName;
            self.set_focus(Focus::Settings);
            self.request_redraw();
        }
    }

    /// 保存「设置 › Agent 结对」详情子页中的新建或编辑草稿，并同步花名册与磁盘。
    pub(in crate::app) fn pair_save_employee_draft(&mut self) {
        self.pair_ensure_roster();
        if let Some(err) = self.pair.validate_employee_draft() {
            self.pair.employee_draft.error = Some(err);
            self.pair.active_field = PairFieldId::EmployeeName;
            self.set_focus(Focus::Pair);
            self.request_redraw();
            return;
        }

        let name = self.pair.employee_draft.name.text().trim().to_owned();
        let id = self
            .pair
            .employee_draft
            .editing_id
            .clone()
            .unwrap_or_else(|| allocate_employee_id(&name, &self.pair.roster));
        let (model, effort) = normalize_model_and_effort(
            self.pair.employee_draft.harness,
            self.pair.employee_draft.model.clone(),
            self.pair.employee_draft.effort.clone(),
        );
        let service_tier = normalize_service_tier(
            self.pair.employee_draft.harness,
            self.pair.employee_draft.service_tier.clone(),
        );
        let emp = AgentEmployee {
            id: id.clone(),
            name,
            role_title: self.pair.employee_draft.role_title.clone(),
            badge_index: self.pair.employee_draft.badge_index % winc_config::BADGE_COLORS,
            harness: self.pair.employee_draft.harness,
            model,
            effort,
            service_tier,
            soul_markdown: self.pair.employee_draft.soul_markdown.clone(),
        };

        if let Some(root) = agents_root_dir()
            && let Err(err) = save_employee(&root, &emp)
        {
            self.pair.employee_draft.error = Some(format!("{err}"));
            self.request_redraw();
            return;
        }

        if let Some(existing) = self.pair.roster.iter_mut().find(|e| e.id == emp.id) {
            *existing = emp.clone();
        } else {
            self.pair.roster.push(emp.clone());
        }
        // 同步各草稿标签中已选该 Agent 的客户端预设（不改变运行中冻结快照）。
        for tab in &mut self.pair.tabs {
            if tab.form.selected_employee_a == emp.id {
                tab.form.agent_a = emp.harness;
            }
            if tab.form.selected_employee_b == emp.id {
                tab.form.agent_b = emp.harness;
            }
        }
        self.pair.employee_draft = EmployeeDraft::from_employee(&emp);

        if let Some((task_id, peer)) = self.pair.settings_return_slot.take() {
            self.pair_assign_employee_to_task(task_id, peer, &emp.id);
        }
        self.pair.settings_detail = None;
        self.pair.settings_confirm_remove = false;
        self.pair.modal = None;
        self.settings.scroll = 0.0;
        self.set_focus(Focus::Settings);
        self.flash(t!("pair-notice-employee-saved", name = emp.display_name()));
        self.request_redraw();
    }

    /// 删除指定 Agent 并清理各草稿槽位引用（至少保留 1 名 Agent，不影响运行中冻结会话）。
    pub(in crate::app) fn pair_delete_employee(&mut self, id: &str) {
        self.pair_ensure_roster();
        if self.pair.roster.len() <= 1 {
            self.notify(NoticeKind::Warning, t!("pair-err-keep-one-employee"));
            return;
        }
        if let Some(root) = agents_root_dir()
            && let Err(err) = delete_employee(&root, id)
        {
            self.notify(NoticeKind::Error, format!("{err}"));
            return;
        }
        let removed_name = self
            .pair
            .employee_by_id(id)
            .map(|e| e.display_name().to_owned())
            .unwrap_or_else(|| id.to_owned());
        self.pair.roster.retain(|e| e.id != id);

        let (def_a, def_b) = self.pair.default_slot_employees();
        for tab in &mut self.pair.tabs {
            if tab.form.selected_employee_a == id {
                tab.form.selected_employee_a = def_a.0.clone();
                tab.form.agent_a = def_a.1;
            }
            if tab.form.selected_employee_b == id {
                tab.form.selected_employee_b = def_b.0.clone();
                tab.form.agent_b = def_b.1;
            }
        }
        self.pair.settings_detail = None;
        self.pair.settings_confirm_remove = false;
        self.pair.modal = None;
        self.settings.scroll = 0.0;
        self.set_focus(Focus::Settings);
        self.flash(t!("pair-notice-employee-removed", name = removed_name));
        self.request_redraw();
    }

    /// 关闭设置浮层并在主编辑器原生标签页中打开当前 Agent 的 `CO-SOUL.md`（保存时热重载）。
    pub(in crate::app) fn pair_open_current_employee_soul(&mut self) {
        self.pair_ensure_roster();
        let Some(root) = agents_root_dir() else {
            return;
        };
        let emp = if let Some(id) = self.pair.employee_draft.editing_id.clone()
            && let Some(found) = self.pair.employee_by_id(&id).cloned()
        {
            found
        } else {
            let fallback_name = self.pair.employee_draft.name.text().trim();
            let name = if fallback_name.is_empty() {
                "Agent".to_owned()
            } else {
                fallback_name.to_owned()
            };
            let id = allocate_employee_id(&name, &self.pair.roster);
            let emp = AgentEmployee {
                id: id.clone(),
                name,
                role_title: self.pair.employee_draft.role_title.clone(),
                badge_index: self.pair.employee_draft.badge_index % winc_config::BADGE_COLORS,
                harness: self.pair.employee_draft.harness,
                model: self.pair.employee_draft.model.clone(),
                effort: self.pair.employee_draft.effort.clone(),
                service_tier: normalize_service_tier(
                    self.pair.employee_draft.harness,
                    self.pair.employee_draft.service_tier.clone(),
                ),
                soul_markdown: self.pair.employee_draft.soul_markdown.clone(),
            };
            if let Err(err) = save_employee(&root, &emp) {
                self.notify(NoticeKind::Error, format!("{err}"));
                return;
            }
            self.pair.roster.push(emp.clone());
            self.pair.employee_draft.editing_id = Some(id.clone());
            self.pair.settings_detail = Some(SettingsAgentView::Existing(id));
            emp
        };

        let soul_path = employee_soul_path(&root, &emp.id);
        if !winc_backend::fs::exists(&soul_path) {
            let _ = save_employee(&root, &emp);
        }
        self.pair.modal = None;
        if self.settings.open {
            self.close_settings();
        }
        self.open_path(&soul_path);
        self.set_focus(Focus::Editor);
        self.request_redraw();
    }

    /// 为指定任务标签的席位指派某位 Agent（禁止双席位重复同一 Agent）。
    pub(in crate::app) fn pair_assign_employee_to_task(
        &mut self,
        task_id: u64,
        peer: PairPeer,
        employee_id: &str,
    ) {
        self.pair_ensure_roster();
        let Some((emp_id, harness)) = self
            .pair
            .employee_by_id(employee_id)
            .map(|e| (e.id.clone(), e.harness))
        else {
            return;
        };
        let roster_len = self.pair.roster.len();
        let Some(tab) = self.pair.tab_by_id_mut(task_id) else {
            return;
        };
        let other = match peer {
            PairPeer::AgentA => tab.form.selected_employee_b.as_str(),
            PairPeer::AgentB => tab.form.selected_employee_a.as_str(),
        };
        if roster_len >= 2 && other == emp_id {
            tab.form.error = Some(t!("pair-err-same-employee").to_owned());
            self.request_redraw();
            return;
        }
        match peer {
            PairPeer::AgentA => {
                tab.form.selected_employee_a = emp_id;
                tab.form.agent_a = harness;
            }
            PairPeer::AgentB => {
                tab.form.selected_employee_b = emp_id;
                tab.form.agent_b = harness;
            }
        }
        tab.form.error = None;
        self.request_redraw();
    }

    /// 扫描当前项目目录的最多 200 个候选文本文件，供「添加文件 -> 项目文件」快速筛选。
    #[allow(
        clippy::disallowed_methods,
        reason = "仅枚举当前本地项目工作目录下的候选文件供需求选择器展示"
    )]
    pub(in crate::app) fn pair_refresh_project_files(&mut self) {
        self.pair.project_files.clear();
        let Some(root) = self
            .git
            .root
            .clone()
            .or_else(|| self.editor.root().map(Path::to_path_buf))
        else {
            return;
        };
        let mut out = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            if out.len() >= 200 {
                break;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut items: Vec<PathBuf> =
                entries.filter_map(Result::ok).map(|e| e.path()).collect();
            items.sort();
            for path in items {
                if out.len() >= 200 {
                    break;
                }
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if matches!(
                    name,
                    ".git"
                        | ".wincco"
                        | "target"
                        | "node_modules"
                        | ".venv"
                        | "dist"
                        | "build"
                        | "__pycache__"
                ) {
                    continue;
                }
                if path.is_dir() {
                    stack.push(path);
                } else if path.is_file() {
                    let rel = path
                        .strip_prefix(&root)
                        .map(|p| p.to_string_lossy().replace('\\', "/"))
                        .unwrap_or_else(|_| name.to_owned());
                    out.push((path, rel));
                }
            }
        }
        out.sort_by(|a, b| a.1.cmp(&b.1));
        self.pair.project_files = out;
    }

    /// 将本地磁盘上的某份文本文件关联到当前活动任务的多来源需求中（自动去重）。
    pub(in crate::app) fn pair_attach_file(&mut self, path: &Path) {
        let repo_root = self.git.root.as_deref().or_else(|| self.editor.root());
        let loaded = load_attached_file(path, repo_root);
        let Some(tab) = self.pair.active_tab_mut() else {
            return;
        };
        if tab.form.attached_files.iter().any(|f| f.path == path) {
            return;
        }
        match loaded {
            Ok(attached) => {
                tab.form.attached_files.push(attached);
                tab.form.error = None;
            }
            Err(err) => {
                self.notify(NoticeKind::Warning, err);
            }
        }
        self.request_redraw();
    }

    /// 触发后台列出当前仓库的开放 GitHub Issues（`gh issue list`）。
    pub(in crate::app) fn pair_list_github_issues(&mut self) {
        let Some(repo_root) = self.pair_live_repo_root() else {
            if let Some(tab) = self.pair.active_tab_mut() {
                tab.form.issue_error = Some(t!("pair-no-folder").to_owned());
            }
            self.request_redraw();
            return;
        };
        let Some(task_id) = self.pair.active_tab_mut().and_then(|tab| {
            if tab.form.issues_loading {
                None
            } else {
                tab.form.issues_loading = true;
                tab.form.issue_error = None;
                Some(tab.id)
            }
        }) else {
            return;
        };
        self.ensure_pair_runtime()
            .send(PairCommand::ListGitHubIssues { task_id, repo_root });
        self.request_redraw();
    }

    /// 触发后台拉取指定 GitHub Issue 详情（支持 `#123`、`owner/repo#123` 或完整 URL）。
    pub(in crate::app) fn pair_fetch_github_issue(&mut self, reference: &str) {
        let trimmed = reference.trim();
        if trimmed.is_empty() {
            return;
        }
        let Some(repo_root) = self.pair_live_repo_root() else {
            if let Some(tab) = self.pair.active_tab_mut() {
                tab.form.issue_error = Some(t!("pair-no-folder").to_owned());
            }
            self.request_redraw();
            return;
        };
        let Some(task_id) = self.pair.active_tab_mut().and_then(|tab| {
            if tab.form.issue_loading {
                None
            } else {
                tab.form.issue_loading = true;
                tab.form.issue_error = None;
                Some(tab.id)
            }
        }) else {
            return;
        };
        self.ensure_pair_runtime()
            .send(PairCommand::FetchGitHubIssue {
                task_id,
                repo_root,
                reference: trimmed.to_owned(),
            });
        self.request_redraw();
    }

    /// 打开并聚焦底部「Agent 结对」面板（命令面板 `Action::ShowPair`）。
    pub(in crate::app) fn show_pair(&mut self) {
        if !self.pair_enabled() {
            return;
        }
        self.set_pair_panel_open(true);
        self.set_focus(Focus::Pair);
    }

    /// 打开底部面板并新建一张空白「发起结对」草稿标签（命令面板 `Action::CreatePair`）。
    pub(in crate::app) fn open_pair_create_modal(&mut self) {
        if !self.pair_enabled() {
            return;
        }
        self.set_pair_panel_open(true);
        let need_new = self
            .pair
            .active_tab()
            .is_none_or(|t| t.stage() != PairTaskStage::Create);
        if need_new {
            self.pair_new_tab();
        }
        self.pair.active_field = PairFieldId::Requirement;
        self.set_focus(Focus::Pair);
        self.request_redraw();
    }

    /// 将当前编辑器选区聚焦到底部面板「补充要求」输入框中，供用户输入指示并发送。
    pub(in crate::app) fn pair_send_selection(&mut self) {
        if !self.pair_active() {
            self.notify(NoticeKind::Warning, t!("pair-err-no-session"));
            return;
        }
        if self.pair_active_selection().is_none() {
            self.notify(NoticeKind::Warning, t!("pair-err-no-selection"));
            return;
        }
        self.set_pair_panel_open(true);
        if let Some(tab) = self.pair.active_tab_mut() {
            tab.dismissed_selection_key = None;
        }
        self.pair.active_field = PairFieldId::Composer;
        self.set_focus(Focus::Pair);
        self.request_redraw();
    }

    /// 从当前活动编辑器文档提取相对于当前任务 `dev-worktree/` 的代码选区上下文。
    #[must_use]
    pub(crate) fn pair_active_selection(&self) -> Option<SelectionContext> {
        let tab = self.pair.active_tab()?;
        let snap = tab.snapshot.as_ref()?;
        let doc = self.editor.active()?;
        let path = doc.path.as_deref()?;
        if doc.selection.is_empty() {
            return None;
        }
        let rel = rel_path_within_worktree(path, &snap.dev_worktree)?;
        let text = doc.text();
        let (from, to) = (doc.selection.from(), doc.selection.to());
        let start_line = text.line_of(from) + 1;
        let end_line = text.line_of(to) + 1;
        if tab.dismissed_selection_key.as_ref() == Some(&(rel.clone(), start_line, end_line)) {
            return None;
        }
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

    /// 返回当前活动工作区的实时仓库根目录（供「发起结对」阶段的分支探测、摘要与启动共用）。
    #[must_use]
    pub(crate) fn pair_live_repo_root(&self) -> Option<PathBuf> {
        self.git
            .root
            .as_deref()
            .or_else(|| self.editor.root())
            .map(Path::to_path_buf)
    }

    /// 返回当前结对面板上下文对应的主仓库根目录。
    ///
    /// 仅对已启动或已交付的会话标签使用冻结的 `original_repo_root`；处于「发起结对」草稿阶段
    /// （包括启动失败后重试）的标签始终跟随实时工作区根目录，与 `submit_pair_create` 保持一致。
    #[must_use]
    pub(crate) fn pair_current_repo_root(&self) -> Option<PathBuf> {
        self.pair
            .active_tab()
            .filter(|t| t.stage() != PairTaskStage::Create)
            .and_then(|t| t.original_repo_root.as_deref())
            .map(Path::to_path_buf)
            .or_else(|| self.pair_live_repo_root())
    }

    /// 汇总当前仓库的候选基线分支（合并 `self.git` 内存状态与 `PairRuntime` 后台 `git for-each-ref` 结果）。
    #[must_use]
    pub(crate) fn pair_base_branch_options(&self) -> DiscoveredBranches {
        let Some(root) = self.pair_current_repo_root() else {
            return DiscoveredBranches::default();
        };
        let git_state = if self.git.root.as_deref() == Some(root.as_path()) {
            discover_from_git_state(
                self.git.status.as_ref().and_then(|s| s.head.as_ref()),
                &self.git.branches,
            )
        } else {
            DiscoveredBranches::default()
        };
        let runtime = (self.pair.base_branches_repo.as_deref() == Some(root.as_path()))
            .then_some(&self.pair.base_branches);
        merge_branch_sources(&git_state, runtime)
    }

    /// 在工作区目录切换或关闭时，清理失效的基线分支缓存与草稿已选基线，防止跨仓库提交失效引用。
    pub(in crate::app) fn pair_on_repo_changed(&mut self) {
        let current_root = self.pair_current_repo_root();
        let repo_switched = current_root.is_none()
            || (self.pair.base_branches_repo.is_some()
                && self.pair.base_branches_repo != current_root);
        if repo_switched {
            self.pair.base_branches_repo = None;
            self.pair.base_branches = DiscoveredBranches::default();
            self.pair.base_branches_loading = false;
            if self.pair.modal == Some(PairModal::BaseBranchDropdown) {
                self.pair.modal = None;
                self.pair.dropdown_index = None;
            }
        }
        for tab in &mut self.pair.tabs {
            if tab.stage() != PairTaskStage::Create {
                continue;
            }
            let stale = match (&tab.form.base_ref_repo, &current_root) {
                (_, None) => true,
                (Some(prev), Some(cur)) => prev != cur,
                (None, Some(_)) => false,
            };
            if stale {
                tab.form.base_ref = None;
                tab.form.base_ref_repo = None;
            }
        }
    }

    /// 通过 `PairRuntime` 在后台非阻塞刷新当前仓库的本地与远程基线分支（即使 `config.git_enabled` 关闭）。
    pub(in crate::app) fn pair_refresh_base_branches(&mut self) {
        self.pair_on_repo_changed();
        let Some(repo_root) = self.pair_current_repo_root() else {
            return;
        };
        self.pair.base_branches_loading = true;
        self.ensure_pair_runtime()
            .send(PairCommand::ListBaseBranches { repo_root });
    }

    /// 返回当前主仓库名称与基线分支/提交描述，供「发起结对」右栏「基于」行展示。
    #[must_use]
    pub(crate) fn pair_repo_summary(&self) -> Option<(String, String)> {
        let root = self.pair_current_repo_root()?;
        let repo = winc_editor::display_name(&root).into_owned();
        let chosen = self.pair.active_tab().and_then(|tab| {
            if tab.stage() != PairTaskStage::Create {
                return None;
            }
            let repo_ok = tab
                .form
                .base_ref_repo
                .as_deref()
                .is_none_or(|r| r == root.as_path());
            repo_ok.then(|| tab.form.base_ref.clone()).flatten()
        });
        let base = chosen
            .or_else(|| {
                (self.git.root.as_deref() == Some(root.as_path()))
                    .then(|| self.git.status.as_ref().and_then(|s| s.head.as_ref()))
                    .flatten()
                    .map(|h| match h {
                        winc_editor::git::Head::Branch(name) => name.clone(),
                        winc_editor::git::Head::Detached(sha) => sha.clone(),
                    })
            })
            .or_else(|| {
                (self.pair.base_branches_repo.as_deref() == Some(root.as_path()))
                    .then(|| self.pair.base_branches.head.clone())
                    .flatten()
            })
            .or_else(|| {
                self.pair
                    .active_snapshot()
                    .map(|s| s.base_oid.chars().take(7).collect())
            })
            .unwrap_or_else(|| "HEAD".to_owned());
        Some((repo, base))
    }

    /// 生成不与本地已有分支、当前 `HEAD` 分支以及任意已打开结对标签冲突的可用目标分支名
    /// （如 `feature/pair-task` -> `feature/pair-task-2` -> `feature/pair-task-3`）。
    #[must_use]
    pub(crate) fn next_available_pair_branch(&self, base: &str) -> String {
        let mut taken: std::collections::HashSet<String> = std::collections::HashSet::new();
        for b in &self.git.branches {
            if !b.remote {
                taken.insert(b.name.clone());
            }
        }
        if let Some(winc_editor::git::Head::Branch(head)) =
            self.git.status.as_ref().and_then(|s| s.head.as_ref())
        {
            taken.insert(head.clone());
        }
        for tab in &self.pair.tabs {
            let form_b = tab.form.target_branch.text().trim();
            if !form_b.is_empty() {
                taken.insert(form_b.to_owned());
            }
            if let Some(snap) = &tab.snapshot {
                taken.insert(snap.target_branch.clone());
            }
            let deliv_b = tab.delivery_branch.text().trim();
            if !deliv_b.is_empty() {
                taken.insert(deliv_b.to_owned());
            }
            if let Some(delivered) = &tab.delivered {
                taken.insert(delivered.target_branch.clone());
            }
        }
        if !taken.contains(base) {
            return base.to_owned();
        }
        let mut n = 2usize;
        loop {
            let candidate = format!("{base}-{n}");
            if !taken.contains(&candidate) {
                return candidate;
            }
            n = n.saturating_add(1);
        }
    }

    /// 收集当前窗口正在打开或监视的所有受保护路径（打开的编辑器文档与活动工作区根目录），
    /// 供交付/中止判定 `keep_dev_worktree` 与后台异步退役清扫避让使用。
    #[must_use]
    pub(crate) fn pair_protected_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        for doc in &self.editor.documents {
            if let Some(path) = doc.path.as_deref() {
                paths.push(path.to_path_buf());
            }
        }
        if let Some(root) = self.editor.root() {
            paths.push(root.to_path_buf());
        }
        paths
    }

    /// 判断是否仍有打开的标签或当前工作区指向 `dev_worktree` 内部：若为真，则交付或取消时必须保留
    /// `dev-worktree/` 并写入 `.winc-pair-retired` 墓碑，绝不破坏已打开的标签页。
    ///
    /// 同时接受词法包含、规范路径包含与祖先规范匹配：既能保护位于 `dev-worktree/` 内且指向外部的
    /// 符号链接不被误删，也能兼容 macOS `/var` 与 `/private/var` 别名及默认大小写不敏感文件系统语义。
    #[must_use]
    pub(crate) fn pair_should_keep_dev_worktree(&self, dev_worktree: &Path) -> bool {
        self.pair_protected_paths()
            .into_iter()
            .any(|p| path_is_within_worktree(&p, dev_worktree))
    }

    /// 当用户关闭位于 `.pair/` 内的编辑器标签时，触发后台异步清扫已退役且不再被引用的沙盒目录。
    pub(in crate::app) fn pair_on_editor_tab_closed(&mut self, closed_path: &Path) {
        let is_pair_path = closed_path
            .components()
            .any(|c| c.as_os_str() == std::ffi::OsStr::new(".pair"));
        if !is_pair_path {
            return;
        }
        let protected_paths = self.pair_protected_paths();
        let mut roots = self.pair.retired_repo_roots.clone();
        if let Some(root) = self.git.root.as_deref().or_else(|| self.editor.root())
            && !roots.iter().any(|r| r == root)
        {
            roots.push(root.to_path_buf());
        }
        for repo_root in roots {
            self.ensure_pair_runtime().send(PairCommand::SweepRetired {
                repo_root,
                protected_paths: protected_paths.clone(),
            });
        }
    }

    /// 校验当前任务标签的「发起结对」表单并向后台线程发起启动请求。
    pub(in crate::app) fn submit_pair_create(&mut self) {
        self.pair_ensure_roster();
        let roster_len = self.pair.roster.len();
        let employee_a = self.pair.resolve_selected_employee(PairPeer::AgentA);
        let employee_b = self.pair.resolve_selected_employee(PairPeer::AgentB);

        let Some(repo_root) = self.pair_live_repo_root() else {
            if let Some(tab) = self.pair.active_tab_mut() {
                tab.form.error = Some(t!("pair-no-folder").to_owned());
            }
            self.request_redraw();
            return;
        };

        let Some(tab) = self.pair.active_tab_mut() else {
            return;
        };
        if tab.busy.is_some() {
            return;
        }
        let Some(requirement) = assemble_requirement_brief(
            tab.form.requirement.text(),
            &tab.form.attached_files,
            tab.form.selected_issue.as_ref(),
        ) else {
            tab.form.error = Some(t!("pair-err-empty-requirement").to_owned());
            self.pair.active_field = PairFieldId::Requirement;
            self.set_focus(Focus::Pair);
            self.request_redraw();
            return;
        };
        if roster_len >= 2 && tab.form.selected_employee_a == tab.form.selected_employee_b {
            tab.form.error = Some(t!("pair-err-same-employee").to_owned());
            self.request_redraw();
            return;
        }
        let target_branch = tab.form.target_branch.text().trim().to_owned();
        if target_branch.is_empty() {
            tab.form.error = Some(t!("pair-err-empty-branch").to_owned());
            self.pair.active_field = PairFieldId::TargetBranch;
            self.set_focus(Focus::Pair);
            self.request_redraw();
            return;
        }
        let base_ref = Self::resolved_form_base_ref(&tab.form, &repo_root);
        let verify_raw = tab.form.verify_command.text().trim().to_owned();
        let verify_command = (!verify_raw.is_empty()).then_some(verify_raw);
        let task_id = tab.id;
        tab.form.error = None;
        tab.busy = Some(PairBusy::Starting);
        tab.original_repo_root = Some(repo_root.clone());

        let protected_paths = self.pair_protected_paths();
        self.ensure_pair_runtime().send(PairCommand::Start {
            task_id,
            repo_root,
            base_ref,
            target_branch,
            requirement,
            employee_a: Box::new(employee_a),
            employee_b: Box::new(employee_b),
            verify_command,
            protected_paths,
        });
        self.request_redraw();
    }

    /// 请求结束当前任务标签的结对开发，进入收尾收敛与验证阶段。
    pub(in crate::app) fn pair_request_finish(&mut self) {
        let Some(tab) = self.pair.active_tab_mut() else {
            return;
        };
        if tab.snapshot.is_none() || tab.busy.is_some() {
            return;
        }
        let task_id = tab.id;
        let test_cmd = tab.form.verify_command.text().trim().to_owned();
        let test_command = (!test_cmd.is_empty()).then_some(test_cmd);
        tab.busy = Some(PairBusy::Finishing);
        tab.delivery_error = None;
        self.ensure_pair_runtime().send(PairCommand::RequestFinish {
            task_id,
            test_command,
        });
        self.request_redraw();
    }

    /// 切换是否跟随指定伙伴（点击顶栏伙伴胶囊、面板伙伴行或命令面板快捷键）。
    pub(in crate::app) fn pair_toggle_follow(&mut self, peer: PairPeer) {
        if !self.pair_active() {
            return;
        }
        if self.pair.follow.toggle(peer).is_some() {
            self.pair_apply_follow_jump();
        }
        self.request_redraw();
    }

    /// 用户主动在编辑器滚动、输入或拖动选区时立即退出跟随模式。
    pub(in crate::app) fn pair_detach_follow(&mut self) {
        if self.pair.follow.following().is_some() {
            self.pair.follow.detach();
            self.request_redraw();
        }
    }

    /// 编辑器保存回调包装：过滤无路径文档后转交 `pair_on_document_saved`。
    pub(in crate::app) fn pair_file_saved(&mut self, path: Option<&Path>) {
        if let Some(path) = path {
            self.pair_on_document_saved(path);
        }
    }

    /// 编辑器文档保存钩子：同步热重载 `CO-SOUL.md`，或通知所属任务的 `ReplicaSite::Dev`。
    pub(in crate::app) fn pair_on_document_saved(&mut self, path: &Path) {
        if let Some(root) = agents_root_dir()
            && let Some((emp_id, new_markdown)) = match_saved_employee_soul(&root, path)
        {
            if let Some(emp) = self.pair.roster.iter_mut().find(|e| e.id == emp_id) {
                emp.soul_markdown.clone_from(&new_markdown);
            }
            if self.pair.employee_draft.editing_id.as_deref() == Some(emp_id.as_str()) {
                self.pair.employee_draft.soul_markdown = new_markdown;
            }
            self.request_redraw();
            return;
        }
        let matching_task = self.pair.tabs.iter().find_map(|tab| {
            let snap = tab.snapshot.as_ref()?;
            path_is_within_worktree(path, &snap.dev_worktree).then_some(tab.id)
        });
        if let Some(task_id) = matching_task
            && let Some(runtime) = &self.pair.runtime
        {
            runtime.send(PairCommand::NotifyDevSaved {
                task_id,
                path: path.to_path_buf(),
            });
        }
    }

    /// 响应 [`super::UserEvent::Pair`]：排空后台线程消息并按 `task_id` 精准路由回对应任务标签。
    pub(in crate::app) fn pair_poll_events(&mut self) {
        let messages = match &self.pair.runtime {
            Some(runtime) => runtime.drain(),
            None => return,
        };
        if messages.is_empty() {
            return;
        }

        for msg in messages {
            self.pair_apply_ui_message(msg);
        }
        self.request_redraw();
    }

    /// 处理单条由后台运行时发回的 [`PairUiMessage`]。
    pub(in crate::app) fn pair_apply_ui_message(&mut self, msg: PairUiMessage) {
        match msg {
            PairUiMessage::TelemetryReady { codex, agy } => {
                if let Some(c) = codex {
                    self.pair.codex_refresh_started = None;
                    self.pair.codex_telemetry = Some(*c);
                }
                if let Some(a) = agy {
                    self.pair.agy_refresh_started = None;
                    self.pair.agy_telemetry = Some(*a);
                }
                if self.pair.settings_detail.is_some() {
                    self.pair.align_draft_capabilities();
                }
            }
            PairUiMessage::TelemetryRefreshFailed { target } => match target {
                Some(AgentPreset::Codex) => self.pair.codex_refresh_started = None,
                Some(AgentPreset::Agy) => self.pair.agy_refresh_started = None,
                None => {
                    self.pair.codex_refresh_started = None;
                    self.pair.agy_refresh_started = None;
                }
            },
            PairUiMessage::GitHubIssuesListed { task_id, result } => {
                if let Some(tab) = self.pair.tab_by_id_mut(task_id) {
                    tab.form.issues_loading = false;
                    match result {
                        Ok(list) => {
                            tab.form.issues_list = list;
                            tab.form.issue_error = None;
                        }
                        Err(err) => tab.form.issue_error = Some(err),
                    }
                }
            }
            PairUiMessage::GitHubIssueFetched { task_id, result } => {
                let suggested = result.as_ref().ok().map(|detail| {
                    self.next_available_pair_branch(&suggested_branch_for_issue(detail.number))
                });
                if let Some(tab) = self.pair.tab_by_id_mut(task_id) {
                    tab.form.issue_loading = false;
                    match result {
                        Ok(detail) => {
                            let cur_branch = tab.form.target_branch.text().trim();
                            if (cur_branch.is_empty()
                                || cur_branch == "feature/pair-task"
                                || cur_branch.starts_with("feature/pair-task-"))
                                && let Some(branch) = suggested
                            {
                                tab.form.target_branch.set_text(&branch);
                            }
                            tab.form.selected_issue = Some(detail);
                            tab.form.issue_error = None;
                            if self.pair.active_tab_id == task_id
                                && self.pair.modal == Some(PairModal::IssuePicker)
                            {
                                self.pair.modal = None;
                            }
                        }
                        Err(err) => tab.form.issue_error = Some(err),
                    }
                }
            }
            PairUiMessage::BaseBranchesListed { repo_root, result } => {
                if self.pair_current_repo_root().as_deref() != Some(repo_root.as_path()) {
                    return;
                }
                self.pair.base_branches_loading = false;
                if let Ok(discovered) = result {
                    self.pair.base_branches_repo = Some(repo_root.clone());
                    self.pair.base_branches = discovered;
                    for tab in &mut self.pair.tabs {
                        if tab.stage() != PairTaskStage::Create {
                            continue;
                        }
                        if let Some(chosen) = tab.form.base_ref.as_deref()
                            && !self.pair.base_branches.options.is_empty()
                            && !self
                                .pair
                                .base_branches
                                .options
                                .iter()
                                .any(|opt| opt.name == chosen)
                        {
                            tab.form.base_ref = None;
                            tab.form.base_ref_repo = None;
                        }
                    }
                }
            }
            PairUiMessage::Started { task_id, snapshot } => {
                let is_active_tab = self.pair.active_tab_id == task_id;
                if let Some(tab) = self.pair.tab_by_id_mut(task_id) {
                    tab.busy = None;
                    tab.form.error = None;
                    tab.timeline_filter = PairTimelineFilter::All;
                    tab.note_timeline_entries(&snapshot.timeline);
                    tab.snapshot = Some(*snapshot);
                    tab.delivered = None;
                }
                // 设置浮层打开期间，后台启动完成绝不抢走设置焦点。
                if is_active_tab && !self.settings.open {
                    self.pair.active_field = PairFieldId::Composer;
                }
                if is_active_tab {
                    self.relayout();
                }
            }
            PairUiMessage::Updated {
                task_id,
                snapshot,
                dev_paths_changed,
            } => {
                let is_active_tab = self.pair.active_tab_id == task_id;
                if let Some(tab) = self.pair.tab_by_id_mut(task_id) {
                    tab.note_timeline_entries(&snapshot.timeline);
                    tab.snapshot = Some(*snapshot);
                }
                if !dev_paths_changed.is_empty() {
                    self.pair_reload_synced_files(dev_paths_changed);
                }
                if is_active_tab && !self.settings.open && self.pair.follow.following().is_some() {
                    self.pair_apply_follow_jump();
                }
            }
            PairUiMessage::FinishReady {
                task_id,
                snapshot,
                preview,
            } => {
                if let Some(tab) = self.pair.tab_by_id_mut(task_id) {
                    tab.busy = None;
                    tab.delivery_error = None;
                    let mut snap = *snapshot;
                    snap.preview = Some(*preview);
                    tab.delivery_branch.set_text(&snap.target_branch);
                    if tab.commit_message.text().trim().is_empty() {
                        tab.commit_message
                            .set_text(&format!("feat: complete {}", snap.target_branch));
                    }
                    tab.snapshot = Some(snap);
                }
                // 严格遵循规范：后台验证结束不得切走前台编辑器文档，也不得抢走设置焦点。
                if self.pair.active_tab_id == task_id {
                    self.relayout();
                }
            }
            PairUiMessage::Resumed { task_id, snapshot } => {
                if let Some(tab) = self.pair.tab_by_id_mut(task_id) {
                    tab.busy = None;
                    tab.delivery_error = None;
                    tab.note_timeline_entries(&snapshot.timeline);
                    tab.snapshot = Some(*snapshot);
                }
                if self.pair.active_tab_id == task_id {
                    self.relayout();
                }
            }
            PairUiMessage::Delivered { task_id, delivered } => {
                let branch = delivered.target_branch.clone();
                let sha = delivered.commit_oid.chars().take(7).collect::<String>();
                let repo_root = delivered.repo_root.clone();
                if !self.pair.retired_repo_roots.iter().any(|r| r == &repo_root) {
                    self.pair.retired_repo_roots.push(repo_root);
                }
                if let Some(tab) = self.pair.tab_by_id_mut(task_id) {
                    tab.busy = None;
                    tab.delivery_error = None;
                    tab.delivered = Some(*delivered);
                    tab.snapshot = None;
                }
                if self.pair.active_tab_id == task_id {
                    self.pair.follow.reset();
                    self.relayout();
                }
                // 严禁调用 `switch_folder`（会关闭用户已打开的标签与终端）：原位刷新 Git 状态与分支列表即可。
                self.git_refresh();
                self.notify(
                    NoticeKind::Info,
                    t!("pair-notice-delivered", branch = branch, sha = sha),
                );
            }
            PairUiMessage::Aborted { task_id, repo_root } => {
                if !self.pair.retired_repo_roots.iter().any(|r| r == &repo_root) {
                    self.pair.retired_repo_roots.push(repo_root);
                }
                if let Some(tab) = self.pair.tab_by_id_mut(task_id) {
                    tab.busy = None;
                    tab.snapshot = None;
                    tab.original_repo_root = None;
                    tab.delivery_error = None;
                }
                if self.pair.active_tab_id == task_id {
                    self.pair.follow.reset();
                    self.relayout();
                }
                self.notify(NoticeKind::Info, t!("pair-notice-aborted"));
            }
            PairUiMessage::Error {
                task_id,
                context,
                message,
            } => {
                if let Some(id) = task_id
                    && let Some(tab) = self.pair.tab_by_id_mut(id)
                {
                    tab.busy = None;
                    match context {
                        "start" => {
                            tab.form.error = Some(message);
                            if tab.snapshot.is_none() {
                                tab.original_repo_root = None;
                            }
                        }
                        "deliver-branch-exists" => {
                            tab.delivery_error = Some(message);
                            if self.pair.active_tab_id == id && !self.settings.open {
                                self.pair.active_field = PairFieldId::DeliveryBranch;
                                self.set_focus(Focus::Pair);
                            }
                        }
                        "deliver" => tab.delivery_error = Some(message),
                        _ => self.notify(NoticeKind::Error, message),
                    }
                } else {
                    self.notify(NoticeKind::Error, message);
                }
            }
        }
    }

    /// 当三向同步向 `dev-worktree/` 写回文件后，无缝刷新文件树并重载已打开且未脏的文档缓冲区。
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
            crate::app::scroll::set_scroll_line(doc, scroll_line);
            doc.scroll_x = scroll_x;
        }
    }

    /// 根据当前跟随伙伴的最新位置立即跳转编辑器视口。
    fn pair_apply_follow_jump(&mut self) {
        let Some(snap) = self.pair.active_snapshot() else {
            return;
        };
        let presences = snap.presences.clone();
        if let Some((rel, line)) = self.pair.follow.update_presence(&presences, Instant::now()) {
            self.pair_jump_to_rel(&rel, line);
        }
    }

    /// 打开当前任务 `dev-worktree/` 中的相对路径并滚动到目标 1-based 行号（最大化时先自动还原面板）。
    #[allow(
        clippy::disallowed_methods,
        reason = "结对沙盒 dev-worktree 始终位于本机磁盘"
    )]
    pub(in crate::app) fn pair_jump_to_rel(&mut self, rel: &Path, line: usize) {
        let Some(snap) = self.pair.active_snapshot() else {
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

    /// 发送当前活动任务右栏底部的补充要求（有未移除的 `dev-worktree/` 选区时自动携带选区上下文）。
    fn pair_dispatch_composer(&mut self) {
        let selection = self.pair_active_selection();
        let Some(tab) = self.pair.active_tab_mut() else {
            return;
        };
        let instruction = tab.composer.text().trim().to_owned();
        if instruction.is_empty() || tab.snapshot.is_none() {
            return;
        }
        let task_id = tab.id;
        let target = tab.composer_target;
        tab.composer.set_text("");
        let cmd = match selection {
            Some(selection) => PairCommand::SendSelection {
                task_id,
                selection,
                instruction,
                target,
            },
            None => PairCommand::SendPrompt {
                task_id,
                instruction,
                target,
            },
        };
        self.ensure_pair_runtime().send(cmd);
        self.request_redraw();
    }

    /// 返回供结对界面绘制悬停态使用的鼠标坐标；指针移出窗口时返回无效坐标以立即清除悬停态。
    #[must_use]
    pub(crate) fn pair_mouse_position(&self) -> (f32, f32) {
        if self.pointer.cursor_inside {
            self.pointer.mouse
        } else {
            (-1.0, -1.0)
        }
    }

    /// 返回「设置 › Agent 结对」或设置内部下拉菜单区域的鼠标光标样式。
    #[must_use]
    pub(in crate::app) fn pair_settings_cursor_icon(
        &self,
        x: f32,
        y: f32,
    ) -> Option<winit::window::CursorIcon> {
        use winit::window::CursorIcon;
        if self.pair.settings_dropdown_open() {
            return Some(CursorIcon::Default);
        }
        if self.settings.selected.page() == SettingsPage::Pair && !self.settings_searching() {
            let is_field = PairState::hit_index_in(&self.pair.settings_hits, x, y)
                .is_some_and(|i| matches!(self.pair.settings_hits[i].1, PairHit::Field(_)));
            return Some(if is_field {
                CursorIcon::Text
            } else {
                CursorIcon::Default
            });
        }
        None
    }

    /// 返回底部 `PairPanel`、面板分隔条与工作区结对模态框的鼠标光标样式。
    #[must_use]
    pub(in crate::app) fn pair_cursor_icon(
        &self,
        x: f32,
        y: f32,
    ) -> Option<winit::window::CursorIcon> {
        use winit::window::CursorIcon;
        if self.pair.workspace_modal_open() {
            let is_field = PairState::hit_index_in(&self.pair.dropdown_hits, x, y)
                .is_some_and(|i| matches!(self.pair.dropdown_hits[i].1, PairHit::Field(_)));
            return Some(if is_field {
                CursorIcon::Text
            } else {
                CursorIcon::Default
            });
        }
        if self.pair_panel_shown() && self.layout.pair_divider.contains(x, y) {
            return Some(CursorIcon::ColResize);
        }
        if self.in_pair_panel(x, y) {
            let is_field = PairState::hit_index_in(&self.pair.panel_hits, x, y)
                .is_some_and(|i| matches!(self.pair.panel_hits[i].1, PairHit::Field(_)));
            return Some(if is_field {
                CursorIcon::Text
            } else {
                CursorIcon::Default
            });
        }
        None
    }

    /// 鼠标在窗口内移动时同步结对控件悬停重绘（严格遵循 Z 序：设置打开时绝不触碰底层面板）。
    pub(in crate::app) fn pair_on_mouse_move(&mut self, old_x: f32, old_y: f32, x: f32, y: f32) {
        if !self.pair_enabled() {
            return;
        }
        if self.settings.open {
            let old_state = (
                PairState::hit_index_in(&self.pair.dropdown_hits, old_x, old_y),
                PairState::hit_index_in(&self.pair.settings_hits, old_x, old_y),
            );
            let new_state = (
                PairState::hit_index_in(&self.pair.dropdown_hits, x, y),
                PairState::hit_index_in(&self.pair.settings_hits, x, y),
            );
            if old_state != new_state {
                self.request_redraw();
                self.update_cursor_icon();
            }
            return;
        }
        let relevant = self.pair.workspace_modal_open()
            || self.pair_panel_shown()
            || !self.pair.top_bar_pills.is_empty();
        if !relevant {
            return;
        }
        let old_state = (
            PairState::hit_index_in(&self.pair.dropdown_hits, old_x, old_y),
            PairState::hit_index_in(&self.pair.panel_hits, old_x, old_y),
            self.pair.pair_pill_index_at(old_x, old_y),
        );
        let new_state = (
            PairState::hit_index_in(&self.pair.dropdown_hits, x, y),
            PairState::hit_index_in(&self.pair.panel_hits, x, y),
            self.pair.pair_pill_index_at(x, y),
        );
        if old_state != new_state {
            self.request_redraw();
            self.update_cursor_icon();
        }
    }

    /// 鼠标离开窗口时清除残留的结对悬停高亮。
    pub(in crate::app) fn pair_on_cursor_left(&mut self) {
        if !self.pair_enabled() {
            return;
        }
        let (x, y) = self.pointer.mouse;
        if PairState::hit_index_in(&self.pair.dropdown_hits, x, y).is_some()
            || PairState::hit_index_in(&self.pair.settings_hits, x, y).is_some()
            || PairState::hit_index_in(&self.pair.panel_hits, x, y).is_some()
            || self.pair.pair_pill_index_at(x, y).is_some()
        {
            self.request_redraw();
        }
    }

    /// 当设置浮层打开时，优先处理设置内部打开的锚定下拉菜单点击；消费时返回 `true`。
    pub(in crate::app) fn pair_handle_settings_dropdown_click(
        &mut self,
        x: f32,
        y: f32,
        button: MouseButton,
    ) -> bool {
        if !self.settings.open || !self.pair.settings_dropdown_open() {
            return false;
        }
        if button != MouseButton::Left {
            self.pair.modal = None;
            self.request_redraw();
            return true;
        }
        if let Some(idx) = PairState::hit_index_in(&self.pair.dropdown_hits, x, y) {
            let hit = self.pair.dropdown_hits[idx].1.clone();
            self.execute_pair_hit(hit, x, y);
        } else {
            self.pair.modal = None;
            self.request_redraw();
        }
        true
    }

    /// 处理「设置 › Agent 结对」正文与标题栏内部点击；消费时返回 `true`。
    pub(in crate::app) fn pair_handle_settings_click(
        &mut self,
        x: f32,
        y: f32,
        button: MouseButton,
    ) -> bool {
        if !self.settings.open
            || self.settings.selected.page() != SettingsPage::Pair
            || self.settings_searching()
        {
            return false;
        }
        if button != MouseButton::Left {
            return false;
        }
        if let Some(idx) = PairState::hit_index_in(&self.pair.settings_hits, x, y) {
            let hit = self.pair.settings_hits[idx].1.clone();
            self.execute_pair_hit(hit, x, y);
            return true;
        }
        false
    }

    /// 处理工作区级结对浮层、顶栏伙伴胶囊、面板分隔条与底部 `PairPanel` 的鼠标点击；消费时返回 `true`。
    ///
    /// 调用前提：已经排除了 `alert`、`popup`、`settings`、`form_dialog` 与 `picker` 等更高层浮层！
    pub(in crate::app) fn pair_handle_workspace_click(
        &mut self,
        x: f32,
        y: f32,
        button: MouseButton,
    ) -> bool {
        // 1. 工作区结对模态框或面板下拉菜单打开时优先消费一切点击。
        if self.pair.workspace_modal_open() {
            if button != MouseButton::Left {
                self.pair.modal = None;
                self.request_redraw();
                return true;
            }
            if let Some(idx) = PairState::hit_index_in(&self.pair.dropdown_hits, x, y) {
                let hit = self.pair.dropdown_hits[idx].1.clone();
                self.execute_pair_hit(hit, x, y);
            } else {
                self.pair.modal = None;
                self.request_redraw();
            }
            return true;
        }

        if button != MouseButton::Left {
            return false;
        }

        // 2. 顶栏/聚焦窗格标签栏伙伴在场胶囊：点击切换 Follow Peer 模式（兼容上下分栏中的下方聚焦窗格）。
        if let Some(peer) = self
            .pair
            .top_bar_pills
            .iter()
            .find(|(rect, _)| rect.contains(x, y))
            .map(|(_, p)| *p)
            .or_else(|| {
                self.layout.pair_pills.and_then(|pills| {
                    pills
                        .pills
                        .iter()
                        .find(|pill| pill.rect.contains(x, y))
                        .map(|pill| pill.peer)
                })
            })
        {
            self.pair_toggle_follow(peer);
            return true;
        }

        // 3. 右侧 Agent 结对面板内命中项（包括标签、标签 ×、+ 与三栏交互）；顶栏空白处交给标题栏拖动窗口。
        if self.in_pair_panel(x, y) {
            if let Some(idx) = PairState::hit_index_in(&self.pair.panel_hits, x, y) {
                let hit = self.pair.panel_hits[idx].1.clone();
                self.execute_pair_hit(hit, x, y);
                return true;
            }
            if y < crate::theme::TOP_BAR_END {
                return false;
            }
            self.set_focus(Focus::Pair);
            self.request_redraw();
            return true;
        }

        false
    }

    /// 执行一条命中的 [`PairHit`] 动作。
    pub(crate) fn execute_pair_hit(&mut self, hit: PairHit, x: f32, y: f32) {
        match hit {
            PairHit::Field(id) => {
                self.pair.active_field = id;
                if let Some(field) = self.pair.field_mut(id)
                    && !field.view.stops.is_empty()
                {
                    let pos = field.view.position_at_point(x, y);
                    field.set_caret(pos, false);
                }
                self.set_focus(Focus::Pair);
            }
            PairHit::Tab(id) => self.pair_select_tab(id),
            PairHit::CloseTab(id) => self.pair_request_close_tab(id),
            PairHit::NewTab => {
                self.pair_new_tab();
            }
            PairHit::OpenPairSettings => self.open_pair_settings(),
            PairHit::OpenAgentSlotDropdown(peer) => {
                self.pair_ensure_roster();
                let idx = usize::from(peer == PairPeer::AgentB);
                self.pair.modal_scroll = 0.0;
                self.pair.dropdown_index = None;
                self.pair.dropdown_anchor = self.pair.agent_slot_rects[idx];
                self.pair.modal = Some(PairModal::AgentSlotDropdown(peer));
            }
            PairHit::OpenBaseBranchDropdown => {
                if self.pair.modal == Some(PairModal::BaseBranchDropdown) {
                    self.pair.modal = None;
                    self.pair.dropdown_index = None;
                } else {
                    self.pair_refresh_base_branches();
                    self.pair.modal_scroll = 0.0;
                    self.pair.dropdown_index = None;
                    self.pair.dropdown_anchor = self.pair.base_branch_rect;
                    self.pair.modal = Some(PairModal::BaseBranchDropdown);
                }
            }
            PairHit::SelectBaseBranch(chosen) => {
                let repo_root = self.pair_current_repo_root();
                if let Some(tab) = self.pair.active_tab_mut() {
                    tab.form.base_ref = chosen;
                    tab.form.base_ref_repo = tab.form.base_ref.as_ref().and(repo_root);
                }
                if self.pair.modal == Some(PairModal::BaseBranchDropdown) {
                    self.pair.modal = None;
                    self.pair.dropdown_index = None;
                }
            }
            PairHit::AssignEmployee { peer, id } => {
                let task_id = self.pair.active_tab_id;
                self.pair_assign_employee_to_task(task_id, peer, &id);
                self.pair.modal = None;
            }
            PairHit::OpenNewAgentInSettings(slot) => {
                self.open_pair_settings_new_agent(slot);
            }
            PairHit::OpenFilePicker => {
                if let Some(tab) = self.pair.active_tab_mut() {
                    tab.form.file_filter.set_text("");
                    tab.form.file_picker_tab = FilePickerTab::OpenTabs;
                }
                self.pair_refresh_project_files();
                self.pair.modal_scroll = 0.0;
                self.pair.modal = Some(PairModal::FilePicker);
                self.pair.active_field = PairFieldId::FileFilter;
                self.set_focus(Focus::Pair);
            }
            PairHit::SetFilePickerTab(picker_tab) => {
                if let Some(tab) = self.pair.active_tab_mut() {
                    tab.form.file_picker_tab = picker_tab;
                }
                self.pair.modal_scroll = 0.0;
                if picker_tab == FilePickerTab::ProjectFiles && self.pair.project_files.is_empty() {
                    self.pair_refresh_project_files();
                }
            }
            PairHit::AttachFilePath(path) => self.pair_attach_file(&path),
            PairHit::BrowseLocalFile => {
                self.pair.modal = None;
                self.pick(Pick::PairAttachment);
            }
            PairHit::OpenIssuePicker => {
                let need_list = if let Some(tab) = self.pair.active_tab_mut() {
                    tab.form.issue_error = None;
                    tab.form.issues_list.is_empty() && !tab.form.issues_loading
                } else {
                    false
                };
                self.pair.modal_scroll = 0.0;
                self.pair.modal = Some(PairModal::IssuePicker);
                self.pair.active_field = PairFieldId::IssueQuery;
                self.set_focus(Focus::Pair);
                if need_list {
                    self.pair_list_github_issues();
                }
            }
            PairHit::FetchIssueFromInput => {
                let query = self
                    .pair
                    .active_tab()
                    .map(|t| t.form.issue_query.text().trim().to_owned())
                    .unwrap_or_default();
                if !query.is_empty() {
                    self.pair_fetch_github_issue(&query);
                }
            }
            PairHit::FetchIssueNumber(num) => {
                self.pair_fetch_github_issue(&format!("#{num}"));
            }
            PairHit::PreviewSource(kind) => {
                self.pair.modal_scroll = 0.0;
                self.pair.modal = Some(PairModal::SourcePreview(kind));
            }
            PairHit::PreviewRequirement => {
                self.pair.modal_scroll = 0.0;
                self.pair.modal = Some(PairModal::RequirementPreview);
            }
            PairHit::RemoveSource(kind) => {
                if let Some(tab) = self.pair.active_tab_mut() {
                    match kind {
                        SourceKind::Issue => tab.form.selected_issue = None,
                        SourceKind::File(idx) => {
                            if idx < tab.form.attached_files.len() {
                                tab.form.attached_files.remove(idx);
                            }
                        }
                    }
                }
            }
            PairHit::SubmitCreate => self.submit_pair_create(),
            PairHit::ToggleFollowPeer(peer) => self.pair_toggle_follow(peer),
            PairHit::OpenSyncStatus => {
                self.pair.modal_scroll = 0.0;
                self.pair.modal = Some(PairModal::SyncStatus);
            }
            PairHit::TimelineJumpLatest => {
                if let Some(tab) = self.pair.active_tab_mut() {
                    tab.jump_timeline_latest();
                }
            }
            PairHit::SetTimelineFilter(filter) => {
                if let Some(tab) = self.pair.active_tab_mut() {
                    tab.timeline_filter = filter;
                }
            }
            PairHit::DismissSelectionChip => {
                if let Some(sel) = self.pair_active_selection()
                    && let Some(tab) = self.pair.active_tab_mut()
                {
                    tab.dismissed_selection_key =
                        Some((sel.rel_path, sel.start_line, sel.end_line));
                }
            }
            PairHit::OpenRecipientDropdown => {
                self.pair.modal_scroll = 0.0;
                self.pair.dropdown_index = None;
                self.pair.dropdown_anchor = self.pair.recipient_rect;
                self.pair.modal = Some(PairModal::RecipientDropdown);
            }
            PairHit::SetTarget(target) => {
                if let Some(tab) = self.pair.active_tab_mut() {
                    tab.composer_target = target;
                }
                if self.pair.modal == Some(PairModal::RecipientDropdown) {
                    self.pair.modal = None;
                }
            }
            PairHit::SendComposer => self.pair_dispatch_composer(),
            PairHit::RequestFinish | PairHit::Reverify => self.pair_request_finish(),
            PairHit::Jump(loc) => {
                self.pair_detach_follow();
                self.pair_jump_to_rel(&loc.rel_path, loc.line);
            }
            PairHit::DeliveryOpenFile(rel) => {
                self.pair_detach_follow();
                self.pair_jump_to_rel(&rel, 1);
            }
            PairHit::DeliveryResume => {
                let task_id = self
                    .pair
                    .active_tab()
                    .filter(|t| t.busy.is_none() && t.snapshot.is_some())
                    .map(|t| t.id);
                if let Some(task_id) = task_id {
                    self.ensure_pair_runtime()
                        .send(PairCommand::ResumeDevelopment {
                            task_id,
                            extra_prompt: None,
                        });
                }
            }
            PairHit::DeliveryCommit => {
                let prep = self.pair.active_tab().and_then(|tab| {
                    let snap = tab.snapshot.as_ref()?;
                    if tab.busy.is_some() {
                        return None;
                    }
                    let branch_raw = tab.delivery_branch.text().trim().to_owned();
                    let target_branch = (!branch_raw.is_empty()).then_some(branch_raw);
                    let raw = tab.commit_message.text().trim().to_owned();
                    let effective_branch = target_branch
                        .as_deref()
                        .unwrap_or(snap.target_branch.as_str());
                    let msg = if raw.is_empty() {
                        format!("feat: complete {effective_branch}")
                    } else {
                        raw
                    };
                    Some((tab.id, snap.dev_worktree.clone(), target_branch, msg))
                });
                if let Some((task_id, dev_worktree, target_branch, commit_message)) = prep {
                    let keep_dev_worktree = self.pair_should_keep_dev_worktree(&dev_worktree);
                    if let Some(tab) = self.pair.tab_by_id_mut(task_id) {
                        tab.busy = Some(PairBusy::Delivering);
                        tab.delivery_error = None;
                    }
                    self.ensure_pair_runtime().send(PairCommand::DeliverBranch {
                        task_id,
                        target_branch,
                        commit_message,
                        keep_dev_worktree,
                    });
                }
            }
            PairHit::LocateDeliveredBranch => {
                self.git_show_log();
            }
            PairHit::ConfirmCloseTab(task_id) => self.pair_confirm_close_tab(task_id),
            PairHit::SettingsSelectAgent(id) => self.pair_settings_open_agent(&id),
            PairHit::SettingsBackToList => {
                self.pair.settings_detail = None;
                self.pair.settings_confirm_remove = false;
                self.pair.modal = None;
                self.settings.scroll = 0.0;
                self.set_focus(Focus::Settings);
            }
            PairHit::SetEmployeeBadge(idx) => {
                self.pair.employee_draft.badge_index = idx % winc_config::BADGE_COLORS;
            }
            PairHit::OpenClientPicker => {
                self.pair.modal_scroll = 0.0;
                self.pair.dropdown_index = None;
                self.pair.dropdown_anchor = self.pair.client_row_rect;
                self.pair.modal = Some(PairModal::ClientPicker);
            }
            PairHit::PickClient(harness) => {
                if harness != self.pair.employee_draft.harness {
                    self.pair.employee_draft.harness = harness;
                    let next_model = self.pair.default_model_for(harness);
                    self.pair.employee_draft.model = next_model;
                    self.pair.employee_draft.effort = None;
                    self.pair.employee_draft.service_tier = None;
                    self.pair.align_draft_capabilities();
                }
                self.pair.modal = None;
            }
            PairHit::OpenModelPicker => {
                self.pair.modal_scroll = 0.0;
                self.pair.dropdown_index = None;
                self.pair.dropdown_anchor = self.pair.model_row_rect;
                self.pair.modal = Some(PairModal::ModelPicker);
            }
            PairHit::PickModel(model) => {
                self.pair.employee_draft.model = model;
                self.pair.align_draft_capabilities();
                self.pair.modal = None;
            }
            PairHit::OpenEffortPicker => {
                self.pair.modal_scroll = 0.0;
                self.pair.dropdown_index = None;
                self.pair.dropdown_anchor = self.pair.effort_row_rect;
                self.pair.modal = Some(PairModal::EffortPicker);
            }
            PairHit::PickEffort(effort) => {
                self.pair.employee_draft.effort = effort;
                self.pair.modal = None;
            }
            PairHit::OpenServiceTierPicker => {
                self.pair.modal_scroll = 0.0;
                self.pair.dropdown_index = None;
                self.pair.dropdown_anchor = self.pair.service_tier_row_rect;
                self.pair.modal = Some(PairModal::ServiceTierPicker);
            }
            PairHit::PickServiceTier(tier) => {
                self.pair.employee_draft.service_tier =
                    normalize_service_tier(self.pair.employee_draft.harness, tier);
                self.pair.modal = None;
            }
            PairHit::RefreshTelemetryUsage(target) => {
                self.pair_refresh_telemetry_usage(target);
            }
            PairHit::OpenEmployeeSoul => self.pair_open_current_employee_soul(),
            PairHit::SaveEmployee => self.pair_save_employee_draft(),
            PairHit::CancelEmployee => {
                self.pair.settings_detail = None;
                self.pair.settings_confirm_remove = false;
                self.pair.modal = None;
                self.settings.scroll = 0.0;
                self.set_focus(Focus::Settings);
            }
            PairHit::AskRemoveEmployee => {
                self.pair.settings_confirm_remove = true;
            }
            PairHit::CancelRemoveEmployee => {
                self.pair.settings_confirm_remove = false;
            }
            PairHit::ConfirmRemoveEmployee => {
                if let Some(id) = self.pair.employee_draft.editing_id.clone() {
                    self.pair_delete_employee(&id);
                }
            }
            PairHit::CloseModal | PairHit::ModalScrim => {
                self.pair.modal = None;
                self.pair.dropdown_index = None;
            }
            PairHit::ModalSurface => {}
        }
        self.request_redraw();
    }

    /// 当设置浮层打开且停留在「设置 › Agent 结对」时处理键盘按键（含下拉菜单 `↑`/`↓`/`Enter`/`Esc`、
    /// 详情页名称编辑、以及 `Esc` 逐层返回：下拉菜单 -> 详情子页 -> 设置主列表）；消费时返回 `true`。
    pub(in crate::app) fn pair_handle_settings_key(
        &mut self,
        event: &KeyEvent,
        base: &str,
        cmd: bool,
    ) -> bool {
        if !self.settings.open
            || self.settings.selected.page() != SettingsPage::Pair
            || self.settings_searching()
        {
            return false;
        }
        // 1. 设置内部锚定下拉菜单打开时：Esc 只关闭菜单，↑/↓/Enter 键盘选择。
        if self.pair.settings_dropdown_open() {
            let _ = self.pair_handle_dropdown_key(&event.logical_key);
            return true;
        }

        // 2. 详情子页内快捷键：Ctrl+S 保存，Esc 退回主列表，Focused 名称输入框转发文本编辑。
        if self.pair.settings_detail.is_some() {
            if cmd && base == "s" {
                self.pair_save_employee_draft();
                return true;
            }
            if matches!(event.logical_key, Key::Named(NamedKey::Escape)) {
                if self.pair.settings_confirm_remove {
                    self.pair.settings_confirm_remove = false;
                } else {
                    self.pair.settings_detail = None;
                    self.settings.scroll = 0.0;
                    self.set_focus(Focus::Settings);
                }
                self.request_redraw();
                return true;
            }
            if self.focus == Focus::Pair && self.pair.active_field == PairFieldId::EmployeeName {
                match &event.logical_key {
                    Key::Named(NamedKey::Enter) => {
                        self.pair_save_employee_draft();
                        return true;
                    }
                    _ if cmd && base == "v" => {
                        self.paste();
                        return true;
                    }
                    _ => {
                        self.on_key_field(event, base, cmd);
                        return true;
                    }
                }
            }
        }
        false
    }

    /// 处理工作区级结对浮层与底部 `PairPanel` 的键盘事件（仅在 `Settings` 关闭时调用）。
    pub(in crate::app) fn pair_handle_key(&mut self, event: &KeyEvent) -> bool {
        if event.state != ElementState::Pressed {
            return false;
        }
        self.pair_handle_logical_key(&event.logical_key)
    }

    /// 按逻辑键处理工作区级结对浮层与 `PairPanel` 的按键（供事件入口与单元测试共用）。
    pub(in crate::app) fn pair_handle_logical_key(&mut self, logical_key: &Key) -> bool {
        if self.settings.open {
            return false;
        }
        let modal = self.pair.modal.clone();
        if modal.is_none() && self.focus != Focus::Pair {
            return false;
        }
        let cmd = if cfg!(target_os = "macos") {
            self.pointer.modifiers.super_key()
        } else {
            self.pointer.modifiers.control_key()
        };

        if modal.as_ref().is_some_and(PairModal::is_anchored_dropdown)
            && self.pair_handle_dropdown_key(logical_key)
        {
            return true;
        }

        match logical_key {
            Key::Named(NamedKey::Escape) => {
                if modal.is_some() {
                    self.pair.modal = None;
                    self.pair.dropdown_index = None;
                    self.request_redraw();
                    return true;
                }
                if self.pair.follow.following().is_some() {
                    self.pair_detach_follow();
                    return true;
                }
                if self.focus == Focus::Pair {
                    self.set_focus(Focus::Editor);
                    self.request_redraw();
                    return true;
                }
                false
            }
            Key::Named(NamedKey::Tab) if self.focus == Focus::Pair && modal.is_none() => {
                if let Some(PairTaskStage::Create) = self.pair.active_tab().map(PairTaskTab::stage)
                {
                    let next = match self.pair.active_field {
                        PairFieldId::Requirement => PairFieldId::TargetBranch,
                        PairFieldId::TargetBranch => PairFieldId::VerifyCommand,
                        _ => PairFieldId::Requirement,
                    };
                    self.pair.active_field = next;
                    self.set_focus(Focus::Pair);
                    self.request_redraw();
                    return true;
                }
                false
            }
            Key::Named(NamedKey::Enter) => match self.pair.active_field {
                PairFieldId::Composer if modal.is_none() => {
                    if cmd {
                        self.pair_dispatch_composer();
                    } else if let Some(tab) = self.pair.active_tab_mut() {
                        tab.composer.insert_newline();
                    }
                    self.request_redraw();
                    true
                }
                PairFieldId::Requirement if modal.is_none() => {
                    if cmd {
                        self.submit_pair_create();
                    } else if let Some(tab) = self.pair.active_tab_mut() {
                        tab.form.requirement.insert_newline();
                    }
                    self.request_redraw();
                    true
                }
                PairFieldId::TargetBranch | PairFieldId::VerifyCommand if modal.is_none() => {
                    self.submit_pair_create();
                    true
                }
                PairFieldId::IssueQuery if modal == Some(PairModal::IssuePicker) => {
                    self.execute_pair_hit(PairHit::FetchIssueFromInput, 0.0, 0.0);
                    true
                }
                PairFieldId::DeliveryBranch | PairFieldId::CommitMessage if modal.is_none() => {
                    self.execute_pair_hit(PairHit::DeliveryCommit, 0.0, 0.0);
                    true
                }
                _ => modal.is_some(),
            },
            _ => false,
        }
    }

    /// 处理设置内部下拉菜单、工作区结对模态框与底部 `PairPanel` 三栏的滚轮滚动；消费时返回 `true`。
    pub(in crate::app) fn pair_handle_wheel(&mut self, x: f32, y: f32, dy: f32) -> bool {
        // 1. 设置浮层打开时：只允许滚动设置内部的锚定下拉菜单，绝不穿透到底部面板！
        if self.settings.open {
            if self.pair.settings_dropdown_open() {
                if self.pair.modal_viewport.contains(x, y) {
                    let max = (self.pair.modal_content_h - self.pair.modal_viewport.h).max(0.0);
                    self.pair.modal_scroll = (self.pair.modal_scroll + dy).clamp(0.0, max);
                    self.request_redraw();
                }
                return true;
            }
            return false;
        }

        // 2. 工作区结对模态框或面板下拉菜单打开时。
        if self.pair.workspace_modal_open() {
            if self.pair.modal_viewport.contains(x, y) {
                let max = (self.pair.modal_content_h - self.pair.modal_viewport.h).max(0.0);
                self.pair.modal_scroll = (self.pair.modal_scroll + dy).clamp(0.0, max);
                self.request_redraw();
            }
            return true;
        }

        // 3. 右侧 Agent 结对面板内局部滚动（多行框 -> 时间线粘底滚动 -> 文件列表 / 验证输出 -> 整列正文）。
        if self.in_pair_panel(x, y) {
            if self.pair.requirement_rect.contains(x, y)
                && let Some(tab) = self.pair.active_tab_mut()
                && tab.form.requirement.line_count() > 4
            {
                tab.form.requirement.scroll_vertical(dy);
                self.request_redraw();
                return true;
            }
            if self.pair.composer_rect.contains(x, y)
                && let Some(tab) = self.pair.active_tab_mut()
                && tab.composer.line_count() > 5
            {
                tab.composer.scroll_vertical(dy);
                self.request_redraw();
                return true;
            }
            if let Some(tab) = self.pair.active_tab_mut() {
                if tab.timeline_viewport.contains(x, y) {
                    let next = tab.timeline_state().scroll + dy;
                    tab.set_timeline_scroll(next);
                    self.request_redraw();
                    return true;
                }
                if tab.files_viewport.contains(x, y)
                    && tab.files_content_h > tab.files_viewport.h + 0.5
                {
                    let max = (tab.files_content_h - tab.files_viewport.h).max(0.0);
                    tab.files_scroll = (tab.files_scroll + dy).clamp(0.0, max);
                    self.request_redraw();
                    return true;
                }
                if tab.output_viewport.contains(x, y)
                    && tab.output_content_h > tab.output_viewport.h + 0.5
                {
                    let max = (tab.output_content_h - tab.output_viewport.h).max(0.0);
                    tab.output_scroll = (tab.output_scroll + dy).clamp(0.0, max);
                    self.request_redraw();
                    return true;
                }
                if tab.body_viewport.contains(x, y) {
                    let max = (tab.body_content_h - tab.body_viewport.h).max(0.0);
                    tab.body_scroll = (tab.body_scroll + dy).clamp(0.0, max);
                    self.request_redraw();
                    return true;
                }
            }
            return true;
        }

        false
    }

    /// 返回当前打开的文档若位于当前任务 `dev-worktree/` 时的相对路径，供编辑器协同叠加层匹配伙伴在场状态。
    #[must_use]
    pub(crate) fn pair_doc_rel_path(&self, index: usize) -> Option<PathBuf> {
        let snap = self.pair.active_snapshot()?;
        let path = self.editor.documents.get(index)?.path.as_deref()?;
        rel_path_within_worktree(path, &snap.dev_worktree)
    }

    /// 解析发起结对表单针对指定 `repo_root` 实际应提交的基线引用。
    #[must_use]
    pub(crate) fn resolved_form_base_ref(
        form: &PairCreateForm,
        repo_root: &Path,
    ) -> Option<String> {
        form.base_ref_repo
            .as_deref()
            .is_none_or(|r| r == repo_root)
            .then(|| form.base_ref.clone())
            .flatten()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }

    /// 处理锚定下拉菜单的 `Esc` / `↑` / `↓` / `Enter` 键盘导航，按完整条目列表对齐高亮下标并自动滚入视口。
    fn pair_handle_dropdown_key(&mut self, logical_key: &Key) -> bool {
        let item_hits: Vec<PairHit> = if !self.pair.dropdown_items.is_empty() {
            self.pair
                .dropdown_items
                .iter()
                .map(|(_, _, h)| h.clone())
                .collect()
        } else {
            self.pair
                .dropdown_hits
                .iter()
                .filter(|(_, h)| !matches!(h, PairHit::ModalScrim | PairHit::ModalSurface))
                .map(|(_, h)| h.clone())
                .collect()
        };
        match logical_key {
            Key::Named(NamedKey::Escape) => {
                self.pair.modal = None;
                self.pair.dropdown_index = None;
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::ArrowDown) if !item_hits.is_empty() => {
                let next = self
                    .pair
                    .dropdown_index
                    .map_or(0, |i| (i + 1) % item_hits.len());
                self.pair.dropdown_index = Some(next);
                self.pair_scroll_dropdown_item_into_view(next);
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::ArrowUp) if !item_hits.is_empty() => {
                let next = self.pair.dropdown_index.map_or(item_hits.len() - 1, |i| {
                    if i == 0 { item_hits.len() - 1 } else { i - 1 }
                });
                self.pair.dropdown_index = Some(next);
                self.pair_scroll_dropdown_item_into_view(next);
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::Enter) => {
                if let Some(idx) = self.pair.dropdown_index
                    && let Some(hit) = item_hits.get(idx).cloned()
                {
                    self.execute_pair_hit(hit, 0.0, 0.0);
                } else {
                    self.pair.modal = None;
                }
                self.pair.dropdown_index = None;
                true
            }
            _ => false,
        }
    }

    /// 当键盘高亮条目超出锚定下拉菜单当前可视区时，自动滚动 `modal_scroll` 将其滚入视口。
    fn pair_scroll_dropdown_item_into_view(&mut self, idx: usize) {
        let Some(&(item_top, item_bottom, _)) = self.pair.dropdown_items.get(idx) else {
            return;
        };
        let view_h = self.pair.modal_viewport.h;
        if view_h <= 0.0 {
            return;
        }
        let max_scroll = (self.pair.modal_content_h - view_h).max(0.0);
        if item_top < self.pair.modal_scroll {
            self.pair.modal_scroll = item_top.clamp(0.0, max_scroll);
        } else if item_bottom > self.pair.modal_scroll + view_h {
            self.pair.modal_scroll = (item_bottom - view_h).clamp(0.0, max_scroll);
        }
    }

    /// 返回当前活动任务两位伙伴的实时协同在场状态。
    #[must_use]
    pub(crate) fn pair_presences(&self) -> Option<&[PeerPresence; 2]> {
        self.pair.active_snapshot().map(|s| &s.presences)
    }

    /// 计算单个顶栏伙伴胶囊在当前 UI 小号字体下的宽度（逻辑像素）。
    ///
    /// 直接复用真实字体系统（有渲染器时取渲染器的 `font_system()`，否则取 `self.frame.fonts`）
    /// 测量标签字形宽度，彻底消除字符数估算偏差。
    #[must_use]
    pub(in crate::app) fn pair_pill_width(&self, label: &str) -> f32 {
        let font = cpui_render::Font::ui(self.fonts.ui_small);
        let text_w = self
            .frame
            .renderer
            .as_ref()
            .map(|r| r.font_system().measure(font, label))
            .unwrap_or_else(|| self.frame.fonts.measure(font, label));
        (text_w + crate::layout::pair::PAIR_PILL_EXTRA_W).ceil()
    }
}

/// 判断 `path` 是否位于 `dev_worktree` 内（词法包含、规范路径包含或祖先规范匹配任一成立即视为包含）。
fn path_is_within_worktree(path: &Path, dev_worktree: &Path) -> bool {
    rel_path_within_worktree(path, dev_worktree).is_some()
}

/// 计算 `path` 相对于 `dev_worktree` 的路径（依次尝试词法包含、规范路径包含与祖先规范匹配）。
fn rel_path_within_worktree(path: &Path, dev_worktree: &Path) -> Option<PathBuf> {
    if let Some(rel) = strip_prefix_normalized(path, dev_worktree) {
        return Some(rel);
    }

    let dev_canon = canonicalize_best_effort(dev_worktree);
    let path_canon = canonicalize_best_effort(path);
    if let Some(rel) = strip_prefix_normalized(&path_canon, &dev_canon) {
        return Some(rel);
    }

    // 处理同时存在外层根目录别名（如 `/var` → `/private/var`）与工作树内部外指符号链接的场景。
    let dev_canon_key = comparable_path_key(&dev_canon);
    if !dev_canon_key.is_empty() {
        let mut cur = normalize_lexical(path);
        let mut tail = Vec::new();
        while let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
            if !cur.pop() {
                break;
            }
            if let Ok(anc_canon) = winc_config::files::canonicalize(&cur)
                && comparable_path_key(&anc_canon) == dev_canon_key
            {
                let mut rel = PathBuf::new();
                for part in tail.into_iter().rev() {
                    rel.push(part);
                }
                return Some(rel);
            }
        }
    }

    None
}

/// 词法规约 `.` 与 `..` 组件（不解析符号链接，不触发磁盘访问）。
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                None | Some(Component::ParentDir | Component::CurDir) => out.push(comp.as_os_str()),
            },
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

/// 在不解析符号链接的前提下，按跨平台分隔符与默认大小写语义剥离 `root` 前缀。
fn strip_prefix_normalized(path: &Path, root: &Path) -> Option<PathBuf> {
    let path_lex = normalize_lexical(path);
    let root_lex = normalize_lexical(root);
    let raw_root = root_lex.to_string_lossy().replace('\\', "/");
    let raw_root = raw_root
        .strip_prefix("//?/")
        .unwrap_or(&raw_root)
        .trim_end_matches('/');
    if raw_root.is_empty() {
        return None;
    }
    if let Ok(rel) = path_lex.strip_prefix(&root_lex) {
        return Some(rel.to_path_buf());
    }
    let raw_path = path_lex.to_string_lossy().replace('\\', "/");
    let raw_path = raw_path
        .strip_prefix("//?/")
        .unwrap_or(&raw_path)
        .trim_end_matches('/');
    let path_key = comparable_str_key(raw_path);
    let root_key = comparable_str_key(raw_root);
    if path_key == root_key {
        return Some(PathBuf::new());
    }
    if path_key.starts_with(&root_key) && raw_path.as_bytes().get(root_key.len()) == Some(&b'/') {
        return Some(PathBuf::from(&raw_path[root_key.len() + 1..]));
    }
    None
}

/// 生成跨平台统一分隔符的路径比较键（Windows 与 macOS 默认文件系统均不区分大小写）。
fn comparable_path_key(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let trimmed = s.strip_prefix("//?/").unwrap_or(&s).trim_end_matches('/');
    comparable_str_key(trimmed)
}

/// 按目标平台默认文件系统大小写语义归一化已清理的路径字符串。
fn comparable_str_key(trimmed: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_owned()
    }
}

/// 尽力规范化路径（叶文件尚未存在时沿最深已存在祖先规范化），消除 macOS `/var` 与 `/private/var` 差异。
fn canonicalize_best_effort(path: &Path) -> PathBuf {
    if let Ok(canon) = winc_config::files::canonicalize(path) {
        return canon;
    }
    let mut existing = path.to_path_buf();
    let mut tail = Vec::new();
    while let Some(name) = existing.file_name() {
        tail.push(name.to_os_string());
        if !existing.pop() {
            return path.to_path_buf();
        }
        if let Ok(mut base) = winc_config::files::canonicalize(&existing) {
            for part in tail.into_iter().rev() {
                base.push(part);
            }
            return base;
        }
    }
    path.to_path_buf()
}
