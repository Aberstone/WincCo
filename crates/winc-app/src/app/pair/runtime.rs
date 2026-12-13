//! 结对编程后台运行线程：隔离沙盒构建、智能体子进程启动、CRDT 实时同步、验证命令与分支交付。
//!
//! 所有阻塞磁盘或子进程的操作均在本线程中完成，界面线程只通过无锁/非阻塞 `mpsc` 通道收发
//! 轻量命令与状态快照，并由 [`EventLoopProxy`] 发送 [`UserEvent::Pair`] 唤醒重绘，保证编辑器
//! 始终维持 60–120fps 响应。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use super::adapter::{AgentPreset, AgentSessionPairAdapter};
use super::roster::{
    AgentEmployee, CO_SOUL_FILE_NAME, build_employee_system_prompt, inject_workspace_files,
};
use super::sources::{
    GitHubIssueDetail, GitHubIssueSummary, fetch_github_issue, list_github_issues,
};
use crate::app::UserEvent;
use crate::winc::WindowProxy;
use wincco_agent::{HarnessTelemetry, query_all_telemetry};
use wincco_pair::{
    DeliveredBranch, DeliveryPreview, DualTrackState, PairSandbox, PairSession, PairSessionConfig,
    PairSessionState, PeerPresence, ReplicaSite, SelectionContext, SyncOutcome, TargetPeer,
    TimelineEntry,
};

/// 活跃会话期间后台轮询文件监视器与事件流的周期（毫秒）。
const ACTIVE_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// 订阅与用量后台刷新外层兜底超时，避免底层探针异常阻塞导致刷新按钮永久停留在加载态。
const TELEMETRY_REFRESH_TIMEOUT: Duration = Duration::from_secs(12);

/// 界面线程下发给结对后台线程的指令。
pub(crate) enum PairCommand {
    /// 后台刷新本机 Codex 与 Antigravity 的实时订阅、配额与模型遥测。
    RefreshTelemetry { proxy: Option<WindowProxy> },
    /// 后台列出当前 GitHub 仓库的开放 Issue 列表。
    ListGitHubIssues { repo_root: PathBuf },
    /// 后台拉取指定 GitHub Issue 的完整正文与评论。
    FetchGitHubIssue {
        repo_root: PathBuf,
        reference: String,
    },
    /// 创建三目录沙盒、注入两位员工的 `CO-SOUL.md` 与任务书，启动双智能体并开启结对会话。
    Start {
        repo_root: PathBuf,
        target_branch: String,
        requirement: String,
        employee_a: Box<AgentEmployee>,
        employee_b: Box<AgentEmployee>,
        verify_command: Option<String>,
    },
    /// 用户在 Winc 编辑器中保存了 `dev-worktree/` 下的文件，立即触发 `ReplicaSite::Dev` 同步。
    NotifyDevSaved(PathBuf),
    /// 转发普通用户补充提示词。
    SendPrompt {
        instruction: String,
        target: TargetPeer,
    },
    /// 转发编辑器选区代码补充指令。
    SendSelection {
        selection: SelectionContext,
        instruction: String,
        target: TargetPeer,
    },
    /// 外部事件唤醒，立即轮询一次会话与文件监视器。
    WakePoll,
    /// 请求结束结对开发：暂停回合、三向收敛、运行验证命令并生成交付预览。
    RequestFinish { test_command: Option<String> },
    /// 从交付预览恢复继续开发。
    ResumeDevelopment { extra_prompt: Option<String> },
    /// 创建单提交本地分支并清理沙盒。
    DeliverBranch { commit_message: String },
    /// 中止当前结对会话并清理沙盒。
    Abort,
    /// 窗口退出时优雅终止后台线程。
    Shutdown,
}

/// 供界面线程渲染的轻量结对会话快照。
#[derive(Debug, Clone)]
pub(crate) struct PairSnapshot {
    /// 唯一的开发工作树目录 `dev-worktree/`。
    pub(crate) dev_worktree: PathBuf,
    /// 基线提交哈希。
    pub(crate) base_oid: String,
    /// 目标本地分支名。
    pub(crate) target_branch: String,
    /// 两位伙伴的员工档案展示元数据。
    pub(crate) agent_a_name: String,
    #[allow(dead_code, reason = "供即将接入的新版 Agent 结对视图展示员工角色定位")]
    pub(crate) agent_a_role: String,
    pub(crate) agent_a_badge: usize,
    pub(crate) agent_a_preset: AgentPreset,
    #[allow(dead_code, reason = "供即将接入的新版 Agent 结对视图展示员工固定模型")]
    pub(crate) agent_a_model: Option<String>,
    pub(crate) agent_b_name: String,
    #[allow(dead_code, reason = "供即将接入的新版 Agent 结对视图展示员工角色定位")]
    pub(crate) agent_b_role: String,
    pub(crate) agent_b_badge: usize,
    pub(crate) agent_b_preset: AgentPreset,
    #[allow(dead_code, reason = "供即将接入的新版 Agent 结对视图展示员工固定模型")]
    pub(crate) agent_b_model: Option<String>,
    /// 当前会话生命周期状态。
    pub(crate) state: PairSessionState,
    /// 双轨实时状态（思考主导 + 实际编辑）。
    pub(crate) dual_track: DualTrackState,
    /// 两位伙伴在 `dev-worktree/` 坐标系中的实时协同在场状态。
    pub(crate) presences: [PeerPresence; 2],
    /// 按时间顺序排列的统一时间线。
    pub(crate) timeline: Vec<TimelineEntry>,
    /// 最近一次生成的交付验证预览。
    pub(crate) preview: Option<DeliveryPreview>,
}

/// 后台线程发回界面线程的通知消息。
pub(crate) enum PairUiMessage {
    /// 本机 Codex 与 Antigravity 实时订阅/配额/模型遥测结果已就绪。
    TelemetryReady {
        codex: Box<HarnessTelemetry>,
        agy: Box<HarnessTelemetry>,
    },
    /// 后台遥测刷新超过兜底时限或探测线程异常，用于恢复刷新按钮状态。
    TelemetryRefreshFailed,
    /// 当前仓库开放 GitHub Issue 列表已拉取。
    GitHubIssuesListed(Result<Vec<GitHubIssueSummary>, String>),
    /// 单个 GitHub Issue 详情已拉取。
    GitHubIssueFetched(Result<GitHubIssueDetail, String>),
    /// 结对会话已成功启动，附带初始快照。
    Started(Box<PairSnapshot>),
    /// 会话状态、时间线、双轨或在场状态更新，附带新同步写入 `dev-worktree/` 的绝对路径列表。
    Updated {
        snapshot: Box<PairSnapshot>,
        dev_paths_changed: Vec<PathBuf>,
        new_conflicts: Vec<PathBuf>,
    },
    /// 收尾验证完成，交付预览已就绪。
    FinishReady {
        snapshot: Box<PairSnapshot>,
        preview: Box<DeliveryPreview>,
    },
    /// 已恢复继续结对开发。
    Resumed(Box<PairSnapshot>),
    /// 本地单提交分支交付完成，沙盒已清理。
    Delivered(Box<DeliveredBranch>),
    /// 会话已中止，返回需要切回的主仓库路径。
    Aborted { repo_root: PathBuf },
    /// 任意阶段的操作失败说明（附带操作上下文）。
    Error {
        context: &'static str,
        message: String,
    },
}

/// 界面线程持有的结对后台运行时句柄。
pub(crate) struct PairRuntimeHandle {
    tx: Sender<PairCommand>,
    rx: Receiver<PairUiMessage>,
}

impl PairRuntimeHandle {
    /// 启动结对后台线程并返回通信句柄。
    pub(crate) fn spawn(proxy: Option<WindowProxy>) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (ui_tx, ui_rx) = mpsc::channel();
        let wake_tx = cmd_tx.clone();
        let _ = thread::Builder::new()
            .name("wincco-pair".to_owned())
            .spawn(move || run_worker(cmd_rx, wake_tx, ui_tx, proxy));
        Self {
            tx: cmd_tx,
            rx: ui_rx,
        }
    }

    /// 向后台线程发送一条非阻塞指令。
    pub(crate) fn send(&self, cmd: PairCommand) {
        let _ = self.tx.send(cmd);
    }

    /// 非阻塞排空所有来自后台线程的消息。
    pub(crate) fn drain(&self) -> Vec<PairUiMessage> {
        let mut out = Vec::new();
        while let Ok(msg) = self.rx.try_recv() {
            out.push(msg);
        }
        out
    }
}

impl Drop for PairRuntimeHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(PairCommand::Shutdown);
    }
}

/// 后台运行中的活动会话包装。
struct RunningPair {
    session: PairSession,
    employee_a: AgentEmployee,
    employee_b: AgentEmployee,
    /// 本场会话中 Agent B 实际使用的徽章色下标（两人撞色时临时错开 `(a + 3) % BADGE_COLORS`，不修改档案）。
    effective_badge_b: usize,
    last_timeline_len: usize,
    last_presences: [PeerPresence; 2],
    last_dual_track: DualTrackState,
    last_conflict_len: usize,
}

impl RunningPair {
    fn snapshot(&self) -> PairSnapshot {
        let [pa, pb] = self.session.all_peer_presences();
        PairSnapshot {
            dev_worktree: self.session.sandbox().dev_worktree().to_path_buf(),
            base_oid: self.session.sandbox().base_oid().to_owned(),
            target_branch: self.session.sandbox().target_branch().to_owned(),
            agent_a_name: self.employee_a.display_name().to_owned(),
            agent_a_role: self.employee_a.role_title.clone(),
            agent_a_badge: self.employee_a.badge_index % winc_config::BADGE_COLORS,
            agent_a_preset: self.employee_a.harness,
            agent_a_model: self.employee_a.model.clone(),
            agent_b_name: self.employee_b.display_name().to_owned(),
            agent_b_role: self.employee_b.role_title.clone(),
            agent_b_badge: self.effective_badge_b,
            agent_b_preset: self.employee_b.harness,
            agent_b_model: self.employee_b.model.clone(),
            state: self.session.state(),
            dual_track: self.session.dual_track().clone(),
            presences: [pa.clone(), pb.clone()],
            timeline: self.session.timeline().to_vec(),
            preview: self.session.delivery_preview().cloned(),
        }
    }

    /// 记录当前状态摘要，返回是否有可见变化需要通知界面线程。
    fn take_changed(&mut self) -> bool {
        let [pa, pb] = self.session.all_peer_presences();
        let presences = [pa.clone(), pb.clone()];
        let dual_track = self.session.dual_track().clone();
        let timeline_len = self.session.timeline().len();
        let conflict_len = self.session.conflicts().len();
        let changed = timeline_len != self.last_timeline_len
            || conflict_len != self.last_conflict_len
            || presences != self.last_presences
            || dual_track != self.last_dual_track;
        if changed {
            self.last_timeline_len = timeline_len;
            self.last_presences = presences;
            self.last_dual_track = dual_track;
            self.last_conflict_len = conflict_len;
        }
        changed
    }
}

/// 发送一条 UI 消息并唤醒事件循环。
fn emit_ui(ui_tx: &Sender<PairUiMessage>, proxy: &Option<WindowProxy>, msg: PairUiMessage) {
    if ui_tx.send(msg).is_ok()
        && let Some(proxy) = proxy
    {
        let _ = proxy.send_event(UserEvent::Pair);
    }
}

/// 后台工作线程主循环。
fn run_worker(
    cmd_rx: Receiver<PairCommand>,
    wake_tx: Sender<PairCommand>,
    ui_tx: Sender<PairUiMessage>,
    mut proxy: Option<WindowProxy>,
) {
    let mut running: Option<RunningPair> = None;

    loop {
        let cmd = if running.is_some() {
            match cmd_rx.recv_timeout(ACTIVE_POLL_INTERVAL) {
                Ok(cmd) => Some(cmd),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match cmd_rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break,
            }
        };

        if let Some(cmd) = cmd {
            match cmd {
                PairCommand::Shutdown => {
                    if let Some(active) = running.take() {
                        let _ = active.session.cancel();
                    }
                    break;
                }
                PairCommand::RefreshTelemetry { proxy: fresh_proxy } => {
                    if proxy.is_none() && fresh_proxy.is_some() {
                        proxy = fresh_proxy.clone();
                    }
                    let ui_tx = ui_tx.clone();
                    let wake_proxy = fresh_proxy.or_else(|| proxy.clone());
                    let _ = thread::Builder::new()
                        .name("wincco-telemetry-guard".to_owned())
                        .spawn(move || {
                            let (done_tx, done_rx) = mpsc::sync_channel(1);
                            let spawned = thread::Builder::new()
                                .name("wincco-telemetry".to_owned())
                                .spawn(move || {
                                    let result = query_all_telemetry(&[]);
                                    let _ = done_tx.send(result);
                                });
                            if spawned.is_err() {
                                emit_ui(&ui_tx, &wake_proxy, PairUiMessage::TelemetryRefreshFailed);
                                return;
                            }
                            match done_rx.recv_timeout(TELEMETRY_REFRESH_TIMEOUT) {
                                Ok((codex, agy)) => emit_ui(
                                    &ui_tx,
                                    &wake_proxy,
                                    PairUiMessage::TelemetryReady {
                                        codex: Box::new(codex),
                                        agy: Box::new(agy),
                                    },
                                ),
                                Err(_) => emit_ui(
                                    &ui_tx,
                                    &wake_proxy,
                                    PairUiMessage::TelemetryRefreshFailed,
                                ),
                            }
                        });
                }
                PairCommand::ListGitHubIssues { repo_root } => {
                    let ui_tx = ui_tx.clone();
                    let proxy = proxy.clone();
                    let _ = thread::Builder::new()
                        .name("wincco-gh-list".to_owned())
                        .spawn(move || {
                            let res = list_github_issues(&repo_root);
                            emit_ui(&ui_tx, &proxy, PairUiMessage::GitHubIssuesListed(res));
                        });
                }
                PairCommand::FetchGitHubIssue {
                    repo_root,
                    reference,
                } => {
                    let ui_tx = ui_tx.clone();
                    let proxy = proxy.clone();
                    let _ = thread::Builder::new()
                        .name("wincco-gh-view".to_owned())
                        .spawn(move || {
                            let res = fetch_github_issue(&repo_root, &reference);
                            emit_ui(&ui_tx, &proxy, PairUiMessage::GitHubIssueFetched(res));
                        });
                }
                PairCommand::Start {
                    repo_root,
                    target_branch,
                    requirement,
                    employee_a,
                    employee_b,
                    verify_command,
                } => {
                    if let Some(old) = running.take() {
                        let _ = old.session.cancel();
                    }
                    match start_pair_session(
                        &repo_root,
                        &target_branch,
                        requirement,
                        *employee_a,
                        *employee_b,
                        verify_command,
                        &wake_tx,
                        &proxy,
                    ) {
                        Ok(mut active) => {
                            let snap = active.snapshot();
                            active.take_changed();
                            running = Some(active);
                            emit_ui(&ui_tx, &proxy, PairUiMessage::Started(Box::new(snap)));
                        }
                        Err(err) => {
                            emit_ui(
                                &ui_tx,
                                &proxy,
                                PairUiMessage::Error {
                                    context: "start",
                                    message: err.to_string(),
                                },
                            );
                        }
                    }
                }
                PairCommand::NotifyDevSaved(abs_path) => {
                    if let Some(active) = running.as_mut() {
                        sync_dev_saved(active, &abs_path, &ui_tx, &proxy);
                    }
                }
                PairCommand::SendPrompt {
                    instruction,
                    target,
                } => {
                    if let Some(active) = running.as_mut() {
                        match active.session.send_user_prompt(&instruction, target) {
                            Ok(()) => {
                                active.take_changed();
                                emit_ui(
                                    &ui_tx,
                                    &proxy,
                                    PairUiMessage::Updated {
                                        snapshot: Box::new(active.snapshot()),
                                        dev_paths_changed: Vec::new(),
                                        new_conflicts: Vec::new(),
                                    },
                                );
                            }
                            Err(err) => emit_ui(
                                &ui_tx,
                                &proxy,
                                PairUiMessage::Error {
                                    context: "prompt",
                                    message: err.to_string(),
                                },
                            ),
                        }
                    }
                }
                PairCommand::SendSelection {
                    selection,
                    instruction,
                    target,
                } => {
                    if let Some(active) = running.as_mut() {
                        match active.session.send_selection_supplement(
                            selection,
                            &instruction,
                            target,
                        ) {
                            Ok(()) => {
                                active.take_changed();
                                emit_ui(
                                    &ui_tx,
                                    &proxy,
                                    PairUiMessage::Updated {
                                        snapshot: Box::new(active.snapshot()),
                                        dev_paths_changed: Vec::new(),
                                        new_conflicts: Vec::new(),
                                    },
                                );
                            }
                            Err(err) => emit_ui(
                                &ui_tx,
                                &proxy,
                                PairUiMessage::Error {
                                    context: "selection",
                                    message: err.to_string(),
                                },
                            ),
                        }
                    }
                }
                PairCommand::WakePoll => {}
                PairCommand::RequestFinish { test_command } => {
                    if let Some(active) = running.as_mut() {
                        match active.session.request_finish(test_command.as_deref()) {
                            Ok(preview) => {
                                active.take_changed();
                                let snap = active.snapshot();
                                emit_ui(
                                    &ui_tx,
                                    &proxy,
                                    PairUiMessage::FinishReady {
                                        snapshot: Box::new(snap),
                                        preview: Box::new(preview),
                                    },
                                );
                            }
                            Err(err) => {
                                active.take_changed();
                                emit_ui(
                                    &ui_tx,
                                    &proxy,
                                    PairUiMessage::Error {
                                        context: "finish",
                                        message: err.to_string(),
                                    },
                                );
                            }
                        }
                    }
                }
                PairCommand::ResumeDevelopment { extra_prompt } => {
                    if let Some(active) = running.as_mut() {
                        match active.session.resume_development(extra_prompt.as_deref()) {
                            Ok(()) => {
                                active.take_changed();
                                emit_ui(
                                    &ui_tx,
                                    &proxy,
                                    PairUiMessage::Resumed(Box::new(active.snapshot())),
                                );
                            }
                            Err(err) => emit_ui(
                                &ui_tx,
                                &proxy,
                                PairUiMessage::Error {
                                    context: "resume",
                                    message: err.to_string(),
                                },
                            ),
                        }
                    }
                }
                PairCommand::DeliverBranch { commit_message } => {
                    let outcome = running
                        .as_mut()
                        .map(|active| active.session.try_deliver_branch(&commit_message));
                    if let Some(result) = outcome {
                        match result {
                            Ok(delivered) => {
                                let _ = running.take();
                                emit_ui(
                                    &ui_tx,
                                    &proxy,
                                    PairUiMessage::Delivered(Box::new(delivered)),
                                );
                            }
                            Err(err) => {
                                emit_ui(
                                    &ui_tx,
                                    &proxy,
                                    PairUiMessage::Error {
                                        context: "deliver",
                                        message: err.to_string(),
                                    },
                                );
                            }
                        }
                    }
                }
                PairCommand::Abort => {
                    if let Some(active) = running.take() {
                        let repo_root = active.session.sandbox().repo_root().to_path_buf();
                        let _ = active.session.cancel();
                        emit_ui(&ui_tx, &proxy, PairUiMessage::Aborted { repo_root });
                    }
                }
            }
        }

        if let Some(active) = running.as_mut()
            && active.session.state() == PairSessionState::Active
        {
            poll_active_session(active, &ui_tx, &proxy);
        }
    }
}

/// 创建沙盒、物理注入两位员工的 `CO-SOUL.md` 与任务书、启动双智能体并开启三向实时监视。
#[allow(
    clippy::too_many_arguments,
    clippy::disallowed_methods,
    reason = "结对沙盒目录位于本机临时/工作区外侧，需在启动子进程前检查基线 CO-SOUL.md 并写入隔离设定"
)]
fn start_pair_session(
    repo_root: &Path,
    target_branch: &str,
    requirement: String,
    employee_a: AgentEmployee,
    employee_b: AgentEmployee,
    verify_command: Option<String>,
    wake_tx: &Sender<PairCommand>,
    proxy: &Option<WindowProxy>,
) -> Result<RunningPair, wincco_pair::PairError> {
    let sandbox = PairSandbox::create(repo_root, None, target_branch, None)?;
    let repo_has_root_co_soul = sandbox.dev_worktree().join(CO_SOUL_FILE_NAME).exists();

    if let Err(err) = inject_workspace_files(
        sandbox.agent_a_dir(),
        &employee_a,
        &requirement,
        repo_has_root_co_soul,
    )
    .and_then(|()| {
        inject_workspace_files(
            sandbox.agent_b_dir(),
            &employee_b,
            &requirement,
            repo_has_root_co_soul,
        )
    }) {
        let _ = sandbox.cleanup();
        return Err(wincco_pair::PairError::Io {
            context: "注入 CO-SOUL.md 失败".to_owned(),
            source: err,
        });
    }

    let make_wake = |wake_tx: Sender<PairCommand>, proxy: Option<WindowProxy>| {
        Arc::new(move || {
            let _ = wake_tx.send(PairCommand::WakePoll);
            if let Some(ref proxy) = proxy {
                let _ = proxy.send_event(UserEvent::Pair);
            }
        })
    };

    let make_file_cb = |wake_tx: Sender<PairCommand>| {
        Arc::new(move |_path: &Path| {
            let _ = wake_tx.send(PairCommand::WakePoll);
        })
    };

    let prompt_a = build_employee_system_prompt(&employee_a, repo_has_root_co_soul);
    let prompt_b = build_employee_system_prompt(&employee_b, repo_has_root_co_soul);

    let agent_a = match AgentSessionPairAdapter::spawn(
        &employee_a,
        sandbox.agent_a_dir().to_path_buf(),
        Some(prompt_a),
        Some(make_wake(wake_tx.clone(), proxy.clone())),
        Some(make_file_cb(wake_tx.clone())),
    ) {
        Ok(agent) => agent,
        Err(err) => {
            let _ = sandbox.cleanup();
            return Err(err);
        }
    };

    let agent_b = match AgentSessionPairAdapter::spawn(
        &employee_b,
        sandbox.agent_b_dir().to_path_buf(),
        Some(prompt_b),
        Some(make_wake(wake_tx.clone(), proxy.clone())),
        Some(make_file_cb(wake_tx.clone())),
    ) {
        Ok(agent) => agent,
        Err(err) => {
            drop(agent_a);
            let _ = sandbox.cleanup();
            return Err(err);
        }
    };

    let mut config = PairSessionConfig::new(requirement);
    config.agent_a_label = employee_a.full_label();
    config.agent_b_label = employee_b.full_label();
    config.test_command = verify_command.filter(|cmd| !cmd.trim().is_empty());

    let mut session = PairSession::start(sandbox, Box::new(agent_a), Box::new(agent_b), config)?;
    let _ = session.sync_engine_mut().start_watcher();

    let badge_a = employee_a.badge_index % winc_config::BADGE_COLORS;
    let raw_badge_b = employee_b.badge_index % winc_config::BADGE_COLORS;
    let effective_badge_b = if raw_badge_b == badge_a {
        (badge_a + 3) % winc_config::BADGE_COLORS
    } else {
        raw_badge_b
    };

    let [pa, pb] = session.all_peer_presences();
    let presences = [pa.clone(), pb.clone()];
    let dual_track = session.dual_track().clone();
    let timeline_len = session.timeline().len();
    let conflict_len = session.conflicts().len();
    Ok(RunningPair {
        session,
        employee_a,
        employee_b,
        effective_badge_b,
        last_timeline_len: timeline_len,
        last_presences: presences,
        last_dual_track: dual_track,
        last_conflict_len: conflict_len,
    })
}

/// 用户在 `dev-worktree/` 保存文件后立即通过 `ReplicaSite::Dev` 同步到 `agent-a/` 与 `agent-b/`。
fn sync_dev_saved(
    active: &mut RunningPair,
    abs_path: &Path,
    ui_tx: &Sender<PairUiMessage>,
    proxy: &Option<WindowProxy>,
) {
    let dev_root = active.session.sandbox().dev_worktree().to_path_buf();
    let Ok(rel) = abs_path.strip_prefix(&dev_root) else {
        return;
    };
    match active
        .session
        .sync_engine_mut()
        .sync_file_from(ReplicaSite::Dev, rel)
    {
        Ok(SyncOutcome::Conflict(conflict)) => {
            active.take_changed();
            emit_ui(
                ui_tx,
                proxy,
                PairUiMessage::Updated {
                    snapshot: Box::new(active.snapshot()),
                    dev_paths_changed: Vec::new(),
                    new_conflicts: vec![conflict.rel_path],
                },
            );
        }
        Ok(SyncOutcome::Synced { written_sites, .. }) => {
            let dev_paths_changed = if written_sites.contains(&ReplicaSite::Dev) {
                vec![dev_root.join(rel)]
            } else {
                Vec::new()
            };
            if active.take_changed() || !dev_paths_changed.is_empty() {
                emit_ui(
                    ui_tx,
                    proxy,
                    PairUiMessage::Updated {
                        snapshot: Box::new(active.snapshot()),
                        dev_paths_changed,
                        new_conflicts: Vec::new(),
                    },
                );
            }
        }
        Ok(_) => {}
        Err(err) => emit_ui(
            ui_tx,
            proxy,
            PairUiMessage::Error {
                context: "sync",
                message: err.to_string(),
            },
        ),
    }
}

/// 轮询活跃会话：消费智能体事件与文件监视器，收集需要编辑器刷新的 `dev-worktree/` 路径。
fn poll_active_session(
    active: &mut RunningPair,
    ui_tx: &Sender<PairUiMessage>,
    proxy: &Option<WindowProxy>,
) {
    let prev_timeline = active.session.timeline().len();
    let prev_conflicts: Vec<PathBuf> = active
        .session
        .conflicts()
        .into_iter()
        .map(|c| c.rel_path)
        .collect();

    let report = match active.session.poll() {
        Ok(report) => report,
        Err(err) => {
            emit_ui(
                ui_tx,
                proxy,
                PairUiMessage::Error {
                    context: "poll",
                    message: err.to_string(),
                },
            );
            return;
        }
    };

    let dev_root = active.session.sandbox().dev_worktree();
    let mut dev_paths_changed: Vec<PathBuf> = Vec::new();
    for rel in &report.synced_dev_files {
        let abs = dev_root.join(rel);
        if !dev_paths_changed.contains(&abs) {
            dev_paths_changed.push(abs);
        }
    }
    for entry in &active.session.timeline()[prev_timeline..] {
        if let wincco_pair::TimelineEventKind::CodeEdit { ref rel_path } = entry.kind {
            let abs = dev_root.join(rel_path);
            if !dev_paths_changed.contains(&abs) {
                dev_paths_changed.push(abs);
            }
        }
    }

    let mut new_conflicts = Vec::new();
    if report.new_conflicts > 0 {
        for conflict in active.session.conflicts() {
            if !prev_conflicts.contains(&conflict.rel_path) {
                new_conflicts.push(conflict.rel_path);
            }
        }
    }

    if active.take_changed() || !dev_paths_changed.is_empty() || !new_conflicts.is_empty() {
        emit_ui(
            ui_tx,
            proxy,
            PairUiMessage::Updated {
                snapshot: Box::new(active.snapshot()),
                dev_paths_changed,
                new_conflicts,
            },
        );
    }
}
