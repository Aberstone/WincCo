//! 结对编程后台运行线程：多任务隔离沙盒、智能体子进程启动、CRDT 实时同步、验证命令与分支交付。
//!
//! 所有阻塞磁盘或子进程的操作均在本线程中完成，界面线程只通过无锁/非阻塞 `mpsc` 通道收发
//! 轻量命令与按 `task_id` 路由的状态快照，并由 [`WindowProxy`] 发送 [`UserEvent::Pair`] 唤醒重绘，
//! 保证编辑器始终维持 60–120fps 响应且不同标签任务互不串扰。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use super::adapter::{AgentPreset, AgentSessionPairAdapter};
use super::branches::{DiscoveredBranches, discover_repo_branches};
use super::roster::{
    AgentEmployee, CO_SOUL_FILE_NAME, build_employee_system_prompt, inject_workspace_files,
};
use super::sources::{
    GitHubIssueDetail, GitHubIssueSummary, fetch_github_issue, list_github_issues,
};
use crate::app::UserEvent;
use crate::winc::WindowProxy;
use wincco_agent::{
    DiscoveredModel, HarnessTelemetry, query_agy_telemetry, query_agy_usage_only,
    query_all_telemetry, query_codex_telemetry, query_codex_usage_only,
};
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
    /// 后台刷新本机 Codex 与/或 Antigravity 的实时订阅、配额与模型遥测。
    RefreshTelemetry {
        proxy: Option<WindowProxy>,
        /// 为 `true` 时走快速用量刷新路径（复用已缓存模型列表）；`false` 时执行完整模型与用量发现。
        usage_only: bool,
        /// `Some(preset)` 仅刷新指定客户端；`None` 并行刷新 Codex 与 Antigravity。
        target: Option<AgentPreset>,
        cached_codex_models: Vec<DiscoveredModel>,
        cached_agy_models: Vec<DiscoveredModel>,
    },
    /// 后台列出当前 GitHub 仓库的开放 Issue 列表（按 `task_id` 路由回对应任务标签）。
    ListGitHubIssues { task_id: u64, repo_root: PathBuf },
    /// 后台拉取指定 GitHub Issue 的完整正文与评论（按 `task_id` 路由回对应任务标签）。
    FetchGitHubIssue {
        task_id: u64,
        repo_root: PathBuf,
        reference: String,
    },
    /// 后台列出当前仓库的本地与远程基线分支（不依赖 `config.git_enabled`）。
    ListBaseBranches { repo_root: PathBuf },
    /// 为指定任务标签创建三目录沙盒、注入两位 Agent 的 `CO-SOUL.md` 与任务书，启动双智能体并开启结对会话。
    Start {
        task_id: u64,
        repo_root: PathBuf,
        base_ref: Option<String>,
        target_branch: String,
        requirement: String,
        employee_a: Box<AgentEmployee>,
        employee_b: Box<AgentEmployee>,
        verify_command: Option<String>,
        protected_paths: Vec<PathBuf>,
    },
    /// 用户在 Winc 编辑器中保存了某个任务 `dev-worktree/` 下的文件，立即触发 `ReplicaSite::Dev` 同步。
    NotifyDevSaved { task_id: u64, path: PathBuf },
    /// 向指定任务转发普通用户补充提示词。
    SendPrompt {
        task_id: u64,
        instruction: String,
        target: TargetPeer,
    },
    /// 向指定任务转发编辑器选区代码补充指令。
    SendSelection {
        task_id: u64,
        selection: SelectionContext,
        instruction: String,
        target: TargetPeer,
    },
    /// 外部事件唤醒，立即轮询一次全部活跃会话与文件监视器。
    WakePoll,
    /// 请求结束指定任务的结对开发：暂停回合、三向收敛、运行验证命令并生成交付预览。
    RequestFinish {
        task_id: u64,
        test_command: Option<String>,
    },
    /// 从交付预览恢复指定任务继续开发。
    ResumeDevelopment {
        task_id: u64,
        extra_prompt: Option<String>,
    },
    /// 为指定任务创建单提交本地分支并尽力清理沙盒（`keep_dev_worktree = true` 时保留 `dev-worktree/` 供已打开标签继续访问）。
    DeliverBranch {
        task_id: u64,
        target_branch: Option<String>,
        commit_message: String,
        keep_dev_worktree: bool,
    },
    /// 中止指定任务的结对会话并尽力清理其独立沙盒。
    Abort {
        task_id: u64,
        keep_dev_worktree: bool,
    },
    /// 在后台异步清理已退役且不再被任何活动标签/工作区引用的沙盒目录。
    SweepRetired {
        repo_root: PathBuf,
        protected_paths: Vec<PathBuf>,
    },
    /// 窗口退出时优雅终止所有后台任务与工作线程。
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
    /// 两位伙伴的展示元数据（启动时冻结，不因后续修改设置档案而改变）。
    pub(crate) agent_a_name: String,
    pub(crate) agent_a_badge: usize,
    pub(crate) agent_a_preset: AgentPreset,
    pub(crate) agent_b_name: String,
    pub(crate) agent_b_badge: usize,
    pub(crate) agent_b_preset: AgentPreset,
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

/// 后台活跃会话向界面线程推送的增量状态更新（仅携带新增时间线条目，绝不整表克隆历史）。
#[derive(Debug, Clone)]
pub(crate) struct PairSessionDelta {
    /// 当前会话生命周期状态。
    pub(crate) state: PairSessionState,
    /// 最新双轨实时状态（思考主导 + 实际编辑）。
    pub(crate) dual_track: DualTrackState,
    /// 最新两位伙伴在 `dev-worktree/` 坐标系中的实时协同在场状态。
    pub(crate) presences: [PeerPresence; 2],
    /// 自上次同步位置之后新追加的时间线条目（严格按 `seq` 单调递增）。
    pub(crate) new_entries: Vec<TimelineEntry>,
}

/// 后台线程发回界面线程的通知消息。
pub(crate) enum PairUiMessage {
    /// 本机 Codex 与/或 Antigravity 实时订阅/配额/模型遥测结果已就绪。
    TelemetryReady {
        codex: Option<Box<HarnessTelemetry>>,
        agy: Option<Box<HarnessTelemetry>>,
    },
    /// 后台遥测刷新超时或异常，用于立即复位刷新图标动画。
    TelemetryRefreshFailed { target: Option<AgentPreset> },
    /// 当前仓库开放 GitHub Issue 列表已拉取。
    GitHubIssuesListed {
        task_id: u64,
        result: Result<Vec<GitHubIssueSummary>, String>,
    },
    /// 单个 GitHub Issue 详情已拉取。
    GitHubIssueFetched {
        task_id: u64,
        result: Result<GitHubIssueDetail, String>,
    },
    /// 当前仓库本地与远程基线分支已拉取。
    BaseBranchesListed {
        repo_root: PathBuf,
        result: Result<DiscoveredBranches, String>,
    },
    /// 指定任务的结对会话已成功启动，附带初始快照。
    Started {
        task_id: u64,
        snapshot: Box<PairSnapshot>,
    },
    /// 指定任务的状态、双轨、在场状态与新增时间线条目增量更新，附带新同步写入 `dev-worktree/` 的绝对路径列表。
    Updated {
        task_id: u64,
        delta: Box<PairSessionDelta>,
        dev_paths_changed: Vec<PathBuf>,
    },
    /// 指定任务的收尾验证完成，交付预览已就绪。
    FinishReady {
        task_id: u64,
        snapshot: Box<PairSnapshot>,
        preview: Box<DeliveryPreview>,
    },
    /// 指定任务已恢复继续结对开发。
    Resumed {
        task_id: u64,
        snapshot: Box<PairSnapshot>,
    },
    /// 指定任务的本地单提交分支交付完成，沙盒已清理。
    Delivered {
        task_id: u64,
        delivered: Box<DeliveredBranch>,
    },
    /// 指定任务已中止，返回需要切回的主仓库路径（若当前打开的是该任务的沙盒目录）。
    Aborted { task_id: u64, repo_root: PathBuf },
    /// 任意阶段的操作失败说明（附带任务 ID 与操作上下文）。
    Error {
        task_id: Option<u64>,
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
    pub(crate) fn spawn(proxy: Option<WindowProxy>, shell: winc_editor::shell::Shell) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (ui_tx, ui_rx) = mpsc::channel();
        let wake_tx = cmd_tx.clone();
        let _ = thread::Builder::new()
            .name("wincco-pair".to_owned())
            .spawn(move || run_worker(cmd_rx, wake_tx, ui_tx, proxy, shell));
        Self {
            tx: cmd_tx,
            rx: ui_rx,
        }
    }

    /// 向后台线程发送一条非阻塞指令。
    pub(crate) fn send(&self, cmd: PairCommand) {
        let _ = self.tx.send(cmd);
    }

    /// 非阻塞排空所有来自后台线程的消息，并合并同一任务连续到达的增量更新。
    pub(crate) fn drain(&self) -> Vec<PairUiMessage> {
        let mut out = Vec::new();
        while let Ok(msg) = self.rx.try_recv() {
            out.push(msg);
        }
        coalesce_ui_messages(out)
    }
}

/// 合并同一任务连续到达的 [`PairUiMessage::Updated`] 增量消息：
/// 保留最新状态、双轨与在场信息，按序拼接新增时间线条目并去重同步文件路径。
pub(crate) fn coalesce_ui_messages(messages: Vec<PairUiMessage>) -> Vec<PairUiMessage> {
    let mut out: Vec<PairUiMessage> = Vec::with_capacity(messages.len());
    for msg in messages {
        match (out.last_mut(), msg) {
            (
                Some(PairUiMessage::Updated {
                    task_id: prev_id,
                    delta: prev_delta,
                    dev_paths_changed: prev_paths,
                }),
                PairUiMessage::Updated {
                    task_id,
                    delta,
                    dev_paths_changed,
                },
            ) if *prev_id == task_id => {
                prev_delta.state = delta.state;
                prev_delta.dual_track = delta.dual_track;
                prev_delta.presences = delta.presences;
                prev_delta.new_entries.extend(delta.new_entries);
                for path in dev_paths_changed {
                    if !prev_paths.contains(&path) {
                        prev_paths.push(path);
                    }
                }
            }
            (_, other) => out.push(other),
        }
    }
    out
}

impl Drop for PairRuntimeHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(PairCommand::Shutdown);
    }
}

/// 后台运行中的单个活动会话包装。
pub(super) struct RunningPair {
    session: PairSession,
    employee_a: AgentEmployee,
    employee_b: AgentEmployee,
    /// 本场会话中 Agent B 实际使用的徽章色下标（两人撞色时临时错开 `(a + 3) % BADGE_COLORS`，不修改档案）。
    effective_badge_b: usize,
    last_timeline_len: usize,
    last_presences: [PeerPresence; 2],
    last_dual_track: DualTrackState,
    last_state: PairSessionState,
}

impl RunningPair {
    #[cfg(test)]
    pub(super) fn from_session_for_test(
        session: PairSession,
        employee_a: AgentEmployee,
        employee_b: AgentEmployee,
    ) -> Self {
        let [pa, pb] = session.all_peer_presences();
        let presences = [pa.clone(), pb.clone()];
        let dual_track = session.dual_track().clone();
        let state = session.state();
        let timeline_len = session.timeline().len();
        let effective_badge_b = employee_b.badge_index % winc_config::BADGE_COLORS;
        Self {
            session,
            employee_a,
            employee_b,
            effective_badge_b,
            last_timeline_len: timeline_len,
            last_presences: presences,
            last_dual_track: dual_track,
            last_state: state,
        }
    }

    #[cfg(test)]
    pub(super) fn session_state(&self) -> PairSessionState {
        self.session.state()
    }

    pub(super) fn snapshot(&self) -> PairSnapshot {
        let [pa, pb] = self.session.all_peer_presences();
        PairSnapshot {
            dev_worktree: self.session.sandbox().dev_worktree().to_path_buf(),
            base_oid: self.session.sandbox().base_oid().to_owned(),
            target_branch: self.session.sandbox().target_branch().to_owned(),
            agent_a_name: self.employee_a.display_name().to_owned(),
            agent_a_badge: self.employee_a.badge_index % winc_config::BADGE_COLORS,
            agent_a_preset: self.employee_a.harness,
            agent_b_name: self.employee_b.display_name().to_owned(),
            agent_b_badge: self.effective_badge_b,
            agent_b_preset: self.employee_b.harness,
            state: self.session.state(),
            dual_track: self.session.dual_track().clone(),
            presences: [pa.clone(), pb.clone()],
            timeline: self.session.timeline().to_vec(),
            preview: self.session.delivery_preview().cloned(),
        }
    }

    /// 在发送完整 [`PairSnapshot`] 后同步本地追踪水位，避免后续增量重复发送已有时间线条目。
    fn sync_tracking(&mut self) {
        let [pa, pb] = self.session.all_peer_presences();
        self.last_timeline_len = self.session.timeline().len();
        self.last_presences = [pa.clone(), pb.clone()];
        self.last_dual_track = self.session.dual_track().clone();
        self.last_state = self.session.state();
    }

    /// 计算自上次发送以来的增量状态与新增时间线条目；若无可见变化且 `force == false` 则返回 `None`。
    fn take_delta(&mut self, force: bool) -> Option<PairSessionDelta> {
        let [pa, pb] = self.session.all_peer_presences();
        let presences = [pa.clone(), pb.clone()];
        let dual_track = self.session.dual_track().clone();
        let state = self.session.state();
        let timeline = self.session.timeline();
        let timeline_len = timeline.len();
        let changed = force
            || timeline_len != self.last_timeline_len
            || presences != self.last_presences
            || dual_track != self.last_dual_track
            || state != self.last_state;
        if !changed {
            return None;
        }
        let start = self.last_timeline_len.min(timeline_len);
        let new_entries = timeline[start..].to_vec();
        self.last_timeline_len = timeline_len;
        self.last_presences = presences.clone();
        self.last_dual_track = dual_track.clone();
        self.last_state = state;
        Some(PairSessionDelta {
            state,
            dual_track,
            presences,
            new_entries,
        })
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
    shell: winc_editor::shell::Shell,
) {
    let mut running: HashMap<u64, RunningPair> = HashMap::new();
    let mut known_repo_roots: Vec<PathBuf> = Vec::new();
    let wake_pending = Arc::new(AtomicBool::new(false));

    loop {
        let has_active = running
            .values()
            .any(|active| active.session.state() == PairSessionState::Active);
        let first_cmd = if has_active {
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

        if drain_worker_batch(
            first_cmd,
            &cmd_rx,
            &wake_tx,
            &ui_tx,
            &mut proxy,
            &shell,
            &mut running,
            &mut known_repo_roots,
            &wake_pending,
        ) {
            break;
        }
    }
}

/// 轮询所有处于 `Active` 状态的会话（可跳过即将进入收尾或中止的目标任务），
/// 并在轮询前清除合并唤醒标志以避免丢失轮询期间新到达的事件。
fn poll_all_active(
    running: &mut HashMap<u64, RunningPair>,
    exclude_task_id: Option<u64>,
    wake_pending: &AtomicBool,
    ui_tx: &Sender<PairUiMessage>,
    proxy: &Option<WindowProxy>,
) {
    wake_pending.swap(false, Ordering::AcqRel);
    let active_ids: Vec<u64> = running
        .iter()
        .filter(|(id, a)| {
            a.session.state() == PairSessionState::Active && exclude_task_id != Some(**id)
        })
        .map(|(id, _)| *id)
        .collect();
    for task_id in active_ids {
        if let Some(active) = running.get_mut(&task_id) {
            poll_active_session(task_id, active, ui_tx, proxy);
        }
    }
}

/// 排空通道中所有已就绪指令：合并连续 `WakePoll`，在非 `WakePoll` 状态指令执行前冲刷
/// 其他任务的挂起轮询；对即将执行 `RequestFinish` / `Abort` 的目标任务不执行 `Active` 态预轮询，
/// 防止在收尾前向对端转发待处理 `[PROPOSAL]` Steering，同时由 `request_finish` 在 `Finishing` 态
/// 排空并回传所有 `dev_paths_changed`。
///
/// 返回 `true` 表示收到 `PairCommand::Shutdown`，调用方应退出工作循环。
#[allow(clippy::too_many_arguments)]
pub(super) fn drain_worker_batch(
    first_cmd: Option<PairCommand>,
    cmd_rx: &Receiver<PairCommand>,
    wake_tx: &Sender<PairCommand>,
    ui_tx: &Sender<PairUiMessage>,
    proxy: &mut Option<WindowProxy>,
    shell: &winc_editor::shell::Shell,
    running: &mut HashMap<u64, RunningPair>,
    known_repo_roots: &mut Vec<PathBuf>,
    wake_pending: &Arc<AtomicBool>,
) -> bool {
    let mut remember_repo = |root: &Path| {
        if !known_repo_roots.iter().any(|p| p == root) {
            known_repo_roots.push(root.to_path_buf());
        }
    };

    let mut pending_poll = false;
    let mut next_cmd = first_cmd;
    while let Some(cmd) = next_cmd {
        if matches!(cmd, PairCommand::WakePoll) {
            pending_poll = true;
            next_cmd = cmd_rx.try_recv().ok();
            continue;
        }
        if pending_poll && !matches!(cmd, PairCommand::Shutdown) {
            let exclude_task_id = match &cmd {
                PairCommand::RequestFinish { task_id, .. } | PairCommand::Abort { task_id, .. } => {
                    Some(*task_id)
                }
                _ => None,
            };
            poll_all_active(running, exclude_task_id, wake_pending, ui_tx, proxy);
            pending_poll = false;
        }
        match cmd {
            PairCommand::Shutdown => {
                for (_, active) in running.drain() {
                    remember_repo(active.session.sandbox().repo_root());
                    let _ = active.session.cancel();
                }
                let env = shell.env_vars();
                for repo_root in known_repo_roots.iter() {
                    let _ =
                        PairSandbox::sweep_retired_sandboxes_with_env(repo_root, None, &[], &env);
                }
                return true;
            }
            PairCommand::RefreshTelemetry {
                proxy: fresh_proxy,
                usage_only,
                target,
                cached_codex_models,
                cached_agy_models,
            } => {
                if proxy.is_none() && fresh_proxy.is_some() {
                    *proxy = fresh_proxy.clone();
                }
                let ui_tx = ui_tx.clone();
                let wake_proxy = fresh_proxy.or_else(|| proxy.clone());
                let probe_shell = shell.clone();
                let _ = thread::Builder::new()
                    .name("wincco-telemetry-guard".to_owned())
                    .spawn(move || {
                        let (done_tx, done_rx) = mpsc::sync_channel(1);
                        let spawned = thread::Builder::new()
                            .name("wincco-telemetry".to_owned())
                            .spawn(move || {
                                let env = probe_shell.env_vars();
                                let res = run_telemetry_probe(
                                    usage_only,
                                    target,
                                    &cached_codex_models,
                                    &cached_agy_models,
                                    &env,
                                );
                                let _ = done_tx.send(res);
                            });
                        if spawned.is_err() {
                            emit_ui(
                                &ui_tx,
                                &wake_proxy,
                                PairUiMessage::TelemetryRefreshFailed { target },
                            );
                            return;
                        }
                        match done_rx.recv_timeout(TELEMETRY_REFRESH_TIMEOUT) {
                            Ok((codex, agy)) => emit_ui(
                                &ui_tx,
                                &wake_proxy,
                                PairUiMessage::TelemetryReady {
                                    codex: codex.map(Box::new),
                                    agy: agy.map(Box::new),
                                },
                            ),
                            Err(_) => emit_ui(
                                &ui_tx,
                                &wake_proxy,
                                PairUiMessage::TelemetryRefreshFailed { target },
                            ),
                        }
                    });
            }
            PairCommand::ListGitHubIssues { task_id, repo_root } => {
                let ui_tx = ui_tx.clone();
                let proxy = proxy.clone();
                let gh_shell = shell.clone();
                let _ = thread::Builder::new()
                    .name("wincco-gh-list".to_owned())
                    .spawn(move || {
                        let env = gh_shell.env_vars();
                        let result = list_github_issues(&repo_root, &env);
                        emit_ui(
                            &ui_tx,
                            &proxy,
                            PairUiMessage::GitHubIssuesListed { task_id, result },
                        );
                    });
            }
            PairCommand::FetchGitHubIssue {
                task_id,
                repo_root,
                reference,
            } => {
                let ui_tx = ui_tx.clone();
                let proxy = proxy.clone();
                let gh_shell = shell.clone();
                let _ = thread::Builder::new()
                    .name("wincco-gh-view".to_owned())
                    .spawn(move || {
                        let env = gh_shell.env_vars();
                        let result = fetch_github_issue(&repo_root, &reference, &env);
                        emit_ui(
                            &ui_tx,
                            &proxy,
                            PairUiMessage::GitHubIssueFetched { task_id, result },
                        );
                    });
            }
            PairCommand::ListBaseBranches { repo_root } => {
                let ui_tx = ui_tx.clone();
                let proxy = proxy.clone();
                let git_shell = shell.clone();
                let _ = thread::Builder::new()
                    .name("wincco-git-branches".to_owned())
                    .spawn(move || {
                        let env = git_shell.env_vars();
                        let result = discover_repo_branches(&repo_root, &env);
                        emit_ui(
                            &ui_tx,
                            &proxy,
                            PairUiMessage::BaseBranchesListed { repo_root, result },
                        );
                    });
            }
            PairCommand::Start {
                task_id,
                repo_root,
                base_ref,
                target_branch,
                requirement,
                employee_a,
                employee_b,
                verify_command,
                protected_paths,
            } => {
                remember_repo(&repo_root);
                let env = shell.env_vars();
                let _ = PairSandbox::sweep_retired_sandboxes_with_env(
                    &repo_root,
                    None,
                    &protected_paths,
                    &env,
                );
                if let Some(old) = running.remove(&task_id) {
                    let _ = old.session.cancel();
                }
                match start_pair_session(
                    &repo_root,
                    base_ref.as_deref(),
                    &target_branch,
                    requirement,
                    *employee_a,
                    *employee_b,
                    verify_command,
                    &env,
                    wake_tx,
                    wake_pending,
                ) {
                    Ok(mut active) => {
                        let snap = active.snapshot();
                        active.sync_tracking();
                        running.insert(task_id, active);
                        emit_ui(
                            ui_tx,
                            proxy,
                            PairUiMessage::Started {
                                task_id,
                                snapshot: Box::new(snap),
                            },
                        );
                    }
                    Err(err) => {
                        emit_ui(
                            ui_tx,
                            proxy,
                            PairUiMessage::Error {
                                task_id: Some(task_id),
                                context: "start",
                                message: err.to_string(),
                            },
                        );
                    }
                }
            }
            PairCommand::NotifyDevSaved { task_id, path } => {
                if let Some(active) = running.get_mut(&task_id) {
                    sync_dev_saved(task_id, active, &path, ui_tx, proxy);
                }
            }
            PairCommand::SendPrompt {
                task_id,
                instruction,
                target,
            } => {
                if let Some(active) = running.get_mut(&task_id) {
                    match active.session.send_user_prompt(&instruction, target) {
                        Ok(()) => {
                            if let Some(delta) = active.take_delta(true) {
                                emit_ui(
                                    ui_tx,
                                    proxy,
                                    PairUiMessage::Updated {
                                        task_id,
                                        delta: Box::new(delta),
                                        dev_paths_changed: Vec::new(),
                                    },
                                );
                            }
                        }
                        Err(err) => emit_ui(
                            ui_tx,
                            proxy,
                            PairUiMessage::Error {
                                task_id: Some(task_id),
                                context: "prompt",
                                message: err.to_string(),
                            },
                        ),
                    }
                }
            }
            PairCommand::SendSelection {
                task_id,
                selection,
                instruction,
                target,
            } => {
                if let Some(active) = running.get_mut(&task_id) {
                    match active
                        .session
                        .send_selection_supplement(selection, &instruction, target)
                    {
                        Ok(()) => {
                            if let Some(delta) = active.take_delta(true) {
                                emit_ui(
                                    ui_tx,
                                    proxy,
                                    PairUiMessage::Updated {
                                        task_id,
                                        delta: Box::new(delta),
                                        dev_paths_changed: Vec::new(),
                                    },
                                );
                            }
                        }
                        Err(err) => emit_ui(
                            ui_tx,
                            proxy,
                            PairUiMessage::Error {
                                task_id: Some(task_id),
                                context: "selection",
                                message: err.to_string(),
                            },
                        ),
                    }
                }
            }
            PairCommand::WakePoll => {}
            PairCommand::RequestFinish {
                task_id,
                test_command,
            } => {
                if let Some(active) = running.get_mut(&task_id) {
                    handle_request_finish(task_id, test_command.as_deref(), active, ui_tx, proxy);
                }
            }
            PairCommand::ResumeDevelopment {
                task_id,
                extra_prompt,
            } => {
                if let Some(active) = running.get_mut(&task_id) {
                    match active.session.resume_development(extra_prompt.as_deref()) {
                        Ok(()) => {
                            active.sync_tracking();
                            emit_ui(
                                ui_tx,
                                proxy,
                                PairUiMessage::Resumed {
                                    task_id,
                                    snapshot: Box::new(active.snapshot()),
                                },
                            );
                        }
                        Err(err) => emit_ui(
                            ui_tx,
                            proxy,
                            PairUiMessage::Error {
                                task_id: Some(task_id),
                                context: "resume",
                                message: err.to_string(),
                            },
                        ),
                    }
                }
            }
            PairCommand::DeliverBranch {
                task_id,
                target_branch,
                commit_message,
                keep_dev_worktree,
            } => {
                let outcome = running.get_mut(&task_id).map(|active| {
                    active.session.try_deliver_branch_with_options(
                        target_branch.as_deref(),
                        &commit_message,
                        keep_dev_worktree,
                    )
                });
                if let Some(result) = outcome {
                    match result {
                        Ok(delivered) => {
                            remember_repo(&delivered.repo_root);
                            let _ = running.remove(&task_id);
                            emit_ui(
                                ui_tx,
                                proxy,
                                PairUiMessage::Delivered {
                                    task_id,
                                    delivered: Box::new(delivered),
                                },
                            );
                        }
                        Err(err) => {
                            let context =
                                if matches!(err, wincco_pair::PairError::BranchAlreadyExists(_)) {
                                    "deliver-branch-exists"
                                } else {
                                    "deliver"
                                };
                            emit_ui(
                                ui_tx,
                                proxy,
                                PairUiMessage::Error {
                                    task_id: Some(task_id),
                                    context,
                                    message: err.to_string(),
                                },
                            );
                        }
                    }
                }
            }
            PairCommand::Abort {
                task_id,
                keep_dev_worktree,
            } => {
                if let Some(active) = running.remove(&task_id) {
                    let repo_root = active.session.sandbox().repo_root().to_path_buf();
                    remember_repo(&repo_root);
                    let _ = active.session.cancel_with_options(keep_dev_worktree);
                    emit_ui(ui_tx, proxy, PairUiMessage::Aborted { task_id, repo_root });
                }
            }
            PairCommand::SweepRetired {
                repo_root,
                protected_paths,
            } => {
                remember_repo(&repo_root);
                let env = shell.env_vars();
                let _ = PairSandbox::sweep_retired_sandboxes_with_env(
                    &repo_root,
                    None,
                    &protected_paths,
                    &env,
                );
            }
        }
        next_cmd = cmd_rx.try_recv().ok();
    }

    poll_all_active(running, None, wake_pending, ui_tx, proxy);
    false
}

/// 收集一次 `request_finish` 期间同步写入或删除 `dev-worktree/` 的全部绝对路径（去重）。
fn collect_finish_dev_paths(active: &mut RunningPair, prev_timeline: usize) -> Vec<PathBuf> {
    let synced_rels = active.session.take_finish_synced_dev_files();
    let dev_root = active.session.sandbox().dev_worktree();
    let mut dev_paths_changed: Vec<PathBuf> = Vec::new();
    for rel in synced_rels {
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
    dev_paths_changed
}

/// 处理 `PairCommand::RequestFinish`：直接进入 `PairSession::request_finish`（立即切入 `Finishing`
/// 以禁止对端转发，随后取消回合、排空事件并收敛三目录），并将所有实际写入/删除 `dev-worktree/` 的路径
/// 回传给编辑器重读；失败时一律回退至 `Active` 并清除陈旧预览。
fn handle_request_finish(
    task_id: u64,
    test_command: Option<&str>,
    active: &mut RunningPair,
    ui_tx: &Sender<PairUiMessage>,
    proxy: &Option<WindowProxy>,
) {
    let prev_state = active.session.state();
    let prev_timeline = active.session.timeline().len();
    match active.session.request_finish(test_command) {
        Ok(preview) => {
            let finish_dev_paths = collect_finish_dev_paths(active, prev_timeline);
            if !finish_dev_paths.is_empty()
                && let Some(mut delta) = active.take_delta(true)
            {
                // 保持进入收尾前的稳定状态，待紧随其后的 `FinishReady` 原子写入 `preview` 并切入交付态。
                delta.state = prev_state;
                emit_ui(
                    ui_tx,
                    proxy,
                    PairUiMessage::Updated {
                        task_id,
                        delta: Box::new(delta),
                        dev_paths_changed: finish_dev_paths,
                    },
                );
            }
            active.sync_tracking();
            let snap = active.snapshot();
            emit_ui(
                ui_tx,
                proxy,
                PairUiMessage::FinishReady {
                    task_id,
                    snapshot: Box::new(snap),
                    preview: Box::new(preview),
                },
            );
        }
        Err(err) => {
            let finish_dev_paths = collect_finish_dev_paths(active, prev_timeline);
            let force_delta =
                !finish_dev_paths.is_empty() || prev_state != PairSessionState::Active;
            if let Some(mut delta) = active.take_delta(force_delta) {
                // 防御性保护：失败的 `RequestFinish` 一律回退至 `Active`，绝不发布 `Finishing` 或陈旧 `ReadyForDelivery`。
                if delta.state != PairSessionState::Active {
                    delta.state = PairSessionState::Active;
                    active.last_state = PairSessionState::Active;
                }
                emit_ui(
                    ui_tx,
                    proxy,
                    PairUiMessage::Updated {
                        task_id,
                        delta: Box::new(delta),
                        dev_paths_changed: finish_dev_paths,
                    },
                );
            }
            emit_ui(
                ui_tx,
                proxy,
                PairUiMessage::Error {
                    task_id: Some(task_id),
                    context: "finish",
                    message: err.to_string(),
                },
            );
        }
    }
}

/// 按请求模式执行完整发现或快速用量刷新（并行执行以避免串联等待）。
fn run_telemetry_probe(
    usage_only: bool,
    target: Option<AgentPreset>,
    cached_codex_models: &[DiscoveredModel],
    cached_agy_models: &[DiscoveredModel],
    env: &[(String, String)],
) -> (Option<HarnessTelemetry>, Option<HarnessTelemetry>) {
    match (target, usage_only) {
        (Some(AgentPreset::Codex), true) => (
            Some(query_codex_usage_only(None, cached_codex_models, env)),
            None,
        ),
        (Some(AgentPreset::Codex), false) => (Some(query_codex_telemetry(None, env)), None),
        (Some(AgentPreset::Agy), true) => (
            None,
            Some(query_agy_usage_only(None, cached_agy_models, env)),
        ),
        (Some(AgentPreset::Agy), false) => (None, Some(query_agy_telemetry(None, env))),
        (None, false) => {
            let (codex, agy) = query_all_telemetry(env);
            (Some(codex), Some(agy))
        }
        (None, true) => thread::scope(|scope| {
            let h_codex = scope.spawn(|| query_codex_usage_only(None, cached_codex_models, env));
            let h_agy = scope.spawn(|| query_agy_usage_only(None, cached_agy_models, env));
            (h_codex.join().ok(), h_agy.join().ok())
        }),
    }
}

/// 创建沙盒、物理注入两位 Agent 的 `CO-SOUL.md` 与任务书、启动双智能体并开启三向实时监视。
#[allow(
    clippy::too_many_arguments,
    clippy::disallowed_methods,
    reason = "结对沙盒目录位于本机临时/工作区外侧，需在启动子进程前检查基线 CO-SOUL.md 并写入隔离设定"
)]
fn start_pair_session(
    repo_root: &Path,
    base_ref: Option<&str>,
    target_branch: &str,
    requirement: String,
    employee_a: AgentEmployee,
    employee_b: AgentEmployee,
    verify_command: Option<String>,
    env: &[(String, String)],
    wake_tx: &Sender<PairCommand>,
    wake_pending: &Arc<AtomicBool>,
) -> Result<RunningPair, wincco_pair::PairError> {
    let sandbox = PairSandbox::create_with_env(repo_root, base_ref, target_branch, None, env)?;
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

    let make_wake = |wake_tx: Sender<PairCommand>, wake_pending: Arc<AtomicBool>| {
        Arc::new(move || {
            if !wake_pending.swap(true, Ordering::AcqRel) {
                let _ = wake_tx.send(PairCommand::WakePoll);
            }
        })
    };

    let make_file_cb = |wake_tx: Sender<PairCommand>, wake_pending: Arc<AtomicBool>| {
        Arc::new(move |_path: &Path| {
            if !wake_pending.swap(true, Ordering::AcqRel) {
                let _ = wake_tx.send(PairCommand::WakePoll);
            }
        })
    };

    let prompt_a = build_employee_system_prompt(&employee_a, repo_has_root_co_soul);
    let prompt_b = build_employee_system_prompt(&employee_b, repo_has_root_co_soul);

    let agent_a = match AgentSessionPairAdapter::spawn(
        &employee_a,
        sandbox.agent_a_dir().to_path_buf(),
        env.to_vec(),
        Some(prompt_a),
        Some(make_wake(wake_tx.clone(), Arc::clone(wake_pending))),
        Some(make_file_cb(wake_tx.clone(), Arc::clone(wake_pending))),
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
        env.to_vec(),
        Some(prompt_b),
        Some(make_wake(wake_tx.clone(), Arc::clone(wake_pending))),
        Some(make_file_cb(wake_tx.clone(), Arc::clone(wake_pending))),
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
    let state = session.state();
    let timeline_len = session.timeline().len();
    Ok(RunningPair {
        session,
        employee_a,
        employee_b,
        effective_badge_b,
        last_timeline_len: timeline_len,
        last_presences: presences,
        last_dual_track: dual_track,
        last_state: state,
    })
}

/// 用户在 `dev-worktree/` 保存文件后立即通过 `ReplicaSite::Dev` 无冲突 CRDT 同步到 `agent-a/` 与 `agent-b/`。
fn sync_dev_saved(
    task_id: u64,
    active: &mut RunningPair,
    abs_path: &Path,
    ui_tx: &Sender<PairUiMessage>,
    proxy: &Option<WindowProxy>,
) {
    let dev_root = active.session.sandbox().dev_worktree().to_path_buf();
    let Some(rel) = abs_path
        .strip_prefix(&dev_root)
        .map(Path::to_path_buf)
        .ok()
        .or_else(|| {
            let norm_abs = winc_config::files::canonicalize(abs_path).ok()?;
            let norm_dev = winc_config::files::canonicalize(&dev_root).unwrap_or(dev_root.clone());
            norm_abs.strip_prefix(&norm_dev).ok().map(Path::to_path_buf)
        })
    else {
        return;
    };
    match active
        .session
        .sync_engine_mut()
        .sync_file_from(ReplicaSite::Dev, &rel)
    {
        Ok(SyncOutcome::Synced { written_sites, .. }) => {
            let dev_paths_changed = if written_sites.contains(&ReplicaSite::Dev) {
                vec![dev_root.join(&rel)]
            } else {
                Vec::new()
            };
            if let Some(delta) = active.take_delta(!dev_paths_changed.is_empty()) {
                emit_ui(
                    ui_tx,
                    proxy,
                    PairUiMessage::Updated {
                        task_id,
                        delta: Box::new(delta),
                        dev_paths_changed,
                    },
                );
            }
        }
        Ok(_) => {}
        Err(err) => emit_ui(
            ui_tx,
            proxy,
            PairUiMessage::Error {
                task_id: Some(task_id),
                context: "sync",
                message: err.to_string(),
            },
        ),
    }
}

/// 轮询单个活跃会话：消费智能体事件与文件监视器，收集需要编辑器刷新的 `dev-worktree/` 路径。
fn poll_active_session(
    task_id: u64,
    active: &mut RunningPair,
    ui_tx: &Sender<PairUiMessage>,
    proxy: &Option<WindowProxy>,
) {
    let prev_timeline = active.session.timeline().len();

    let report = match active.session.poll() {
        Ok(report) => report,
        Err(err) => {
            emit_ui(
                ui_tx,
                proxy,
                PairUiMessage::Error {
                    task_id: Some(task_id),
                    context: "poll",
                    message: err.to_string(),
                },
            );
            return;
        }
    };

    for message in &report.watcher_errors {
        emit_ui(
            ui_tx,
            proxy,
            PairUiMessage::Error {
                task_id: Some(task_id),
                context: "poll",
                message: message.clone(),
            },
        );
    }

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

    if let Some(delta) = active.take_delta(!dev_paths_changed.is_empty()) {
        emit_ui(
            ui_tx,
            proxy,
            PairUiMessage::Updated {
                task_id,
                delta: Box::new(delta),
                dev_paths_changed,
            },
        );
    }
}
