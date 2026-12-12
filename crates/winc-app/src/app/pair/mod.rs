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
pub(crate) mod runtime;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::time::Instant;

use cpui_render::Rect;
use winc_core::Lines;
use winc_editor::Changes;
use winc_i18n::t;
use wincco_pair::{JumpLocation, PairPeer, PeerPresence, SelectionContext, TargetPeer};
use winit::event::{ElementState, KeyEvent, MouseButton};
use winit::keyboard::{Key, NamedKey};

pub(crate) use adapter::AgentPreset;
pub(crate) use follow::FollowController;
pub(crate) use runtime::{PairCommand, PairRuntimeHandle, PairSnapshot, PairUiMessage};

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

/// 第一阶段「创建结对」表单状态。
pub(crate) struct PairCreateForm {
    /// 开发需求输入框。
    pub(crate) requirement: TextField,
    /// 目标本地分支名输入框。
    pub(crate) target_branch: TextField,
    /// 可选验证命令输入框。
    pub(crate) verify_command: TextField,
    /// Agent A 预设（默认 `Codex`）。
    pub(crate) agent_a: AgentPreset,
    /// Agent B 预设（默认 `Agy`）。
    pub(crate) agent_b: AgentPreset,
    /// 表单校验或启动错误提示。
    pub(crate) error: Option<String>,
}

impl Default for PairCreateForm {
    fn default() -> Self {
        let mut target_branch = TextField::default();
        target_branch.set_text("feature/pair-task");
        Self {
            requirement: TextField::default(),
            target_branch,
            verify_command: TextField::default(),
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
            PairFieldId::Requirement => &mut self.form.requirement,
            PairFieldId::TargetBranch => &mut self.form.target_branch,
            PairFieldId::VerifyCommand => &mut self.form.verify_command,
            PairFieldId::Composer => &mut self.composer,
            PairFieldId::CommitMessage => &mut self.commit_message,
        }
    }

    /// 返回指定伙伴的展示名称（例如 `"A · Codex"`）。
    #[must_use]
    pub(crate) fn peer_pill_label(&self, peer: PairPeer) -> String {
        if let Some(snap) = &self.snapshot {
            let preset = match peer {
                PairPeer::AgentA => snap.agent_a_preset,
                PairPeer::AgentB => snap.agent_b_preset,
            };
            preset.peer_badge_label(peer)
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

    /// 展开侧栏并切换到「结对」视图。
    pub(in crate::app) fn show_pair(&mut self) {
        if !self.pair_enabled() {
            return;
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
        let requirement = self.pair.form.requirement.text().trim().to_owned();
        if requirement.is_empty() {
            self.pair.form.error = Some(t!("pair-err-empty-requirement").to_owned());
            self.pair.active_field = PairFieldId::Requirement;
            self.set_focus(Focus::Pair);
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
        let agent_a = self.pair.form.agent_a;
        let agent_b = self.pair.form.agent_b;

        self.pair.form.error = None;
        self.pair.busy = Some(PairBusy::Starting);
        self.pair.original_repo_root = Some(repo_root.clone());

        self.ensure_pair_runtime().send(PairCommand::Start {
            repo_root,
            target_branch,
            requirement,
            agent_a,
            agent_b,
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

    /// 用户在编辑器中保存了某个文件时调用：若文件位于 `dev-worktree/`，立即通知 CRDT 引擎同步。
    pub(in crate::app) fn pair_file_saved(&mut self, path: Option<&Path>) {
        let Some(path) = path else {
            return;
        };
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
                PairFieldId::Requirement
                | PairFieldId::TargetBranch
                | PairFieldId::VerifyCommand => {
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
