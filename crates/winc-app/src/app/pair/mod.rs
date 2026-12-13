//! 实时双智能体结对编程会话控制器与界面状态。
//!
//! 本模块以低侵入插件方式挂载到 [`App`]，采用 Winc 原生「左侧栏导航/运行态 + 主编辑岛配置/代码」分工：
//! 1. **主编辑岛 · 发起结对（`PairMainPage::Create`）**：居中 `700px` Winc 设置风格纸面，支持组合需求输入
//!    （原生多行文本 + 关联本地/项目/已打开文件 + GitHub Issue）、结对员工选择、基于/分支名称/验证命令；
//! 2. **主编辑岛 · Agent 员工（`PairMainPage::Employee`）**：单行设置项（名称、颜色、客户端、模型、推理强度）、
//!    真实订阅与用量（Codex / Antigravity 实时探测）以及单行 `CO-SOUL.md`（点击在 Winc 原生编辑区打开并热重载）；
//! 3. **一起开发 & 完成交付**：左侧栏实时展示双轨筛选、统一时间线（员工真实姓名与徽章色）及选区补充框，
//!    主编辑岛显示 `dev-worktree/` 实时代码与 Zed 风格远端伙伴光标/姓名旗标/顶栏跟随胶囊。

pub(crate) mod adapter;
pub(crate) mod follow;
pub(crate) mod multiline;
pub(crate) mod roster;
pub(crate) mod runtime;
pub(crate) mod sources;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use cpui_render::Rect;
use winc_core::Lines;
use winc_editor::Changes;
use winc_i18n::t;
use wincco_agent::{HarnessTelemetry, format_reset_clock};
use wincco_pair::{
    JumpLocation, PairPeer, PeerPresence, SelectionContext, TargetPeer, TimelineEventKind,
};
use winit::event::{ElementState, KeyEvent, MouseButton};
use winit::keyboard::{Key, NamedKey};

pub(crate) use adapter::AgentPreset;
pub(crate) use follow::FollowController;
pub(crate) use multiline::PairMultilineField;
pub(crate) use roster::{
    AgentEmployee, agents_root_dir, allocate_employee_id, default_employees, delete_employee,
    employee_soul_path, load_or_seed_roster, match_saved_employee_soul, normalize_model_and_effort,
    save_employee,
};
pub(crate) use runtime::{PairCommand, PairRuntimeHandle, PairSnapshot, PairUiMessage};
pub(crate) use sources::{
    AttachedFile, GitHubIssueDetail, GitHubIssueSummary, assemble_requirement_brief,
    load_attached_file, suggested_branch_for_issue,
};

use super::workspace::files::Pick;
use super::{App, Focus, NoticeKind};
use crate::field::TextField;
use crate::layout::SidebarView;

/// 主编辑岛当前展示的结对页面。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum PairMainPage {
    /// 原生代码编辑器（以及结对运行态的 `dev-worktree/` 协同编辑器 / `CO-SOUL.md` Markdown 标签）。
    #[default]
    Editor,
    /// 主岛居中 `700px` 纸面：「发起结对」多来源需求配置页。
    Create,
    /// 主岛居中 `700px` 纸面：「Agent 员工」详情或招募页。
    Employee,
}

/// 结对运行态侧栏时间线的轨道筛选状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum PairTimelineFilter {
    /// 显示全部事件。
    #[default]
    All,
    /// 仅显示思考主导相关事件（方案、反例、约定、用户指令等）。
    Thought,
    /// 仅显示实际编辑活动相关事件（代码编辑、同步冲突）。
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

/// 结对模块中当前激活的模态对话框或下拉菜单类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PairModal {
    /// `460px`：为指定槽位选择结对 Agent。
    EmployeePicker(PairPeer),
    /// 贴合「客户端」设置行的下拉选择菜单。
    ClientPicker,
    /// 贴合「模型」设置行的下拉选择菜单。
    ModelPicker,
    /// 贴合「推理强度」设置行的下拉选择菜单。
    EffortPicker,
    /// `560px`：添加需求文件（打开的标签 / 项目文件 / 本地文件）。
    FilePicker,
    /// `560px`：检索并添加 GitHub Issue。
    IssuePicker,
    /// `560px`：只读查看单条已添加来源的正文。
    SourcePreview(SourceKind),
    /// `460px`：显式确认移除 Agent。
    ConfirmRemoveEmployee { id: String, name: String },
    /// 完成开发 · 交付分支预览对话框。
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
    /// 主岛「发起结对」：多行需求描述。
    #[default]
    Requirement,
    /// 主岛「发起结对」：分支名称。
    TargetBranch,
    /// 主岛「发起结对」：验证命令。
    VerifyCommand,
    /// 侧栏运行态底部：补充指令输入框。
    Composer,
    /// 交付预览模态框：提交信息输入框。
    CommitMessage,
    /// 主岛「Agent 员工」：员工名称。
    EmployeeName,
    /// 「添加文件」选择器：路径过滤输入框。
    FileFilter,
    /// 「GitHub Issue」选择器：编号 / URL 输入框。
    IssueQuery,
}

/// 结对界面中记录的可点击命中目标（侧栏、主编辑岛与模态框共用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PairHit {
    /// 聚焦指定输入框。
    Field(PairFieldId),
    /// 切换主编辑岛页面（发起结对 / Agent 员工）。
    OpenMainPage(PairMainPage),
    /// 从配置页返回当前运行中的结对代码编辑器。
    ReturnToLivePair,
    /// 选中侧栏某位员工并在主岛打开详情。
    SelectEmployee(String),
    /// 进入主岛「招募 Agent 员工」空白表单（可选指定完成后自动填入的槽位）。
    StartRecruit(Option<PairPeer>),
    /// 打开指定结对槽位的员工选择弹窗。
    OpenEmployeePicker(PairPeer),
    /// 为指定槽位指派员工 ID。
    AssignEmployee { peer: PairPeer, id: String },
    /// 打开「添加文件」弹窗。
    OpenFilePicker,
    /// 切换「添加文件」弹窗中的来源分段。
    SetFilePickerTab(FilePickerTab),
    /// 关联指定路径的文件到本次需求。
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
    /// 移除某项已添加来源。
    RemoveSource(SourceKind),
    /// 提交创建结对表单。
    SubmitCreate,
    /// Agent 详情页：选择徽章颜色下标。
    SetEmployeeBadge(usize),
    /// Agent 详情页：打开「客户端」下拉选择列表。
    OpenClientPicker,
    /// Agent 详情页：从列表中选择客户端（`Codex` / `Antigravity`）。
    PickClient(AgentPreset),
    /// Agent 详情页：打开「模型」下拉选择列表。
    OpenModelPicker,
    /// Agent 详情页：从列表中选择模型（`None` 表示客户端默认）。
    PickModel(Option<String>),
    /// Agent 详情页：打开「推理强度」下拉选择列表。
    OpenEffortPicker,
    /// Agent 详情页：从列表中选择客户端原生推理强度（`None` 表示 `"default"`）。
    PickEffort(Option<String>),
    /// 手动刷新本机客户端订阅与用量遥测。
    RefreshTelemetry,
    /// 员工详情页：在 Winc 原生编辑区打开该员工的 `CO-SOUL.md` 标签页。
    OpenEmployeeSoul,
    /// 员工详情页：保存修改或完成招募。
    SaveEmployee,
    /// 员工详情页：取消修改。
    CancelEmployee,
    /// 员工详情页：点击明确的「移除」按钮，弹出确认框。
    AskRemoveEmployee,
    /// 确认移除员工弹窗：执行删除。
    ConfirmRemoveEmployee,
    /// 运行态侧栏：点击双轨行筛选/取消筛选时间线。
    ToggleTimelineFilter(PairTimelineFilter),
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
    /// 切换补充指令的目标伙伴（双方 / 员工 A / 员工 B）。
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

/// 「Agent 员工」详情/招募编辑草稿。
#[derive(Debug, Clone)]
pub(crate) struct EmployeeDraft {
    /// `Some(id)` 编辑已有员工；`None` 表示招募新员工。
    pub(crate) editing_id: Option<String>,
    /// 若从某个结对槽位选择器点击「招募 Agent 员工」进入，招募完成后自动回填该槽位。
    pub(crate) assign_to_slot: Option<PairPeer>,
    /// 员工名称输入框。
    pub(crate) name: TextField,
    /// 员工角色定位（沿用后端字段保留）。
    pub(crate) role_title: String,
    /// 徽章色下标（`0..winc_config::BADGE_COLORS`）。
    pub(crate) badge_index: usize,
    /// 绑定的客户端（`Codex` / `Antigravity`）。
    pub(crate) harness: AgentPreset,
    /// 固定模型 ID（`None` 表示使用客户端默认）。
    pub(crate) model: Option<String>,
    /// 推理强度（`None` 表示默认）。
    pub(crate) effort: Option<String>,
    /// 灵魂文档内容缓存。
    pub(crate) soul_markdown: String,
    /// 校验失败时的简短错误提示。
    pub(crate) error: Option<String>,
}

impl Default for EmployeeDraft {
    fn default() -> Self {
        Self::new_recruit(None, 0)
    }
}

impl EmployeeDraft {
    /// 从已有员工档案初始化编辑草稿（自动兼容并归一化旧版 Agy 带强度后缀模型 ID）。
    #[must_use]
    pub(crate) fn from_employee(emp: &AgentEmployee) -> Self {
        let mut name = TextField::default();
        name.set_text(&emp.name);
        let (model, effort) =
            normalize_model_and_effort(emp.harness, emp.model.clone(), emp.effort.clone());
        Self {
            editing_id: Some(emp.id.clone()),
            assign_to_slot: None,
            name,
            role_title: emp.role_title.clone(),
            badge_index: emp.badge_index % winc_config::BADGE_COLORS,
            harness: emp.harness,
            model,
            effort,
            soul_markdown: emp.soul_markdown.clone(),
            error: None,
        }
    }

    /// 创建空白招募草稿。
    #[must_use]
    pub(crate) fn new_recruit(assign_to_slot: Option<PairPeer>, badge_index: usize) -> Self {
        Self {
            editing_id: None,
            assign_to_slot,
            name: TextField::default(),
            role_title: String::new(),
            badge_index: badge_index % winc_config::BADGE_COLORS,
            harness: AgentPreset::Codex,
            model: None,
            effort: Some("high".to_owned()),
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

    /// 构造用于预览头像/名称的临时员工对象。
    #[must_use]
    pub(crate) fn preview_employee(&self) -> AgentEmployee {
        let raw_name = self.name.text().trim();
        AgentEmployee {
            id: self.editing_id.clone().unwrap_or_default(),
            name: if raw_name.is_empty() {
                "Agent".to_owned()
            } else {
                raw_name.to_owned()
            },
            role_title: self.role_title.clone(),
            badge_index: self.badge_index % winc_config::BADGE_COLORS,
            harness: self.harness,
            model: self.model.clone(),
            effort: self.effort.clone(),
            soul_markdown: self.soul_markdown.clone(),
        }
    }
}

/// 第一阶段「发起结对」多来源需求表单状态。
pub(crate) struct PairCreateForm {
    /// 多行开发需求输入框。
    pub(crate) requirement: PairMultilineField,
    /// 已关联的本地参考文档/代码文件列表。
    pub(crate) attached_files: Vec<AttachedFile>,
    /// 「添加文件」弹窗当前分段。
    pub(crate) file_picker_tab: FilePickerTab,
    /// 「添加文件」弹窗路径过滤框。
    pub(crate) file_filter: TextField,
    /// GitHub Issue 检索输入框（`#123` / `owner/repo#123` / URL）。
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
            requirement: PairMultilineField::new(),
            attached_files: Vec::new(),
            file_picker_tab: FilePickerTab::OpenTabs,
            file_filter: TextField::default(),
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
    /// 主编辑岛当前显示的结对视图页面。
    pub(crate) main_page: PairMainPage,
    /// 持久化 Agent 员工花名册（首次打开结对视图时按需加载或播种）。
    pub(crate) roster: Vec<AgentEmployee>,
    /// 是否已从磁盘加载过员工花名册。
    pub(crate) roster_loaded: bool,
    /// 主岛「Agent 员工」页面的当前编辑草稿。
    pub(crate) employee_draft: EmployeeDraft,
    /// 最近一次后台探测得到的本机 Codex 订阅/配额/模型遥测。
    pub(crate) codex_telemetry: Option<HarnessTelemetry>,
    /// 最近一次后台探测得到的本机 Antigravity 订阅/配额/模型遥测。
    pub(crate) agy_telemetry: Option<HarnessTelemetry>,
    /// 是否正在后台刷新本机客户端遥测。
    pub(crate) telemetry_loading: bool,
    /// 「添加文件 -> 项目文件」缓存的 `(绝对路径, 相对展示路径)` 列表。
    pub(crate) project_files: Vec<(PathBuf, String)>,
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
    /// 侧栏运行态时间线轨道筛选。
    pub(crate) timeline_filter: PairTimelineFilter,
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
    /// 主岛纸面竖直滚动偏移与视口记录。
    pub(crate) main_scroll: f32,
    pub(crate) main_viewport: Rect,
    pub(crate) main_content_h: f32,
    /// 侧栏列表竖直滚动偏移与视口记录（空闲花名册和运行态时间线共用）。
    pub(crate) timeline_scroll: f32,
    pub(crate) timeline_viewport: Rect,
    pub(crate) timeline_content_h: f32,
    /// 通用弹窗内容滚动偏移与视口记录（选择器 / 来源预览）。
    pub(crate) modal_scroll: f32,
    pub(crate) modal_viewport: Rect,
    pub(crate) modal_content_h: f32,
    /// 需求多行输入框本帧矩形（用于优先响应内部滚轮滚动）。
    pub(crate) requirement_rect: Rect,
    /// 当前锚定下拉菜单（客户端 / 模型 / 推理强度）所对应的设置行矩形。
    pub(crate) dropdown_anchor: Rect,
    /// 本帧「客户端 / 模型 / 推理强度」三行设置项的屏幕矩形（供点击时锚定下拉菜单）。
    pub(crate) client_row_rect: Rect,
    pub(crate) model_row_rect: Rect,
    pub(crate) effort_row_rect: Rect,
    /// 交付预览差异区与测试输出区滚动状态。
    pub(crate) delivery_diff_scroll: f32,
    pub(crate) delivery_test_scroll: f32,
    pub(crate) delivery_diff_viewport: Rect,
    pub(crate) delivery_diff_content_h: f32,
    pub(crate) delivery_test_viewport: Rect,
    pub(crate) delivery_test_content_h: f32,
    /// 本帧记录的侧栏、主岛与模态框可点击区域（靠后者命中优先级更高）。
    pub(crate) hits: Vec<(Rect, PairHit)>,
    /// 本帧记录的顶栏伙伴在场胶囊区域。
    pub(crate) top_bar_pills: Vec<(Rect, PairPeer)>,
}

impl Default for PairState {
    fn default() -> Self {
        Self {
            runtime: None,
            main_page: PairMainPage::Editor,
            roster: Vec::new(),
            roster_loaded: false,
            employee_draft: EmployeeDraft::default(),
            codex_telemetry: None,
            agy_telemetry: None,
            telemetry_loading: false,
            project_files: Vec::new(),
            snapshot: None,
            original_repo_root: None,
            follow: FollowController::default(),
            modal: None,
            busy: None,
            form: PairCreateForm::default(),
            timeline_filter: PairTimelineFilter::All,
            composer: TextField::default(),
            composer_target: TargetPeer::Both,
            commit_message: TextField::default(),
            delivery_error: None,
            active_field: PairFieldId::Requirement,
            main_scroll: 0.0,
            main_viewport: Rect::default(),
            main_content_h: 0.0,
            timeline_scroll: 0.0,
            timeline_viewport: Rect::default(),
            timeline_content_h: 0.0,
            modal_scroll: 0.0,
            modal_viewport: Rect::default(),
            modal_content_h: 0.0,
            requirement_rect: Rect::default(),
            dropdown_anchor: Rect::default(),
            client_row_rect: Rect::default(),
            model_row_rect: Rect::default(),
            effort_row_rect: Rect::default(),
            delivery_diff_scroll: 0.0,
            delivery_test_scroll: 0.0,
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
        self.main_viewport = Rect::default();
        self.timeline_viewport = Rect::default();
        self.modal_viewport = Rect::default();
        self.requirement_rect = Rect::default();
        self.client_row_rect = Rect::default();
        self.model_row_rect = Rect::default();
        self.effort_row_rect = Rect::default();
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
            PairFieldId::EmployeeName => &mut self.employee_draft.name,
            PairFieldId::FileFilter => &mut self.form.file_filter,
            PairFieldId::IssueQuery => &mut self.form.issue_query,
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
        if let Some(snap) = &self.snapshot {
            match peer {
                PairPeer::AgentA => snap.agent_a_badge,
                PairPeer::AgentB => snap.agent_b_badge,
            }
        } else {
            self.resolve_selected_employee(peer).badge_index
        }
    }

    /// 返回指定伙伴的真实姓名（用于顶栏跟随胶囊、编辑器远端姓名旗标、双轨、时间线与补充指令分段按钮）。
    #[must_use]
    pub(crate) fn peer_display_name(&self, peer: PairPeer) -> String {
        if let Some(snap) = &self.snapshot {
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

    /// 返回指定伙伴用于顶栏胶囊与编辑器旗标的简洁标签（员工真实姓名）。
    #[must_use]
    pub(crate) fn peer_pill_label(&self, peer: PairPeer) -> String {
        self.peer_display_name(peer)
    }

    /// 根据当前草稿内容生成一个简洁的标题，用于左侧栏「结对任务」草稿行。
    #[must_use]
    pub(crate) fn draft_title(&self) -> String {
        if let Some(issue) = &self.form.selected_issue {
            return format!("#{} · {}", issue.number, issue.title);
        }
        if let Some(line) = self
            .form
            .requirement
            .text()
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
        {
            return line.to_owned();
        }
        if let Some(file) = self.form.attached_files.first() {
            return file.rel_display.clone();
        }
        t!("pair-draft-untitled").to_owned()
    }

    /// 返回指定客户端的实时遥测快照。
    #[must_use]
    pub(crate) fn telemetry_for(&self, harness: AgentPreset) -> Option<&HarnessTelemetry> {
        match harness {
            AgentPreset::Codex => self.codex_telemetry.as_ref(),
            AgentPreset::Agy => self.agy_telemetry.as_ref(),
        }
    }

    /// 返回指定客户端的可用模型列表（优先使用实时探测结果，离线时提供简洁回退列表）。
    ///
    /// 第一项始终为 `(None, 客户端默认)`。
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
            AgentPreset::Codex => &[("gpt-5.4", "GPT-5.4"), ("gpt-5.3-codex", "GPT-5.3-Codex")],
            AgentPreset::Agy => &[
                ("gemini-3-pro", "Gemini 3 Pro"),
                ("claude-sonnet", "Claude Sonnet"),
                ("gpt-5.4", "GPT-5.4"),
            ],
        };
        for (id, label) in fallback {
            out.push((Some((*id).to_owned()), (*label).to_owned()));
        }
        out
    }

    /// 返回员工当前所选模型的展示名（未固定时显示客户端默认或探测列表首项）。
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

    /// 返回指定客户端的默认基础模型 ID（优先取遥测模型列表首项，离线返回 `None`）。
    #[must_use]
    pub(crate) fn default_model_for(&self, harness: AgentPreset) -> Option<String> {
        self.telemetry_for(harness)
            .and_then(|tele| tele.models.first())
            .map(|m| m.id.clone())
    }

    /// 查询某客户端指定模型探测到的原生 `supported_efforts`：
    /// - `Some(vec![])` 表示已知该模型不支持独立推理强度（如 `Orchestrator (Neon)`）；
    /// - `Some(non_empty)` 表示该模型明确声明的客户端原生强度列表；
    /// - `None` 表示遥测尚未就绪或该模型不在当前探测列表中，应使用客户端离线回退列表。
    #[must_use]
    pub(crate) fn model_supported_efforts(
        &self,
        harness: AgentPreset,
        model: Option<&str>,
    ) -> Option<Vec<String>> {
        let tele = self.telemetry_for(harness)?;
        if tele.models.is_empty() {
            return None;
        }
        let target = match model.map(str::trim).filter(|s| !s.is_empty()) {
            Some(id) => tele.models.iter().find(|m| m.id == id)?,
            None => tele.models.first()?,
        };
        Some(target.supported_efforts.clone())
    }

    /// 返回指定客户端与模型对应的默认原生推理强度原词（若模型无独立强度则返回 `None`）。
    #[must_use]
    pub(crate) fn default_effort_for(
        &self,
        harness: AgentPreset,
        model: Option<&str>,
    ) -> Option<String> {
        if let Some(tele) = self.telemetry_for(harness)
            && !tele.models.is_empty()
        {
            let target = match model.map(str::trim).filter(|s| !s.is_empty()) {
                Some(id) => tele.models.iter().find(|m| m.id == id),
                None => tele.models.first(),
            };
            if let Some(m) = target {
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
        }
        match harness {
            AgentPreset::Codex => Some("high".to_owned()),
            AgentPreset::Agy => Some("medium".to_owned()),
        }
    }

    /// 返回当前客户端与模型可选的客户端原生推理强度列表（原样英文标识，绝不翻译为中文）。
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

    /// 将推理强度值格式化为客户端原生英文原词（绝不翻译为中文；未指定时返回 `"default"`）。
    #[must_use]
    pub(crate) fn effort_label(effort: Option<&str>) -> String {
        match effort.map(str::trim) {
            Some(raw) if !raw.is_empty() => raw.to_owned(),
            _ => "default".to_owned(),
        }
    }

    /// 在切换模型后校验并自动对齐 `employee_draft.effort` 至新模型实际支持的合法原生强度。
    pub(crate) fn align_draft_effort_to_model(&mut self) {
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
                let valid = opts.contains(&self.employee_draft.effort);
                if !valid {
                    self.employee_draft.effort = self.default_effort_for(harness, model.as_deref());
                }
            }
        }
    }

    /// 返回某位 Agent 的短配额文本、是否预警以及是否回退为周窗口（无进度条）。
    ///
    /// 优先显示 5 小时窗口；当客户端仅提供周窗口（如部分 Codex 订阅）时自动回退显示周余量。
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

    /// 返回某位 Agent 在侧栏或选择器右侧显示的短配额文本与是否预警（无进度条）。
    #[must_use]
    pub(crate) fn short_quota_summary(&self, emp: &AgentEmployee) -> (String, bool) {
        let (text, warn, _) = self.short_quota_summary_with_kind(emp);
        (text, warn)
    }

    /// 返回某位员工的每周短配额文本（若有），用于「发起结对」54px 员工选择行右侧。
    #[must_use]
    pub(crate) fn weekly_quota_summary(&self, emp: &AgentEmployee) -> Option<(String, bool)> {
        let tele = self.telemetry_for(emp.harness)?;
        if !tele.installed || !tele.signed_in {
            return None;
        }
        let win = matching_quota_window(tele, emp.model.as_deref(), true)?;
        let pct = win.remaining_percent.round() as u32;
        Some((t!("pair-quota-week-short", pct = pct), pct <= 10))
    }

    /// 返回某位置命中 `self.pair.hits` 最上层条目的下标。
    #[must_use]
    pub(crate) fn pair_hit_index_at(&self, x: f32, y: f32) -> Option<usize> {
        self.hits
            .iter()
            .enumerate()
            .rev()
            .find(|(_, (rect, _))| rect.contains(x, y))
            .map(|(idx, _)| idx)
    }

    /// 返回某位置命中 `self.pair.top_bar_pills` 的下标。
    #[must_use]
    pub(crate) fn pair_pill_index_at(&self, x: f32, y: f32) -> Option<usize> {
        self.top_bar_pills
            .iter()
            .position(|(rect, _)| rect.contains(x, y))
    }

    /// 判断一条时间线事件是否通过当前轨道筛选器。
    #[must_use]
    pub(crate) fn matches_timeline_filter(&self, kind: &TimelineEventKind) -> bool {
        match self.timeline_filter {
            PairTimelineFilter::All => true,
            PairTimelineFilter::Thought => !matches!(
                kind,
                TimelineEventKind::CodeEdit { .. } | TimelineEventKind::SyncConflict { .. }
            ),
            PairTimelineFilter::Edit => matches!(
                kind,
                TimelineEventKind::CodeEdit { .. } | TimelineEventKind::SyncConflict { .. }
            ),
        }
    }

    /// 校验当前员工草稿，返回首个阻断错误（无错时返回 `None`）。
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
    /// 结对编程模块是否开启（默认开启，可通过配置 `pair.enabled = false` 关闭）。
    #[must_use]
    pub(crate) fn pair_enabled(&self) -> bool {
        self.config.module_pair != Some(false)
    }

    /// 当前主编辑岛是否由 Agent 结对页面（`发起结对` / `Agent 员工`）接管绘制。
    #[must_use]
    pub(crate) fn pair_shows_main_island(&self) -> bool {
        self.pair_enabled() && self.pair.main_page != PairMainPage::Editor
    }

    /// 结对编程模块开关变化后的清理与布局刷新：关闭时隐藏结对侧栏并关闭打开的结对对话框。
    pub(in crate::app) fn pair_module_changed(&mut self) {
        if !self.pair_enabled() {
            self.pair.modal = None;
            self.pair.main_page = PairMainPage::Editor;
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

    /// 侧栏视图切换钩子：进入 `SidebarView::Pair` 时准备花名册与遥测；离开时主编辑岛回到原生编辑器。
    pub(in crate::app) fn pair_on_sidebar_view_changed(&mut self, view: SidebarView) {
        if !self.pair_enabled() {
            return;
        }
        if view == SidebarView::Pair {
            self.pair_ensure_roster();
            if self.pair.codex_telemetry.is_none() && self.pair.agy_telemetry.is_none() {
                self.pair_refresh_telemetry();
            }
            if !self.pair.is_active() && self.pair.main_page == PairMainPage::Editor {
                self.pair.main_page = PairMainPage::Create;
                self.pair.main_scroll = 0.0;
                self.pair.active_field = PairFieldId::Requirement;
                self.set_focus(Focus::Pair);
            }
        } else {
            self.pair.main_page = PairMainPage::Editor;
            if self.focus == Focus::Pair && !self.pair.modal_open() {
                self.set_focus(Focus::Editor);
            }
        }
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
    pub(crate) fn pair_ensure_roster(&mut self) {
        if self.pair.roster_loaded {
            return;
        }
        self.pair.roster_loaded = true;
        self.pair.roster = match agents_root_dir() {
            Some(dir) => load_or_seed_roster(&dir),
            None => default_employees(),
        };
        if let Some(first) = self.pair.roster.first() {
            if self
                .pair
                .employee_by_id(&self.pair.form.selected_employee_a)
                .is_none()
            {
                self.pair.form.selected_employee_a = first.id.clone();
                self.pair.form.agent_a = first.harness;
            }
            if self.pair.employee_draft.editing_id.is_none()
                && self.pair.employee_draft.name.text().is_empty()
            {
                self.pair.employee_draft = EmployeeDraft::from_employee(first);
            }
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
        let proxy = self.link.proxy.clone();
        self.ensure_pair_runtime()
            .send(PairCommand::RefreshTelemetry { proxy });
        self.request_redraw();
    }

    /// 在主编辑岛打开某位员工的配置页。
    pub(in crate::app) fn pair_open_employee_page(&mut self, id: &str) {
        self.pair_ensure_roster();
        if let Some(emp) = self.pair.employee_by_id(id).cloned() {
            self.pair.employee_draft = EmployeeDraft::from_employee(&emp);
            self.pair.main_page = PairMainPage::Employee;
            self.pair.main_scroll = 0.0;
            self.pair.active_field = PairFieldId::EmployeeName;
            self.set_focus(Focus::Pair);
            self.request_redraw();
        }
    }

    /// 在主编辑岛打开「招募 Agent 员工」空白配置页。
    pub(in crate::app) fn pair_start_recruit(&mut self, assign_to_slot: Option<PairPeer>) {
        self.pair_ensure_roster();
        let next_color = self.pair.roster.len() % winc_config::BADGE_COLORS;
        self.pair.employee_draft = EmployeeDraft::new_recruit(assign_to_slot, next_color);
        self.pair.modal = None;
        self.pair.main_page = PairMainPage::Employee;
        self.pair.main_scroll = 0.0;
        self.pair.active_field = PairFieldId::EmployeeName;
        self.set_focus(Focus::Pair);
        self.request_redraw();
    }

    /// 保存当前 `employee_draft`（更新已有员工或招募新员工）并同步磁盘与花名册。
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
        let assign_slot = self.pair.employee_draft.assign_to_slot;
        let (model, effort) = normalize_model_and_effort(
            self.pair.employee_draft.harness,
            self.pair.employee_draft.model.clone(),
            self.pair.employee_draft.effort.clone(),
        );
        let emp = AgentEmployee {
            id: id.clone(),
            name,
            role_title: self.pair.employee_draft.role_title.clone(),
            badge_index: self.pair.employee_draft.badge_index % winc_config::BADGE_COLORS,
            harness: self.pair.employee_draft.harness,
            model,
            effort,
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
        // 同步草稿中已选中该员工的客户端预设。
        if self.pair.form.selected_employee_a == emp.id {
            self.pair.form.agent_a = emp.harness;
        }
        if self.pair.form.selected_employee_b == emp.id {
            self.pair.form.agent_b = emp.harness;
        }
        self.pair.employee_draft = EmployeeDraft::from_employee(&emp);

        if let Some(peer) = assign_slot {
            self.pair_select_employee(peer, &emp.id);
        }
        self.pair_close_employee_page();
        self.flash(t!("pair-notice-employee-saved", name = emp.display_name()));
        self.request_redraw();
    }

    /// 关闭主编辑岛「Agent」配置页：有活跃结对会话时返回实时代码编辑器，否则返回「发起结对」页。
    pub(in crate::app) fn pair_close_employee_page(&mut self) {
        if self.pair.is_active() {
            self.pair.main_page = PairMainPage::Editor;
            self.set_focus(Focus::Editor);
        } else {
            self.pair.main_page = PairMainPage::Create;
            self.pair.main_scroll = 0.0;
            self.pair.active_field = PairFieldId::Requirement;
            self.set_focus(Focus::Pair);
        }
    }

    /// 删除指定员工并清理草稿槽位引用（至少保留 1 名员工）。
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

        if let Some(first) = self.pair.roster.first().cloned() {
            if self.pair.form.selected_employee_a == id {
                self.pair.form.selected_employee_a = first.id.clone();
                self.pair.form.agent_a = first.harness;
            }
            if self.pair.form.selected_employee_b == id {
                let fallback = self
                    .pair
                    .roster
                    .iter()
                    .find(|e| e.id != self.pair.form.selected_employee_a)
                    .cloned()
                    .unwrap_or_else(|| first.clone());
                self.pair.form.selected_employee_b = fallback.id;
                self.pair.form.agent_b = fallback.harness;
            }
            self.pair.employee_draft = EmployeeDraft::from_employee(&first);
        }
        self.pair.modal = None;
        self.flash(t!("pair-notice-employee-removed", name = removed_name));
        self.request_redraw();
    }

    /// 在 Winc 主编辑区打开当前草稿员工的真实 `CO-SOUL.md` 标签页（保存时自动热重载）。
    pub(in crate::app) fn pair_open_current_employee_soul(&mut self) {
        self.pair_ensure_roster();
        let Some(root) = agents_root_dir() else {
            return;
        };
        let id = if let Some(existing_id) = self.pair.employee_draft.editing_id.clone() {
            existing_id
        } else {
            // 新招募尚未保存时先落盘以获得真实的 `<config_dir>/agents/<id>/CO-SOUL.md` 文件。
            if self.pair.validate_employee_draft().is_some() {
                let fallback_name = format!("Agent {}", self.pair.roster.len() + 1);
                self.pair.employee_draft.name.set_text(&fallback_name);
            }
            self.pair_save_employee_draft();
            let Some(saved_id) = self.pair.employee_draft.editing_id.clone() else {
                return;
            };
            saved_id
        };
        if let Some(emp) = self.pair.employee_by_id(&id).cloned() {
            let _ = save_employee(&root, &emp);
        }
        let path = employee_soul_path(&root, &id);
        self.pair.main_page = PairMainPage::Editor;
        self.open_path(&path);
        self.set_focus(Focus::Editor);
        self.request_redraw();
    }

    /// 为指定结对槽位（Agent A 或 B）选择一名花名册员工。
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
        self.pair.form.error = None;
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

    /// 触发后台列出当前仓库的开放 GitHub Issues（`gh issue list`）。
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

    /// 展开侧栏并切换到「Agent 结对」视图。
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
        if self.pair.is_active() {
            self.pair.main_page = PairMainPage::Editor;
            self.pair.active_field = PairFieldId::Composer;
        } else {
            self.pair.main_page = PairMainPage::Create;
            self.pair.main_scroll = 0.0;
            self.pair.active_field = PairFieldId::Requirement;
        }
        self.set_focus(Focus::Pair);
        self.request_redraw();
    }

    /// 打开主编辑岛「发起结对」页面（命令面板 `Action::CreatePair`）。
    pub(in crate::app) fn open_pair_create_modal(&mut self) {
        if !self.pair_enabled() {
            return;
        }
        self.pair_ensure_roster();
        if self.pair.codex_telemetry.is_none() && self.pair.agy_telemetry.is_none() {
            self.pair_refresh_telemetry();
        }
        self.set_sidebar(true);
        self.set_sidebar_view(SidebarView::Pair);
        self.pair.form.error = None;
        self.pair.modal = None;
        self.pair.main_page = PairMainPage::Create;
        self.pair.main_scroll = 0.0;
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
        self.pair.main_page = PairMainPage::Editor;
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

    /// 返回当前主仓库名称与基线分支/提交描述，供「发起结对」页面展示。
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
        if self.pair.roster.len() >= 2
            && self.pair.form.selected_employee_a == self.pair.form.selected_employee_b
        {
            self.pair.form.error = Some(t!("pair-err-same-employee").to_owned());
            self.request_redraw();
            return;
        }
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
            emp.soul_markdown = updated_soul.clone();
            if self.pair.employee_draft.editing_id.as_deref() == Some(emp_id.as_str()) {
                self.pair.employee_draft.soul_markdown = updated_soul;
            }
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
                PairUiMessage::TelemetryRefreshFailed => {
                    self.pair.telemetry_loading = false;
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
                            if self.pair.modal == Some(PairModal::IssuePicker) {
                                self.pair.modal = None;
                            }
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
                    self.pair.main_page = PairMainPage::Editor;
                    self.pair.form.error = None;
                    self.pair.follow.reset();
                    self.pair.timeline_scroll = 0.0;
                    self.pair.timeline_filter = PairTimelineFilter::All;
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
                    let draft_title = self.pair.draft_title();
                    let default_msg = if draft_title == t!("pair-draft-untitled") {
                        format!("feat: complete {branch}")
                    } else {
                        format!("feat: {draft_title}")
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
                    self.pair.main_page = PairMainPage::Editor;
                    self.pair.active_field = PairFieldId::Composer;
                    self.set_focus(Focus::Pair);
                }
                PairUiMessage::Delivered(delivered) => {
                    let repo_root = self
                        .pair
                        .original_repo_root
                        .take()
                        .unwrap_or(delivered.repo_root);
                    let short_sha: String = delivered.commit_oid.chars().take(7).collect();
                    let branch = delivered.target_branch;
                    self.pair.busy = None;
                    self.pair.modal = None;
                    self.pair.delivery_error = None;
                    self.pair.snapshot = None;
                    self.pair.follow.reset();
                    self.pair.main_page = PairMainPage::Editor;
                    self.switch_folder(&repo_root);
                    self.set_focus(Focus::Editor);
                    self.notify(
                        NoticeKind::Info,
                        t!("pair-notice-delivered", branch = branch, sha = short_sha),
                    );
                }
                PairUiMessage::Aborted { repo_root } => {
                    let target_root = self.pair.original_repo_root.take().unwrap_or(repo_root);
                    self.pair.busy = None;
                    self.pair.modal = None;
                    self.pair.delivery_error = None;
                    self.pair.snapshot = None;
                    self.pair.follow.reset();
                    self.pair.main_page = PairMainPage::Create;
                    self.switch_folder(&target_root);
                    self.notify(NoticeKind::Info, t!("pair-notice-aborted"));
                }
                PairUiMessage::Error { context, message } => {
                    self.pair.busy = None;
                    match context {
                        "start" => {
                            self.pair.form.error = Some(message);
                        }
                        "deliver" => {
                            self.pair.delivery_error = Some(message);
                        }
                        _ => {
                            self.notify(NoticeKind::Error, message);
                        }
                    }
                }
            }
        }
        self.request_redraw();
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
            doc.scroll_line = scroll_line;
            doc.scroll_x = scroll_x;
        }
    }

    /// 根据当前跟随伙伴的最新位置立即跳转编辑器视口。
    fn pair_apply_follow_jump(&mut self) {
        let Some(snap) = &self.pair.snapshot else {
            return;
        };
        let presences = snap.presences.clone();
        if let Some((rel, line)) = self.pair.follow.update_presence(&presences, Instant::now()) {
            self.pair_jump_to_rel(&rel, line);
        }
    }

    /// 打开 `dev-worktree/` 中的相对路径并滚动到目标 1-based 行号。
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
        self.pair.main_page = PairMainPage::Editor;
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

    /// 返回供结对界面绘制悬停态使用的鼠标坐标；指针移出窗口时返回无效坐标以立即清除悬停态。
    #[must_use]
    pub(crate) fn pair_mouse_position(&self) -> (f32, f32) {
        if self.pointer.cursor_inside {
            self.pointer.mouse
        } else {
            (-1.0, -1.0)
        }
    }

    /// 判断坐标是否位于结对主编辑岛区域（兼容真实渲染窗口与无渲染器单元测试布局）。
    #[must_use]
    fn pair_in_main_island(&self, x: f32, y: f32) -> bool {
        self.editor_card().contains(x, y)
            || self.layout.editor.contains(x, y)
            || self.layout.top_bar.contains(x, y)
    }

    /// 返回结对弹窗、主编辑岛配置页与结对侧栏区域的鼠标光标样式：
    /// 仅输入框显示 `CursorIcon::Text`，其余按钮、卡片空白与列表行均显示 `CursorIcon::Default`。
    #[must_use]
    pub(in crate::app) fn pair_cursor_icon(
        &self,
        x: f32,
        y: f32,
    ) -> Option<winit::window::CursorIcon> {
        use winit::window::CursorIcon;
        let hit_is_field = || {
            self.pair
                .pair_hit_index_at(x, y)
                .is_some_and(|i| matches!(self.pair.hits[i].1, PairHit::Field(_)))
        };

        if self.pair_modal_open() {
            return Some(if hit_is_field() {
                CursorIcon::Text
            } else {
                CursorIcon::Default
            });
        }
        if self.resize_edge_at(x, y).is_some()
            || self.layout.controls.contains(x, y)
            || self.layout.controls_left.contains(x, y)
            || self.layout.sidebar_button.contains(x, y)
        {
            return None;
        }
        if self.pair_shows_main_island() && self.pair_in_main_island(x, y) {
            return Some(if hit_is_field() {
                CursorIcon::Text
            } else {
                CursorIcon::Default
            });
        }
        if self.panels.sidebar.view == SidebarView::Pair && self.layout.tree.contains(x, y) {
            return Some(if hit_is_field() {
                CursorIcon::Text
            } else {
                CursorIcon::Default
            });
        }
        None
    }

    /// 鼠标在窗口内移动时同步结对控件悬停重绘与光标样式（消除 `Hover::None` 导致的悬停延迟）。
    pub(in crate::app) fn pair_on_mouse_move(&mut self, old_x: f32, old_y: f32, x: f32, y: f32) {
        if !self.pair_enabled() {
            return;
        }
        let relevant = self.pair_modal_open()
            || self.pair_shows_main_island()
            || self.panels.sidebar.view == SidebarView::Pair
            || !self.pair.top_bar_pills.is_empty();
        if !relevant {
            return;
        }
        let old_state = (
            self.pair.pair_hit_index_at(old_x, old_y),
            self.pair.pair_pill_index_at(old_x, old_y),
        );
        let new_state = (
            self.pair.pair_hit_index_at(x, y),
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
        if self.pair.pair_hit_index_at(x, y).is_some()
            || self.pair.pair_pill_index_at(x, y).is_some()
        {
            self.request_redraw();
        }
    }

    /// 处理顶栏伙伴胶囊、结对侧栏、结对主编辑岛与结对模态框的鼠标点击；命中并消费时返回 `true`。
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
                self.execute_pair_hit(hit, x, y);
            }
            return true;
        }

        // 2. 窗口控制按钮与侧栏开关按钮始终交由宿主处理。
        if self.layout.controls.contains(x, y)
            || self.layout.controls_left.contains(x, y)
            || self.layout.sidebar_button.contains(x, y)
        {
            return false;
        }

        // 3. 顶栏伙伴在场胶囊：点击切换 Follow Peer 模式。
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

        // 4. 主编辑岛结对页面（发起结对 / Agent）。
        if self.pair_shows_main_island() && self.pair_in_main_island(x, y) {
            if let Some(hit) = self
                .pair
                .hits
                .iter()
                .rev()
                .find(|(rect, _)| rect.contains(x, y))
                .map(|(_, h)| h.clone())
            {
                self.execute_pair_hit(hit, x, y);
                return true;
            }
            // 顶栏空白区域不消费，保留原生拖拽标题栏移动窗口能力。
            if self.layout.top_bar.contains(x, y) {
                return false;
            }
            return true;
        }

        // 5. 侧栏结对视图命中项（不拦截顶部侧栏视图切换分段）。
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
            self.execute_pair_hit(hit, x, y);
            return true;
        }

        false
    }

    /// 执行一条命中的 [`PairHit`] 动作。
    fn execute_pair_hit(&mut self, hit: PairHit, x: f32, y: f32) {
        match hit {
            PairHit::Field(id) => {
                self.pair.active_field = id;
                let field = self.pair.field_mut(id);
                if !field.view.stops.is_empty() {
                    let pos = field.view.position_at_point(x, y);
                    field.set_caret(pos, false);
                }
                self.set_focus(Focus::Pair);
            }
            PairHit::OpenMainPage(page) => {
                self.pair_ensure_roster();
                if page == PairMainPage::Employee
                    && self.pair.employee_draft.editing_id.is_none()
                    && let Some(first) = self.pair.roster.first().cloned()
                {
                    self.pair.employee_draft = EmployeeDraft::from_employee(&first);
                }
                self.pair.main_page = page;
                self.pair.main_scroll = 0.0;
                self.pair.modal = None;
                self.pair.active_field = match page {
                    PairMainPage::Create => PairFieldId::Requirement,
                    PairMainPage::Employee => PairFieldId::EmployeeName,
                    PairMainPage::Editor => PairFieldId::Composer,
                };
                if page != PairMainPage::Editor {
                    self.set_focus(Focus::Pair);
                }
            }
            PairHit::ReturnToLivePair => {
                self.pair.main_page = PairMainPage::Editor;
                self.pair.modal = None;
                self.set_focus(Focus::Editor);
            }
            PairHit::SelectEmployee(id) => {
                self.pair_open_employee_page(&id);
            }
            PairHit::StartRecruit(slot) => {
                self.pair_start_recruit(slot);
            }
            PairHit::OpenEmployeePicker(peer) => {
                self.pair_ensure_roster();
                self.pair.modal_scroll = 0.0;
                self.pair.modal = Some(PairModal::EmployeePicker(peer));
            }
            PairHit::AssignEmployee { peer, id } => {
                self.pair_select_employee(peer, &id);
                self.pair.modal = None;
            }
            PairHit::OpenFilePicker => {
                self.pair.form.file_filter.set_text("");
                self.pair.form.file_picker_tab = FilePickerTab::OpenTabs;
                self.pair_refresh_project_files();
                self.pair.modal_scroll = 0.0;
                self.pair.modal = Some(PairModal::FilePicker);
                self.pair.active_field = PairFieldId::FileFilter;
                self.set_focus(Focus::Pair);
            }
            PairHit::SetFilePickerTab(tab) => {
                self.pair.form.file_picker_tab = tab;
                self.pair.modal_scroll = 0.0;
                if tab == FilePickerTab::ProjectFiles && self.pair.project_files.is_empty() {
                    self.pair_refresh_project_files();
                }
            }
            PairHit::AttachFilePath(path) => {
                self.pair_attach_file(&path);
            }
            PairHit::BrowseLocalFile => {
                self.pair.modal = None;
                self.pick(Pick::PairAttachment);
            }
            PairHit::OpenIssuePicker => {
                self.pair.form.issue_error = None;
                self.pair.modal_scroll = 0.0;
                self.pair.modal = Some(PairModal::IssuePicker);
                self.pair.active_field = PairFieldId::IssueQuery;
                self.set_focus(Focus::Pair);
                if self.pair.form.issues_list.is_empty() && !self.pair.form.issues_loading {
                    self.pair_list_github_issues();
                }
            }
            PairHit::FetchIssueFromInput => {
                let query = self.pair.form.issue_query.text().trim().to_owned();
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
            PairHit::RemoveSource(kind) => match kind {
                SourceKind::Issue => {
                    self.pair.form.selected_issue = None;
                }
                SourceKind::File(idx) => {
                    if idx < self.pair.form.attached_files.len() {
                        self.pair.form.attached_files.remove(idx);
                    }
                }
            },
            PairHit::SubmitCreate => self.submit_pair_create(),
            PairHit::SetEmployeeBadge(idx) => {
                self.pair.employee_draft.badge_index = idx % winc_config::BADGE_COLORS;
            }
            PairHit::OpenClientPicker => {
                self.pair.modal_scroll = 0.0;
                self.pair.dropdown_anchor = self.pair.client_row_rect;
                self.pair.modal = Some(PairModal::ClientPicker);
            }
            PairHit::PickClient(harness) => {
                if harness != self.pair.employee_draft.harness {
                    self.pair.employee_draft.harness = harness;
                    let next_model = self.pair.default_model_for(harness);
                    let next_effort = self.pair.default_effort_for(harness, next_model.as_deref());
                    self.pair.employee_draft.model = next_model;
                    self.pair.employee_draft.effort = next_effort;
                }
                self.pair.modal = None;
            }
            PairHit::OpenModelPicker => {
                self.pair.modal_scroll = 0.0;
                self.pair.dropdown_anchor = self.pair.model_row_rect;
                self.pair.modal = Some(PairModal::ModelPicker);
            }
            PairHit::PickModel(model) => {
                self.pair.employee_draft.model = model;
                self.pair.align_draft_effort_to_model();
                self.pair.modal = None;
            }
            PairHit::OpenEffortPicker => {
                self.pair.modal_scroll = 0.0;
                self.pair.dropdown_anchor = self.pair.effort_row_rect;
                self.pair.modal = Some(PairModal::EffortPicker);
            }
            PairHit::PickEffort(effort) => {
                self.pair.employee_draft.effort = effort;
                self.pair.modal = None;
            }
            PairHit::RefreshTelemetry => self.pair_refresh_telemetry(),
            PairHit::OpenEmployeeSoul => self.pair_open_current_employee_soul(),
            PairHit::SaveEmployee => self.pair_save_employee_draft(),
            PairHit::CancelEmployee => {
                if let Some(id) = self.pair.employee_draft.editing_id.clone()
                    && let Some(orig) = self.pair.employee_by_id(&id).cloned()
                {
                    self.pair.employee_draft = EmployeeDraft::from_employee(&orig);
                }
                self.pair_close_employee_page();
            }
            PairHit::AskRemoveEmployee => {
                if let Some(id) = self.pair.employee_draft.editing_id.clone() {
                    let name = self
                        .pair
                        .employee_by_id(&id)
                        .map(|e| e.display_name().to_owned())
                        .unwrap_or_else(|| id.clone());
                    self.pair.modal = Some(PairModal::ConfirmRemoveEmployee { id, name });
                }
            }
            PairHit::ConfirmRemoveEmployee => {
                if let Some(PairModal::ConfirmRemoveEmployee { id, .. }) = self.pair.modal.clone() {
                    self.pair_delete_employee(&id);
                }
            }
            PairHit::ToggleTimelineFilter(filter) => {
                self.pair.timeline_filter = if self.pair.timeline_filter == filter {
                    PairTimelineFilter::All
                } else {
                    filter
                };
                self.pair.timeline_scroll = 0.0;
            }
            PairHit::CloseModal | PairHit::ModalScrim => {
                if self.pair.busy.is_none() {
                    self.pair.modal = None;
                    if self.pair.main_page == PairMainPage::Editor {
                        self.set_focus(Focus::Editor);
                    }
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

    /// 处理结对模态框、主岛页面和 `Focus::Pair` 下的特殊按键（`Escape` / `Enter` / `Tab` / `Ctrl+S`）；消费时返回 `true`。
    pub(in crate::app) fn pair_handle_key(&mut self, event: &KeyEvent) -> bool {
        if event.state != ElementState::Pressed {
            return false;
        }
        let modal = self.pair.modal.clone();
        if modal.is_none() && self.focus != Focus::Pair && !self.pair_shows_main_island() {
            return false;
        }

        let ctrl = self.pointer.modifiers.control_key() || self.pointer.modifiers.super_key();

        // Ctrl+S 在员工详情页直接保存员工配置。
        if ctrl
            && modal.is_none()
            && self.pair.main_page == PairMainPage::Employee
            && matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("s"))
        {
            self.pair_save_employee_draft();
            return true;
        }

        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                if modal.is_some() {
                    if self.pair.busy.is_none() {
                        self.pair.modal = None;
                        if self.pair.main_page == PairMainPage::Editor {
                            self.set_focus(Focus::Editor);
                        }
                        self.request_redraw();
                    }
                    return true;
                }
                if self.pair.main_page == PairMainPage::Employee {
                    self.execute_pair_hit(PairHit::CancelEmployee, 0.0, 0.0);
                    return true;
                }
                if self.focus == Focus::Pair {
                    self.set_focus(Focus::Editor);
                    self.request_redraw();
                    return true;
                }
                false
            }
            Key::Named(NamedKey::Tab) if self.focus == Focus::Pair => {
                let next = match (self.pair.main_page, self.pair.active_field) {
                    (PairMainPage::Create, PairFieldId::Requirement) => PairFieldId::TargetBranch,
                    (PairMainPage::Create, PairFieldId::TargetBranch) => PairFieldId::VerifyCommand,
                    (PairMainPage::Create, _) => PairFieldId::Requirement,
                    _ => self.pair.active_field,
                };
                self.pair.active_field = next;
                self.set_focus(Focus::Pair);
                self.request_redraw();
                true
            }
            Key::Named(NamedKey::Enter) => match self.pair.active_field {
                PairFieldId::Composer if modal.is_none() => {
                    self.pair_dispatch_composer();
                    true
                }
                PairFieldId::Requirement if modal.is_none() => {
                    if ctrl {
                        self.submit_pair_create();
                    } else {
                        self.pair.form.requirement.insert_newline();
                        self.request_redraw();
                    }
                    true
                }
                PairFieldId::TargetBranch | PairFieldId::VerifyCommand if modal.is_none() => {
                    self.submit_pair_create();
                    true
                }
                PairFieldId::EmployeeName if modal.is_none() => {
                    self.pair_save_employee_draft();
                    true
                }
                PairFieldId::IssueQuery if modal == Some(PairModal::IssuePicker) => {
                    let query = self.pair.form.issue_query.text().trim().to_owned();
                    if !query.is_empty() {
                        self.pair_fetch_github_issue(&query);
                    }
                    true
                }
                PairFieldId::CommitMessage if modal == Some(PairModal::Delivery) => {
                    self.execute_pair_hit(PairHit::DeliveryCommit, 0.0, 0.0);
                    true
                }
                _ => modal.is_some(),
            },
            _ => false,
        }
    }

    /// 处理结对侧栏、主编辑岛和模态框中的滚轮事件；消费时返回 `true`。
    pub(in crate::app) fn pair_handle_wheel(&mut self, x: f32, y: f32, dy: f32) -> bool {
        if let Some(modal) = &self.pair.modal {
            match modal {
                PairModal::Delivery => {
                    if self.pair.delivery_test_viewport.contains(x, y) {
                        let max = (self.pair.delivery_test_content_h
                            - self.pair.delivery_test_viewport.h)
                            .max(0.0);
                        self.pair.delivery_test_scroll =
                            (self.pair.delivery_test_scroll + dy).clamp(0.0, max);
                        self.request_redraw();
                        return true;
                    }
                    if self.pair.delivery_diff_viewport.contains(x, y) {
                        let max = (self.pair.delivery_diff_content_h
                            - self.pair.delivery_diff_viewport.h)
                            .max(0.0);
                        self.pair.delivery_diff_scroll =
                            (self.pair.delivery_diff_scroll + dy).clamp(0.0, max);
                        self.request_redraw();
                        return true;
                    }
                    return true;
                }
                _ => {
                    if self.pair.modal_viewport.contains(x, y) {
                        let max = (self.pair.modal_content_h - self.pair.modal_viewport.h).max(0.0);
                        self.pair.modal_scroll = (self.pair.modal_scroll + dy).clamp(0.0, max);
                        self.request_redraw();
                    }
                    return true;
                }
            }
        }

        if self.pair_shows_main_island() && self.pair.main_viewport.contains(x, y) {
            // 若指针在多行需求输入框内且文本超出可视高度，先滚动多行框内部。
            if self.pair.main_page == PairMainPage::Create
                && self.pair.requirement_rect.contains(x, y)
                && self.pair.form.requirement.line_count() > 4
            {
                self.pair.form.requirement.scroll_vertical(dy);
                self.request_redraw();
                return true;
            }
            let max = (self.pair.main_content_h - self.pair.main_viewport.h).max(0.0);
            self.pair.main_scroll = (self.pair.main_scroll + dy).clamp(0.0, max);
            self.request_redraw();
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
