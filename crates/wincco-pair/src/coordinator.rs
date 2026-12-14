//! 双轨时间线、对等智能体交互协议、选择性 Steering 转发与防乒乓收敛协调器。
//!
//! 本模块将两名地位平等的结对编码智能体（Agent A 与 Agent B）统一接入 [`PairAgent`]
//! 抽象接口（适配 `codex app-server`、`agy acp` 等任意原生智能体驱动），提供：
//! - **结对协作引导提示词**（[`build_initial_framing_prompt`]）：清晰教会两位伙伴共享实时
//!   CRDT 同步代码库时的协作礼仪、结构化交互标记（`[方案]`/`[PROPOSAL]`、`[反例]`/`[COUNTEREXAMPLE]`、
//!   `[约定]`/`[CONTRACT]`、`@peer`）与收敛停手原则；
//! - **双轨实时状态**（[`DualTrackState`]）：同时展示「思考主导（`thought_track`）」与
//!   「实际编辑活动（`edit_track`）」，支持两位伙伴并行思考、并行改码；
//! - **统一时间线与定位跳转**（[`TimelineEntry`]、[`JumpLocation`]）：点击任意活动直接定位到
//!   `dev-worktree/` 对应文件与行号；
//! - **选择性活体 Steering 转发与防乒乓保护**（[`RelayPolicy`]）：日常编辑静默经 CRDT 同步，
//!   仅将影响伙伴设计的方案、反例、接口约定与 `@peer` 精炼转发给对端（复用原会话、非打断式
//!   `steer(..., false)`），并通过去重、空客套过滤、单轮上限与无编辑连续转发预算防止无限乒乓。

use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use winc_core::hash::Fnv;

use crate::crdt::ReplicaSite;
use crate::error::PairError;
use crate::sandbox::{
    DEFAULT_VERIFY_TIMEOUT, DeliveredBranch, DeliveryPreview, PairSandbox,
    normalize_path_best_effort,
};
use crate::sync::{SiteEditSpan, SyncEngine, SyncOutcome, normalize_rel_path};

/// 结对会话中两位平等编码伙伴的标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PairPeer {
    /// 结对伙伴 Agent A（工作目录为 `agent-a/`）。
    AgentA,
    /// 结对伙伴 Agent B（工作目录为 `agent-b/`）。
    AgentB,
}

impl PairPeer {
    /// 返回对端结对伙伴。
    #[must_use]
    pub const fn other(self) -> Self {
        match self {
            Self::AgentA => Self::AgentB,
            Self::AgentB => Self::AgentA,
        }
    }

    /// 返回该伙伴对应的文件副本站点。
    #[must_use]
    pub const fn replica_site(self) -> ReplicaSite {
        match self {
            Self::AgentA => ReplicaSite::AgentA,
            Self::AgentB => ReplicaSite::AgentB,
        }
    }

    /// 返回默认的展示名称。
    #[must_use]
    pub const fn default_label(self) -> &'static str {
        match self {
            Self::AgentA => "Agent A",
            Self::AgentB => "Agent B",
        }
    }
}

impl fmt::Display for PairPeer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.default_label())
    }
}

/// 用户发送提示词或代码选区补充指令时的目标受众。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetPeer {
    /// 仅发送给 Agent A。
    AgentA,
    /// 仅发送给 Agent B。
    AgentB,
    /// 同时发送给 Agent A 与 Agent B。
    Both,
}

/// 原生编码智能体向结对协调器上报的统一事件流。
///
/// 事件形态与 `winc-agent` 保持对齐，可零摩擦桥接 `codex app-server`、`agy acp` 等后端。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairAgentEvent {
    /// 智能体会话已就绪。
    Ready {
        /// 底层智能体会话标识。
        session_id: String,
        /// 智能体展示名称。
        label: String,
    },
    /// 流式思考内容片段。
    ThoughtChunk(String),
    /// 流式面向用户/伙伴的消息内容片段。
    MessageChunk(String),
    /// 工具调用活动（读文件、改文件、运行命令等）。
    ToolActivity {
        /// 工具调用唯一标识。
        id: String,
        /// 工具活动摘要标题。
        title: String,
        /// 该工具调用是否已结束。
        finished: bool,
        /// 涉及的文件路径及可选 1-based 行号列表。
        file_locations: Vec<(PathBuf, Option<usize>)>,
    },
    /// 智能体在自身副本目录中写入或修改了某个文件。
    FileWritten(PathBuf),
    /// 当前智能体回合结束。
    TurnFinished {
        /// 回合结束原因（如 `"end_turn"`、`"cancelled"`）。
        stop_reason: String,
    },
    /// 智能体运行期错误。
    Error(String),
}

/// 与底层智能体实现完全解耦的统一驱动 trait。
///
/// 两位结对伙伴均通过此接口操作，支持首轮 `prompt`、回合中非打断或打断式 `steer`、
/// 取消当前回合 `cancel` 及非阻塞事件拉取 `try_recv`。
pub trait PairAgent: Send {
    /// 向智能体会话发送新一轮用户或系统提示词。
    ///
    /// # Errors
    ///
    /// 当底层智能体通道已关闭或发送失败时返回 [`PairError`]。
    fn prompt(&mut self, text: &str) -> Result<(), PairError>;

    /// 向复用中的智能体会话注入 Steering 引导消息。
    ///
    /// - `interrupt = false`：回合中进行温和引导或排队衔接，不打断当前推理；
    /// - `interrupt = true`：要求智能体立即中断当前动作并转向新指示。
    ///
    /// # Errors
    ///
    /// 当底层智能体通道不可用或投递失败时返回 [`PairError`]。
    fn steer(&mut self, text: &str, interrupt: bool) -> Result<(), PairError>;

    /// 取消智能体当前正在进行的回合。
    ///
    /// # Errors
    ///
    /// 当取消请求无法送达底层智能体时返回 [`PairError`]。
    fn cancel(&mut self) -> Result<(), PairError>;

    /// 非阻塞拉取下一条待处理的 [`PairAgentEvent`]。
    fn try_recv(&mut self) -> Option<PairAgentEvent>;

    /// 返回该智能体当前是否处于活跃推理/编辑回合中。
    fn is_turn_active(&self) -> bool;

    /// 同步关闭底层智能体进程并等待其释放工作目录句柄。
    ///
    /// 默认为空操作以保持对轻量模拟实现的兼容；实际子进程适配器应在此终止子进程树并等待退出，
    /// 避免在 Windows 上清理 `agent-a/` 与 `agent-b/` 时触发 `ERROR_SHARING_VIOLATION`（`os error 32`）。
    fn shutdown(&mut self) {}
}

/// 时间线活动对应的 `dev-worktree/` 跳转目标位置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JumpLocation {
    /// 相对于副本根目录的文件路径。
    pub rel_path: PathBuf,
    /// 目标行号（1-based；未知具体行号时为 `1`）。
    pub line: usize,
}

impl JumpLocation {
    /// 将相对路径解析为 `dev-worktree/` 中的绝对文件路径，供 Winc 编辑器直接打开跳转。
    #[must_use]
    pub fn resolve_in_dev(&self, sandbox: &PairSandbox) -> PathBuf {
        sandbox.dev_worktree().join(&self.rel_path)
    }
}

/// 双轨状态中的轨道分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    /// 思考主导轨：记录谁正在提出方案、质疑反例或敲定接口约定。
    Thought,
    /// 实际编辑活动轨：记录谁正在实时修改哪份源码文件。
    Edit,
}

/// 结构化结对交互意图类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PeerIntentKind {
    /// `[方案]` / `[PROPOSAL]`：架构设计、分工提案或实现路径建议。
    Proposal,
    /// `[反例]` / `[COUNTEREXAMPLE]`：针对伙伴方案提出的竞态条件、边界反例或缺陷。
    Counterexample,
    /// `[约定]` / `[CONTRACT]`：双方必须共同遵守的函数签名、类型定义或不变式契约。
    Contract,
    /// `@peer` / `@<伙伴名>`：直接点名向伙伴发起的简短提问或交接说明。
    DirectMention,
}

impl PeerIntentKind {
    /// 返回用于时间线与 Steering 转发的中文标签。
    #[must_use]
    pub const fn zh_label(self) -> &'static str {
        match self {
            Self::Proposal => "方案",
            Self::Counterexample => "反例",
            Self::Contract => "约定",
            Self::DirectMention => "点名沟通",
        }
    }
}

/// 从智能体思考或回复流中提取出的单条结对协作意图。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerIntent {
    /// 意图类别（方案 / 反例 / 约定 / 点名沟通）。
    pub kind: PeerIntentKind,
    /// 去除标记前缀后的精炼正文摘要。
    pub summary: String,
    /// 附带或从文本中解析出的关联代码位置。
    pub jump_target: Option<JumpLocation>,
}

/// 结对伙伴当前的编辑器协同活动状态（供 Winc 渲染远端光标、半透明行高亮与跟随模式）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PeerActivityKind {
    /// 当前空闲或刚结束回合。
    #[default]
    Idle,
    /// 正在思考、提出方案、质疑反例或敲定约定。
    Thinking,
    /// 正在阅读或检索源码文件（由读类工具活动触发）。
    Reading,
    /// 正在实际修改或写入源码文件（由写类工具活动或 CRDT 同步跨度触发）。
    Editing,
}

/// 单个结对伙伴在 `dev-worktree/` 合并坐标系中的实时在场状态。
///
/// 专供编辑器渲染双 Agent 实时协同效果：彩色远端光标 + 悬浮名牌胶囊、半透明编辑/聚焦行跨度、
/// 装订线色条、滚动条标记点以及顶部栏点击跟随模式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerPresence {
    /// 所属结对伙伴（`AgentA` 或 `AgentB`）。
    pub peer: PairPeer,
    /// 伙伴展示名称。
    pub label: String,
    /// 当前活跃文件相对于 `dev-worktree/` 根目录的路径。
    pub active_file: Option<PathBuf>,
    /// 合并后 `dev-worktree` 文本中的 1-based 光标位置 `(line, col)`。
    pub caret: Option<(usize, usize)>,
    /// 合并后 `dev-worktree` 文本中的 1-based 活跃/编辑行范围 `(start_line, end_line)`（闭区间）。
    pub active_lines: Option<(usize, usize)>,
    /// 当前活动类别（空闲 / 思考 / 阅读 / 编辑）。
    pub activity_kind: PeerActivityKind,
}

impl PeerPresence {
    /// 创建指定伙伴的初始空闲在场状态。
    #[must_use]
    pub fn idle(peer: PairPeer, label: impl Into<String>) -> Self {
        Self {
            peer,
            label: label.into(),
            active_file: None,
            caret: None,
            active_lines: None,
            activity_kind: PeerActivityKind::Idle,
        }
    }
}

/// 单条轨道活动快照（每个伙伴在每条轨道上均可独立并发活跃）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackActivity {
    /// 产生该活动的结对伙伴。
    pub peer: PairPeer,
    /// 当前活动的简短摘要。
    pub summary: String,
    /// 关联的文件相对路径（编辑轨通常非空）。
    pub rel_path: Option<PathBuf>,
    /// 关联的 1-based 行号。
    pub line: Option<usize>,
    /// 若属于思考主导轨，记录最近的交互意图分类。
    pub intent: Option<PeerIntentKind>,
    /// 该伙伴在该轨道上当前是否仍处于活跃状态。
    pub active: bool,
}

/// 双轨并行实时状态：同时跟踪「思考主导」与「实际编辑活动」。
///
/// 两位伙伴可以同时出现在 `thought_track` 和 `edit_track` 中，互不互斥。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DualTrackState {
    /// 思考主导轨：谁在提出方案、质疑反例或修订约定。
    pub thought_track: Vec<TrackActivity>,
    /// 实际编辑活动轨：谁正在修改哪份代码文件。
    pub edit_track: Vec<TrackActivity>,
}

impl DualTrackState {
    /// 查询指定伙伴在思考主导轨上的最新状态。
    #[must_use]
    pub fn thought_for(&self, peer: PairPeer) -> Option<&TrackActivity> {
        self.thought_track.iter().find(|a| a.peer == peer)
    }

    /// 查询指定伙伴在实际编辑活动轨上的最新状态。
    #[must_use]
    pub fn edit_for(&self, peer: PairPeer) -> Option<&TrackActivity> {
        self.edit_track.iter().find(|a| a.peer == peer)
    }

    /// 返回当前在思考主导轨上处于活跃状态的所有伙伴。
    #[must_use]
    pub fn active_thinkers(&self) -> Vec<PairPeer> {
        self.thought_track
            .iter()
            .filter(|a| a.active)
            .map(|a| a.peer)
            .collect()
    }

    /// 返回当前在实际编辑活动轨上处于活跃状态的所有伙伴。
    #[must_use]
    pub fn active_editors(&self) -> Vec<PairPeer> {
        self.edit_track
            .iter()
            .filter(|a| a.active)
            .map(|a| a.peer)
            .collect()
    }

    /// 更新或插入指定伙伴在思考主导轨上的状态。
    fn upsert_thought(
        &mut self,
        peer: PairPeer,
        summary: String,
        intent: Option<PeerIntentKind>,
        jump: Option<&JumpLocation>,
        active: bool,
    ) {
        let rel_path = jump.map(|j| j.rel_path.clone());
        let line = jump.map(|j| j.line);
        if let Some(slot) = self.thought_track.iter_mut().find(|a| a.peer == peer) {
            slot.summary = summary;
            if rel_path.is_some() {
                slot.rel_path = rel_path;
                slot.line = line;
            }
            if intent.is_some() {
                slot.intent = intent;
            }
            slot.active = active;
        } else {
            self.thought_track.push(TrackActivity {
                peer,
                summary,
                rel_path,
                line,
                intent,
                active,
            });
        }
    }

    /// 更新或插入指定伙伴在实际编辑活动轨上的状态。
    fn upsert_edit(
        &mut self,
        peer: PairPeer,
        summary: String,
        rel_path: PathBuf,
        line: Option<usize>,
        active: bool,
    ) {
        if let Some(slot) = self.edit_track.iter_mut().find(|a| a.peer == peer) {
            slot.summary = summary;
            slot.rel_path = Some(rel_path);
            slot.line = line;
            slot.active = active;
        } else {
            self.edit_track.push(TrackActivity {
                peer,
                summary,
                rel_path: Some(rel_path),
                line,
                intent: None,
                active,
            });
        }
    }

    /// 将指定伙伴在两条轨道上的活跃状态置为非活跃（回合结束时调用）。
    fn mark_idle(&mut self, peer: PairPeer) {
        if let Some(slot) = self.thought_track.iter_mut().find(|a| a.peer == peer) {
            slot.active = false;
        }
        if let Some(slot) = self.edit_track.iter_mut().find(|a| a.peer == peer) {
            slot.active = false;
        }
    }
}

/// 时间线条目的发起者分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineActor {
    /// 人类用户。
    User,
    /// 结对伙伴（Agent A 或 Agent B）。
    Peer(PairPeer),
    /// 协调器 / 同步引擎系统事件。
    System,
}

/// 统一时间线条目的事件类别。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimelineEventKind {
    /// 用户初始需求或常规补充提示。
    UserPrompt,
    /// 用户框选代码片段后发送的补充指示。
    SelectionSupplement {
        /// 选区起止行号（1-based，含两端）。
        line_range: (usize, usize),
        /// 选区补充的目标伙伴。
        target: TargetPeer,
    },
    /// 智能体的思考主导更新（可能携带结构化意图分类）。
    ThoughtUpdate {
        /// 若识别出结构化标记，则附带意图类别。
        intent: Option<PeerIntentKind>,
    },
    /// 协调器通过非打断式 Steering 向对端转发了结构化结对意图。
    PeerSteerRelayed {
        /// 发起该意图的伙伴。
        from: PairPeer,
        /// 接收 Steering 转发的目标伙伴。
        to: PairPeer,
        /// 被转发的意图类别。
        intent: PeerIntentKind,
    },
    /// 防乒乓保护抑制了冗余或超预算的对端转发。
    RelaySuppressed {
        /// 原计划发出转发的伙伴。
        from: PairPeer,
        /// 抑制原因说明。
        reason: String,
    },
    /// 智能体在副本中实际写入或修改了源码文件（并已交由 CRDT 同步）。
    CodeEdit {
        /// 被编辑文件的相对路径。
        rel_path: PathBuf,
    },
    /// 工具调用活动记录。
    ToolCall {
        /// 工具调用标题。
        title: String,
        /// 是否已完成。
        finished: bool,
    },
    /// 智能体回合结束。
    TurnFinished {
        /// 结束原因。
        stop_reason: String,
    },
    /// 错误事件。
    Error,
}

/// 统一按时间序排列的双轨时间线条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineEntry {
    /// 单调递增的时间线序号（从 `1` 开始）。
    pub seq: u64,
    /// Unix 毫秒时间戳。
    pub timestamp_ms: u64,
    /// 该条目归属的轨道（思考主导或实际编辑活动）。
    pub track: TrackKind,
    /// 发起者。
    pub actor: TimelineActor,
    /// 事件详情分类。
    pub kind: TimelineEventKind,
    /// 面向时间线展示的简明正文。
    pub content: String,
    /// 点击该条目后可在 `dev-worktree/` 中跳转的代码位置。
    pub jump_target: Option<JumpLocation>,
}

/// 用户在编辑器中框选的代码上下文，用于 [`PairSession::send_selection_supplement`]。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionContext {
    /// 相对工作区根目录的文件路径。
    pub rel_path: PathBuf,
    /// 选区起始行号（1-based）。
    pub start_line: usize,
    /// 选区结束行号（1-based）。
    pub end_line: usize,
    /// 用户选中的源码文本片段。
    pub selected_text: String,
}

/// 选择性 Steering 转发与防乒乓收敛保护策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelayPolicy {
    /// 在没有任何实质代码编辑或用户新指令介入的前提下，允许连续发生的伙伴间转发上限。
    ///
    /// 超过该阈值后协调器会暂停自动转发，促使双方落盘改码或自然收敛，防止无限嘴炮乒乓。
    pub max_consecutive_relays_without_edit: usize,
    /// 单个智能体回合内最多允许向对端触发的 Steering 转发条数，避免单回合刷屏。
    pub max_relays_per_turn: usize,
    /// 是否启用语义归一化去重（忽略重复提案以及复述对端刚发来的相同约定）。
    pub deduplicate_intents: bool,
    /// 是否自动过滤仅有“收到/OK/LGTM”之类空客套的 `@peer` 发言。
    pub suppress_empty_acks: bool,
}

impl Default for RelayPolicy {
    fn default() -> Self {
        Self {
            max_consecutive_relays_without_edit: 6,
            max_relays_per_turn: 4,
            deduplicate_intents: true,
            suppress_empty_acks: true,
        }
    }
}

/// 结对会话的创建配置。
#[derive(Debug, Clone)]
pub struct PairSessionConfig {
    /// 用户下发的结对开发需求描述。
    pub requirement: String,
    /// Agent A 的展示名称（默认 `"Agent A"`）。
    pub agent_a_label: String,
    /// Agent B 的展示名称（默认 `"Agent B"`）。
    pub agent_b_label: String,
    /// 结束阶段默认运行的验证测试命令（可选）。
    pub test_command: Option<String>,
    /// 验证测试命令超时上限（默认 [`DEFAULT_VERIFY_TIMEOUT`]）。
    pub verify_timeout: Duration,
    /// 选择性 Steering 转发与防乒乓保护策略。
    pub relay_policy: RelayPolicy,
}

impl PairSessionConfig {
    /// 以给定需求创建带有合理默认参数的 [`PairSessionConfig`]。
    #[must_use]
    pub fn new(requirement: impl Into<String>) -> Self {
        Self {
            requirement: requirement.into(),
            agent_a_label: PairPeer::AgentA.default_label().to_owned(),
            agent_b_label: PairPeer::AgentB.default_label().to_owned(),
            test_command: None,
            verify_timeout: DEFAULT_VERIFY_TIMEOUT,
            relay_policy: RelayPolicy::default(),
        }
    }
}

/// 结对会话生命周期状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairSessionState {
    /// 双方正在实时结对协作开发中。
    Active,
    /// 正在收尾排空事件与 CRDT 同步。
    Finishing,
    /// 已完成收尾验证，等待用户决定交付分支或继续开发。
    ReadyForDelivery,
}

impl PairSessionState {
    /// 返回状态标识字符串，用于错误提示。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Finishing => "Finishing",
            Self::ReadyForDelivery => "ReadyForDelivery",
        }
    }
}

/// 单次 [`PairSession::poll`] 推进后的统计摘要。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PollReport {
    /// 本次拉取并处理的智能体事件数。
    pub events_processed: usize,
    /// 本次经 CRDT 成功同步的文件次数。
    pub files_synced: usize,
    /// 本次通过 Steering 转发给对端伙伴的结构化意图数。
    pub steers_relayed: usize,
    /// 本次被防乒乓保护抑制的转发数。
    pub suppressed_relays: usize,
    /// 本次同步或删除操作实际更新了 `dev-worktree/` 的相对文件路径列表（已去重），
    /// 包括通过 `notify` 文件监视器直接落盘同步的文件，供编辑器即时重读已打开缓冲区。
    pub synced_dev_files: Vec<PathBuf>,
    /// 本次实时文件监视器轮询期间遇到的非致命同步/扫描错误（失败路径已自动保留待后续重试，
    /// 不会阻断本轮其余文件同步或智能体事件轮询）。
    pub watcher_errors: Vec<String>,
}

/// 每个伙伴的流式缓冲与防乒乓局部状态。
#[derive(Debug, Default)]
struct PeerRuntime {
    label: String,
    line_buffer: String,
    relays_this_turn: usize,
    last_jump: Option<JumpLocation>,
    received_fingerprints: VecDeque<u64>,
}

/// 实时双智能体结对编程会话协调器。
///
/// 持有 [`PairSandbox`]、[`SyncEngine`]、两位平等的 [`PairAgent`]、双轨实时状态
/// [`DualTrackState`] 以及统一时间线 `Vec<TimelineEntry>`，完整管理
/// `Active -> request_finish() -> DeliveryPreview -> resume_development() | deliver_branch()`
/// 的端到端生命周期。
pub struct PairSession {
    sandbox: PairSandbox,
    sync_engine: SyncEngine,
    agent_a: Box<dyn PairAgent>,
    agent_b: Box<dyn PairAgent>,
    config: PairSessionConfig,
    state: PairSessionState,
    dual_track: DualTrackState,
    timeline: Vec<TimelineEntry>,
    next_seq: u64,
    runtime_a: PeerRuntime,
    runtime_b: PeerRuntime,
    presence_a: PeerPresence,
    presence_b: PeerPresence,
    relayed_fingerprints: HashSet<(PairPeer, PeerIntentKind, u64)>,
    consecutive_relays_without_edit: usize,
    total_suppressed_relays: usize,
    last_preview: Option<DeliveryPreview>,
    last_finish_synced_dev_files: Vec<PathBuf>,
}

impl PairSession {
    /// 启动一次新的双智能体实时结对会话。
    ///
    /// 初始化三向 [`SyncEngine`]，向 Agent A 与 Agent B 分别发送包含实时 CRDT 协作协议与
    /// 结构化标记约定（`[方案]`、`[反例]`、`[约定]`、`@peer`）的开场引导提示词，并进入
    /// [`PairSessionState::Active`] 状态。
    ///
    /// # Errors
    ///
    /// 当同步引擎初始化失败或任一智能体首轮 `prompt` 发送失败时返回 [`PairError`]。
    pub fn start(
        sandbox: PairSandbox,
        mut agent_a: Box<dyn PairAgent>,
        mut agent_b: Box<dyn PairAgent>,
        config: PairSessionConfig,
    ) -> Result<Self, PairError> {
        let sync_engine = SyncEngine::new(&sandbox)?;

        let prompt_a = build_initial_framing_prompt(
            PairPeer::AgentA,
            &config.agent_a_label,
            &config.agent_b_label,
            &config.requirement,
            sandbox.agent_a_dir(),
        );
        let prompt_b = build_initial_framing_prompt(
            PairPeer::AgentB,
            &config.agent_b_label,
            &config.agent_a_label,
            &config.requirement,
            sandbox.agent_b_dir(),
        );

        agent_a.prompt(&prompt_a)?;
        agent_b.prompt(&prompt_b)?;

        let mut session = Self {
            sandbox,
            sync_engine,
            agent_a,
            agent_b,
            runtime_a: PeerRuntime {
                label: config.agent_a_label.clone(),
                ..PeerRuntime::default()
            },
            runtime_b: PeerRuntime {
                label: config.agent_b_label.clone(),
                ..PeerRuntime::default()
            },
            presence_a: PeerPresence::idle(PairPeer::AgentA, config.agent_a_label.clone()),
            presence_b: PeerPresence::idle(PairPeer::AgentB, config.agent_b_label.clone()),
            config,
            state: PairSessionState::Active,
            dual_track: DualTrackState::default(),
            timeline: Vec::new(),
            next_seq: 1,
            relayed_fingerprints: HashSet::new(),
            consecutive_relays_without_edit: 0,
            total_suppressed_relays: 0,
            last_preview: None,
            last_finish_synced_dev_files: Vec::new(),
        };

        let req_text = session.config.requirement.clone();
        session.push_timeline(
            TrackKind::Thought,
            TimelineActor::User,
            TimelineEventKind::UserPrompt,
            req_text,
            None,
        );

        Ok(session)
    }

    /// 返回当前会话状态。
    #[must_use]
    pub const fn state(&self) -> PairSessionState {
        self.state
    }

    /// 返回关联的三目录沙盒只读引用。
    #[must_use]
    pub const fn sandbox(&self) -> &PairSandbox {
        &self.sandbox
    }

    /// 返回三向同步引擎只读引用。
    #[must_use]
    pub const fn sync_engine(&self) -> &SyncEngine {
        &self.sync_engine
    }

    /// 返回三向同步引擎可变引用（例如用于启用 `start_watcher`）。
    pub fn sync_engine_mut(&mut self) -> &mut SyncEngine {
        &mut self.sync_engine
    }

    /// 返回当前双轨实时状态快照（思考主导轨 + 实际编辑活动轨）。
    #[must_use]
    pub const fn dual_track(&self) -> &DualTrackState {
        &self.dual_track
    }

    /// 返回指定伙伴在 `dev-worktree/` 合并坐标系中的实时协同在场状态 [`PeerPresence`]。
    #[must_use]
    pub const fn peer_presence(&self, peer: PairPeer) -> &PeerPresence {
        match peer {
            PairPeer::AgentA => &self.presence_a,
            PairPeer::AgentB => &self.presence_b,
        }
    }

    /// 同时返回 Agent A 与 Agent B 的实时协同在场状态引用数组，供编辑器渲染器一次遍历绘制。
    #[must_use]
    pub const fn all_peer_presences(&self) -> [&PeerPresence; 2] {
        [&self.presence_a, &self.presence_b]
    }

    /// 返回按时间顺序排列的统一时间线条目切片。
    #[must_use]
    pub fn timeline(&self) -> &[TimelineEntry] {
        &self.timeline
    }

    /// 返回最近一次 [`Self::request_finish`] 生成的交付验证预览。
    #[must_use]
    pub const fn delivery_preview(&self) -> Option<&DeliveryPreview> {
        self.last_preview.as_ref()
    }

    /// 返回会话全程被防乒乓保护拦截的累计转发次数。
    #[must_use]
    pub const fn suppressed_relay_count(&self) -> usize {
        self.total_suppressed_relays
    }

    /// 将时间线条目的 [`JumpLocation`] 解析为 `dev-worktree/` 下的绝对文件路径。
    #[must_use]
    pub fn resolve_jump_path(&self, jump: &JumpLocation) -> PathBuf {
        jump.resolve_in_dev(&self.sandbox)
    }

    /// 轮询拉取两位伙伴的事件以及文件监视器变更，实时驱动 CRDT 同步、双轨状态更新与选择性 Steering 转发。
    ///
    /// # Errors
    ///
    /// 当文件同步或向对端发送 Steering 引导失败时返回 [`PairError`]。
    pub fn poll(&mut self) -> Result<PollReport, PairError> {
        let mut report = PollReport::default();

        // 1. 先消费实时文件监视器事件（如已启用）；单路径错误随报告一并上报，不阻断后续智能体轮询。
        let watcher_batch = self.sync_engine.poll_watcher_batch();
        for (rel, outcome) in watcher_batch.outcomes {
            self.record_sync_outcome(None, &rel, outcome, &mut report);
        }
        for err in watcher_batch.errors {
            report.watcher_errors.push(err.to_string());
        }

        // 2. 交替排空 Agent A 与 Agent B 的事件流，保持双轨响应公平。
        loop {
            let ev_a = self.agent_a.try_recv();
            let ev_b = self.agent_b.try_recv();
            if ev_a.is_none() && ev_b.is_none() {
                break;
            }
            if let Some(ev) = ev_a {
                report.events_processed += 1;
                self.handle_agent_event(PairPeer::AgentA, ev, &mut report)?;
            }
            if let Some(ev) = ev_b {
                report.events_processed += 1;
                self.handle_agent_event(PairPeer::AgentB, ev, &mut report)?;
            }
        }

        Ok(report)
    }

    /// 向指定伙伴（或双方）发送常规用户补充指令，并重置防乒乓无编辑计数。
    ///
    /// 若目标伙伴正在回合中，则以非打断式 `steer(..., false)` 注入；否则复用同一会话发起 `prompt`。
    ///
    /// # Errors
    ///
    /// 当会话不处于 [`PairSessionState::Active`] 或目标智能体投递失败时返回 [`PairError`]。
    pub fn send_user_prompt(
        &mut self,
        instruction: &str,
        target: TargetPeer,
    ) -> Result<(), PairError> {
        self.ensure_state(PairSessionState::Active)?;
        self.consecutive_relays_without_edit = 0;

        self.dispatch_to_target(target, instruction)?;
        self.push_timeline(
            TrackKind::Thought,
            TimelineActor::User,
            TimelineEventKind::UserPrompt,
            instruction.to_owned(),
            None,
        );
        Ok(())
    }

    /// 将用户在编辑器中框选的代码片段与补充指令发送给指定伙伴（或双方）。
    ///
    /// 会在统一时间线中记录携带 [`JumpLocation`] 的补充条目，方便后续点击直跳 `dev-worktree/`。
    ///
    /// # Errors
    ///
    /// 当会话不处于 [`PairSessionState::Active`]、选区路径越界或智能体投递失败时返回 [`PairError`]。
    pub fn send_selection_supplement(
        &mut self,
        selection: SelectionContext,
        instruction: &str,
        target: TargetPeer,
    ) -> Result<(), PairError> {
        self.ensure_state(PairSessionState::Active)?;
        let rel = normalize_rel_path(&selection.rel_path)?;
        self.consecutive_relays_without_edit = 0;

        let formatted = format!(
            "[用户代码选区补充]\n文件：{rel_display}（第 {start}-{end} 行）\n```\n{code}\n```\n补充要求：{instruction}\n\n请围绕该选区开展协作；若提出方案/反例/接口约定，请使用 `[方案]`、`[反例]`、`[约定]` 简明同步给结对伙伴。",
            rel_display = display_rel_path(&rel),
            start = selection.start_line,
            end = selection.end_line,
            code = selection.selected_text,
        );

        self.dispatch_to_target(target, &formatted)?;

        let jump = JumpLocation {
            rel_path: rel,
            line: selection.start_line.max(1),
        };
        self.push_timeline(
            TrackKind::Thought,
            TimelineActor::User,
            TimelineEventKind::SelectionSupplement {
                line_range: (selection.start_line, selection.end_line),
                target,
            },
            instruction.to_owned(),
            Some(jump),
        );
        Ok(())
    }

    /// 请求结束结对开发并进入验证交付预览阶段。
    ///
    /// 执行顺序：
    /// 1. 切换至 `Finishing`，取消仍在运行的回合以暂停新编辑；
    /// 2. 排空所有待处理事件并调用 [`SyncEngine::flush_and_check_converged`] 确保三目录通过
    ///    RGA CRDT 一致收敛；
    /// 3. 在 `dev-worktree/` 运行可选验证测试命令并生成 [`DeliveryPreview`]，进入
    ///    [`PairSessionState::ReadyForDelivery`]。
    ///
    /// 取出最近一次 [`Self::request_finish`] 期间实际同步写入或删除 `dev-worktree/` 的相对文件路径列表。
    pub fn take_finish_synced_dev_files(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.last_finish_synced_dev_files)
    }

    /// # Errors
    ///
    /// 当会话状态不合法、三目录尚未收敛或验证命令/Git 差异收集失败时返回 [`PairError`]。
    pub fn request_finish(
        &mut self,
        test_command: Option<&str>,
    ) -> Result<DeliveryPreview, PairError> {
        if self.state != PairSessionState::Active
            && self.state != PairSessionState::ReadyForDelivery
        {
            return Err(PairError::InvalidSessionState {
                expected: "Active 或 ReadyForDelivery",
                actual: self.state.as_str(),
            });
        }
        let restore_state =
            if self.state == PairSessionState::ReadyForDelivery && self.last_preview.is_some() {
                PairSessionState::ReadyForDelivery
            } else {
                PairSessionState::Active
            };
        self.state = PairSessionState::Finishing;
        self.last_finish_synced_dev_files.clear();

        if self.agent_a.is_turn_active() {
            let _ = self.agent_a.cancel();
        }
        if self.agent_b.is_turn_active() {
            let _ = self.agent_b.cancel();
        }

        let poll_report = match self.poll() {
            Ok(report) => report,
            Err(err) => {
                self.state = restore_state;
                return Err(err);
            }
        };
        for rel in poll_report.synced_dev_files {
            if !self.last_finish_synced_dev_files.contains(&rel) {
                self.last_finish_synced_dev_files.push(rel);
            }
        }

        let (converged, flush_dev_files) =
            match self.sync_engine.flush_and_check_converged_with_dev_paths() {
                Ok(res) => res,
                Err(err) => {
                    self.state = restore_state;
                    return Err(err);
                }
            };
        for rel in flush_dev_files {
            if !self.last_finish_synced_dev_files.contains(&rel) {
                self.last_finish_synced_dev_files.push(rel);
            }
        }
        if !converged {
            self.state = restore_state;
            return Err(PairError::WatchError(
                "三目录尚未完全收敛，请检查磁盘锁定或重试结束流程".to_owned(),
            ));
        }

        let effective_cmd = test_command.or(self.config.test_command.as_deref());
        let preview = match self
            .sandbox
            .verify_with_timeout(effective_cmd, self.config.verify_timeout)
        {
            Ok(p) => p,
            Err(err) => {
                self.state = restore_state;
                return Err(err);
            }
        };

        self.last_preview = Some(preview.clone());
        self.state = PairSessionState::ReadyForDelivery;
        Ok(preview)
    }

    /// 从验证预览阶段返回继续结对开发，并可选向两位伙伴下发额外修改指示。
    ///
    /// # Errors
    ///
    /// 当当前状态不允许恢复或向智能体发送额外提示词失败时返回 [`PairError`]。
    pub fn resume_development(&mut self, extra_prompt: Option<&str>) -> Result<(), PairError> {
        if self.state != PairSessionState::ReadyForDelivery
            && self.state != PairSessionState::Active
        {
            return Err(PairError::InvalidSessionState {
                expected: "ReadyForDelivery 或 Active",
                actual: self.state.as_str(),
            });
        }
        self.state = PairSessionState::Active;
        self.last_preview = None;
        self.consecutive_relays_without_edit = 0;

        if let Some(text) = extra_prompt
            && !text.trim().is_empty()
        {
            self.send_user_prompt(text, TargetPeer::Both)?;
        }
        Ok(())
    }

    /// 将已验证收敛的 `dev-worktree/` 改动作为单个提交交付到主仓库目标本地分支，并清理沙盒。
    ///
    /// 调用前必须先完成 [`Self::request_finish`] 进入 [`PairSessionState::ReadyForDelivery`]。
    /// 仅在主仓库目标分支创建成功后才停止文件监视器、同步关闭两个智能体并执行尽力而为清理，
    /// 绝不因目录锁占用而将已成功的分支交付报错。
    ///
    /// # Errors
    ///
    /// 当会话尚未进入 [`PairSessionState::ReadyForDelivery`] 或 Git 交付失败时返回 [`PairError`]。
    pub fn deliver_branch(mut self, commit_message: &str) -> Result<DeliveredBranch, PairError> {
        self.try_deliver_branch_with_options(None, commit_message, false)
    }

    /// 借用式交付本地单提交分支：失败时保留活跃会话、智能体、沙盒目录与文件监视器，支持修改提交信息
    /// 或目标分支名重试，或调用 [`Self::resume_development`] 继续开发。
    ///
    /// 一旦目标分支在主仓库中创建成功，会先停止文件监视器并同步调用 `agent_a.shutdown()` 与
    /// `agent_b.shutdown()`，再执行尽力而为沙盒清理，绝不因目录锁占用而返回 `Err`。
    ///
    /// # Errors
    ///
    /// 当会话尚未进入 [`PairSessionState::ReadyForDelivery`] 或 Git 交付失败时返回 [`PairError`]。
    pub fn try_deliver_branch(
        &mut self,
        commit_message: &str,
    ) -> Result<DeliveredBranch, PairError> {
        self.try_deliver_branch_with_options(None, commit_message, false)
    }

    /// 带选项的借用式原子分支交付：
    /// 1. 校验会话处于 [`PairSessionState::ReadyForDelivery`]；
    /// 2. 先仅执行 Git 提交与 `git branch` 创建（支持 `target_branch` 临时改名与幂等提交复用/修订）；
    ///    若 Git 步骤失败，文件监视器与双方智能体均保持完好，可直接改名重试或恢复开发；
    /// 3. 仅在 `git branch` 成功后依次停止文件监视器、同步关闭两个智能体（[`PairAgent::shutdown`]），
    ///    再调用 [`PairSandbox::retire_and_cleanup_best_effort`]（当 `keep_dev_worktree` 为 `true` 时
    ///    原样保留 `dev-worktree/` 并写入 `.winc-pair-retired` 墓碑供后续延迟回收），永不因清理失败报错。
    ///
    /// # Errors
    ///
    /// 当会话尚未进入 [`PairSessionState::ReadyForDelivery`]、目标分支非法/已存在、相对基线无改动或
    /// Git 执行失败时返回 [`PairError`]。
    pub fn try_deliver_branch_with_options(
        &mut self,
        target_branch: Option<&str>,
        commit_message: &str,
        keep_dev_worktree: bool,
    ) -> Result<DeliveredBranch, PairError> {
        self.ensure_state(PairSessionState::ReadyForDelivery)?;
        let delivered = self
            .sandbox
            .deliver_git_branch_only(target_branch, commit_message)?;
        self.sync_engine.stop_watcher();
        self.agent_a.shutdown();
        self.agent_b.shutdown();
        self.sandbox
            .retire_and_cleanup_best_effort(keep_dev_worktree);
        Ok(delivered)
    }

    /// 取消结对会话，先中止并同步关闭双方智能体与文件监视器，再尽力退役清理三目录沙盒。
    ///
    /// # Errors
    ///
    /// 为保持调用方兼容性保留 `Result` 返回类型；退役清理采用非致命尽力而为策略，始终返回 `Ok(())`。
    pub fn cancel(self) -> Result<(), PairError> {
        self.cancel_with_options(false)
    }

    /// 带选项取消结对会话：先取消回合、停止文件监视器并同步关闭双方智能体，再按
    /// `keep_dev_worktree` 执行尽力而为退役清理。
    ///
    /// 当 `keep_dev_worktree` 为 `true` 时，保留 `dev-worktree/` 不动以免破坏已打开的编辑器标签页，
    /// 并写入 `.winc-pair-retired` 墓碑供 [`PairSandbox::sweep_retired_sandboxes`] 稍后回收。
    ///
    /// # Errors
    ///
    /// 为保持调用方兼容性保留 `Result` 返回类型；退役清理采用非致命尽力而为策略，始终返回 `Ok(())`。
    pub fn cancel_with_options(mut self, keep_dev_worktree: bool) -> Result<(), PairError> {
        let _ = self.agent_a.cancel();
        let _ = self.agent_b.cancel();
        self.sync_engine.stop_watcher();
        self.agent_a.shutdown();
        self.agent_b.shutdown();
        self.sandbox
            .retire_and_cleanup_best_effort(keep_dev_worktree);
        Ok(())
    }

    /// 校验会话处于指定状态。
    fn ensure_state(&self, expected: PairSessionState) -> Result<(), PairError> {
        if self.state != expected {
            return Err(PairError::InvalidSessionState {
                expected: expected.as_str(),
                actual: self.state.as_str(),
            });
        }
        Ok(())
    }

    /// 向单个或双方智能体投递用户消息（回合活跃时用非打断 `steer`，空闲时用 `prompt`）。
    fn dispatch_to_target(&mut self, target: TargetPeer, message: &str) -> Result<(), PairError> {
        let peers: &[PairPeer] = match target {
            TargetPeer::AgentA => &[PairPeer::AgentA],
            TargetPeer::AgentB => &[PairPeer::AgentB],
            TargetPeer::Both => &[PairPeer::AgentA, PairPeer::AgentB],
        };
        for &peer in peers {
            let agent = self.agent_mut(peer);
            if agent.is_turn_active() {
                agent.steer(message, false)?;
            } else {
                agent.prompt(message)?;
            }
        }
        Ok(())
    }

    /// 处理来自单个伙伴的一条 [`PairAgentEvent`]。
    fn handle_agent_event(
        &mut self,
        peer: PairPeer,
        event: PairAgentEvent,
        report: &mut PollReport,
    ) -> Result<(), PairError> {
        match event {
            PairAgentEvent::Ready { label, .. } => {
                if !label.trim().is_empty() {
                    self.runtime_mut(peer).label = label.clone();
                    self.presence_mut(peer).label = label;
                }
            }
            PairAgentEvent::ThoughtChunk(chunk) | PairAgentEvent::MessageChunk(chunk) => {
                self.presence_mut(peer).activity_kind = PeerActivityKind::Thinking;
                self.ingest_text_chunk(peer, &chunk, report)?;
            }
            PairAgentEvent::ToolActivity {
                title,
                finished,
                file_locations,
                ..
            } => {
                let activity_kind = classify_tool_activity(&title);
                let mut first_jump = None;
                let mut primary_file: Option<PathBuf> = None;
                let mut line_bounds: Option<(usize, usize)> = None;
                for (path, line) in file_locations {
                    if let Some(rel) = self.to_rel_path_for_peer(peer, &path) {
                        let line_num = line.unwrap_or(1).max(1);
                        let jump = JumpLocation {
                            rel_path: rel.clone(),
                            line: line_num,
                        };
                        if first_jump.is_none() {
                            first_jump = Some(jump.clone());
                            primary_file = Some(rel.clone());
                            line_bounds = Some((line_num, line_num));
                        } else if primary_file.as_ref() == Some(&rel)
                            && let Some((lo, hi)) = line_bounds
                        {
                            line_bounds = Some((lo.min(line_num), hi.max(line_num)));
                        }
                        self.runtime_mut(peer).last_jump = Some(jump);
                        self.dual_track.upsert_edit(
                            peer,
                            title.clone(),
                            rel.clone(),
                            line,
                            !finished,
                        );
                        if finished {
                            let outcome =
                                self.sync_engine.sync_file_from(peer.replica_site(), &rel)?;
                            self.record_sync_outcome(Some(peer), &rel, outcome, report);
                        }
                    }
                }
                if let Some(rel) = primary_file {
                    let presence = self.presence_mut(peer);
                    presence.active_file = Some(rel);
                    if let Some((lo, hi)) = line_bounds {
                        // 若 finished 阶段已通过 CRDT `edit_spans` 写入了更精确的列号，则仅在未覆盖或读操作时更新。
                        if !finished || activity_kind == PeerActivityKind::Reading {
                            presence.caret = Some((lo, 1));
                            presence.active_lines = Some((lo, hi));
                        }
                    }
                    presence.activity_kind = activity_kind;
                }
                self.push_timeline(
                    TrackKind::Edit,
                    TimelineActor::Peer(peer),
                    TimelineEventKind::ToolCall {
                        title: title.clone(),
                        finished,
                    },
                    title,
                    first_jump,
                );
            }
            PairAgentEvent::FileWritten(path) => {
                if let Some(rel) = self.to_rel_path_for_peer(peer, &path) {
                    // 实质代码编辑重置连续无编辑乒乓计数，日常编辑经 CRDT 静默同步，不发 Steering 噪声。
                    self.consecutive_relays_without_edit = 0;
                    let line = self
                        .runtime(peer)
                        .last_jump
                        .as_ref()
                        .filter(|j| j.rel_path == rel)
                        .map_or(1, |j| j.line);
                    let jump = JumpLocation {
                        rel_path: rel.clone(),
                        line,
                    };
                    self.runtime_mut(peer).last_jump = Some(jump.clone());
                    {
                        let presence = self.presence_mut(peer);
                        presence.active_file = Some(rel.clone());
                        presence.activity_kind = PeerActivityKind::Editing;
                        if presence.caret.is_none() {
                            presence.caret = Some((line, 1));
                            presence.active_lines = Some((line, line));
                        }
                    }
                    self.dual_track.upsert_edit(
                        peer,
                        format!("正在编辑 {}", display_rel_path(&rel)),
                        rel.clone(),
                        Some(line),
                        true,
                    );
                    self.push_timeline(
                        TrackKind::Edit,
                        TimelineActor::Peer(peer),
                        TimelineEventKind::CodeEdit {
                            rel_path: rel.clone(),
                        },
                        format!("修改了 `{}`", display_rel_path(&rel)),
                        Some(jump),
                    );
                    let outcome = self.sync_engine.sync_file_from(peer.replica_site(), &rel)?;
                    self.record_sync_outcome(Some(peer), &rel, outcome, report);
                }
            }
            PairAgentEvent::TurnFinished { stop_reason } => {
                self.flush_line_buffer(peer, report)?;
                self.runtime_mut(peer).relays_this_turn = 0;
                self.dual_track.mark_idle(peer);
                self.presence_mut(peer).activity_kind = PeerActivityKind::Idle;
                self.push_timeline(
                    TrackKind::Thought,
                    TimelineActor::Peer(peer),
                    TimelineEventKind::TurnFinished {
                        stop_reason: stop_reason.clone(),
                    },
                    format!("{} 回合结束（{stop_reason}）", self.peer_label(peer)),
                    None,
                );
            }
            PairAgentEvent::Error(message) => {
                self.dual_track.mark_idle(peer);
                self.presence_mut(peer).activity_kind = PeerActivityKind::Idle;
                self.push_timeline(
                    TrackKind::Thought,
                    TimelineActor::Peer(peer),
                    TimelineEventKind::Error,
                    message,
                    None,
                );
            }
        }
        Ok(())
    }

    /// 缓冲流式思考/回复文本，按完整行切分解析结构化意图并驱动双轨更新与选择性 Steering。
    fn ingest_text_chunk(
        &mut self,
        peer: PairPeer,
        chunk: &str,
        report: &mut PollReport,
    ) -> Result<(), PairError> {
        let mut completed_lines = Vec::new();
        {
            let buf = &mut self.runtime_mut(peer).line_buffer;
            buf.push_str(chunk);
            while let Some(pos) = buf.find('\n') {
                let line = buf[..pos].trim_end_matches('\r').to_owned();
                buf.drain(..=pos);
                if !line.trim().is_empty() {
                    completed_lines.push(line);
                }
            }
        }

        for line in completed_lines {
            self.process_completed_line(peer, &line, report)?;
        }
        Ok(())
    }

    /// 回合结束时冲刷尚未以换行结尾的剩余文本缓冲。
    fn flush_line_buffer(
        &mut self,
        peer: PairPeer,
        report: &mut PollReport,
    ) -> Result<(), PairError> {
        let remaining = {
            let buf = &mut self.runtime_mut(peer).line_buffer;
            let trimmed = buf.trim().to_owned();
            buf.clear();
            trimmed
        };
        if !remaining.is_empty() {
            self.process_completed_line(peer, &remaining, report)?;
        }
        Ok(())
    }

    /// 处理一条完整输出行：更新思考主导轨，提取结构化结对意图，并在通过防乒乓保护后向对端 Steering。
    fn process_completed_line(
        &mut self,
        peer: PairPeer,
        line: &str,
        report: &mut PollReport,
    ) -> Result<(), PairError> {
        let other_label = self.peer_label(peer.other()).to_owned();
        let intents = extract_peer_intents(line, &other_label);
        let fallback_jump = self.runtime(peer).last_jump.clone();

        if intents.is_empty() {
            let summary = truncate_summary(line, 120);
            self.dual_track.upsert_thought(
                peer,
                summary.clone(),
                None,
                fallback_jump.as_ref(),
                true,
            );
            self.push_timeline(
                TrackKind::Thought,
                TimelineActor::Peer(peer),
                TimelineEventKind::ThoughtUpdate { intent: None },
                summary,
                fallback_jump,
            );
            return Ok(());
        }

        for mut intent in intents {
            if intent.jump_target.is_none() {
                intent.jump_target = fallback_jump.clone();
            }
            if let Some(jump) = &intent.jump_target {
                let presence = self.presence_mut(peer);
                presence.active_file = Some(jump.rel_path.clone());
                presence.caret = Some((jump.line, 1));
                presence.active_lines = Some((jump.line, jump.line));
                presence.activity_kind = PeerActivityKind::Thinking;
            }
            self.dual_track.upsert_thought(
                peer,
                intent.summary.clone(),
                Some(intent.kind),
                intent.jump_target.as_ref(),
                true,
            );
            self.push_timeline(
                TrackKind::Thought,
                TimelineActor::Peer(peer),
                TimelineEventKind::ThoughtUpdate {
                    intent: Some(intent.kind),
                },
                format!("[{}] {}", intent.kind.zh_label(), intent.summary),
                intent.jump_target.clone(),
            );

            // 仅在会话处于 Active 状态时向对端转发 Steering。
            if self.state == PairSessionState::Active {
                self.try_relay_intent_to_peer(peer, &intent, report)?;
            }
        }
        Ok(())
    }

    /// 在防乒乓保护约束下将结构化结对意图以非打断式 Steering 转发给对端伙伴。
    fn try_relay_intent_to_peer(
        &mut self,
        from: PairPeer,
        intent: &PeerIntent,
        report: &mut PollReport,
    ) -> Result<(), PairError> {
        let policy = self.config.relay_policy;
        let to = from.other();

        if policy.suppress_empty_acks && is_empty_acknowledgement(&intent.summary) {
            self.record_suppressed(from, "过滤纯客套确认消息以促进收敛", report);
            return Ok(());
        }

        let summary_fp = normalized_text_fingerprint(&intent.summary);
        if policy.deduplicate_intents {
            if self
                .relayed_fingerprints
                .contains(&(from, intent.kind, summary_fp))
            {
                self.record_suppressed(from, "重复意图已去重跳过", report);
                return Ok(());
            }
            if self
                .runtime(from)
                .received_fingerprints
                .contains(&summary_fp)
            {
                self.record_suppressed(from, "避免回声复述对端刚发送的同一内容", report);
                return Ok(());
            }
        }

        if self.runtime(from).relays_this_turn >= policy.max_relays_per_turn {
            self.record_suppressed(from, "已达单回合最大转发次数上限，等待本轮聚焦落盘", report);
            return Ok(());
        }

        if self.consecutive_relays_without_edit >= policy.max_consecutive_relays_without_edit {
            self.record_suppressed(
                from,
                "连续无代码编辑的往复转发达到防乒乓上限，等待实操改码或用户介入",
                report,
            );
            return Ok(());
        }

        let from_label = self.peer_label(from).to_owned();
        let steer_msg = format_peer_steer_message(&from_label, intent);
        self.agent_mut(to).steer(&steer_msg, false)?;

        self.relayed_fingerprints
            .insert((from, intent.kind, summary_fp));
        self.runtime_mut(from).relays_this_turn += 1;
        {
            let target_rt = self.runtime_mut(to);
            target_rt.received_fingerprints.push_back(summary_fp);
            if target_rt.received_fingerprints.len() > 32 {
                let _ = target_rt.received_fingerprints.pop_front();
            }
        }
        self.consecutive_relays_without_edit += 1;
        report.steers_relayed += 1;

        self.push_timeline(
            TrackKind::Thought,
            TimelineActor::System,
            TimelineEventKind::PeerSteerRelayed {
                from,
                to,
                intent: intent.kind,
            },
            format!(
                "已将 {} 的[{}]转发给 {}：{}",
                from_label,
                intent.kind.zh_label(),
                self.peer_label(to),
                intent.summary
            ),
            intent.jump_target.clone(),
        );
        Ok(())
    }

    /// 记录一条防乒乓拦截事件。
    fn record_suppressed(&mut self, from: PairPeer, reason: &str, report: &mut PollReport) {
        report.suppressed_relays += 1;
        self.total_suppressed_relays += 1;
        self.push_timeline(
            TrackKind::Thought,
            TimelineActor::System,
            TimelineEventKind::RelaySuppressed {
                from,
                reason: reason.to_owned(),
            },
            format!(
                "防乒乓保护已抑制 {} 的转发：{reason}",
                self.peer_label(from)
            ),
            None,
        );
    }

    /// 将同步结果更新到统计计数、统一时间线以及 `dev-worktree` 合并坐标系下的 [`PeerPresence`]。
    fn record_sync_outcome(
        &mut self,
        actor_peer: Option<PairPeer>,
        rel: &Path,
        outcome: SyncOutcome,
        report: &mut PollReport,
    ) {
        match outcome {
            SyncOutcome::Synced {
                written_sites,
                edit_spans,
            } => {
                report.files_synced += 1;
                let dev_updated = written_sites.contains(&ReplicaSite::Dev);
                if dev_updated && !report.synced_dev_files.iter().any(|p| p == rel) {
                    report.synced_dev_files.push(rel.to_path_buf());
                }
                self.apply_edit_spans_to_presence(rel, &edit_spans);
                let inferred_peer = actor_peer.or_else(|| {
                    edit_spans.iter().find_map(|s| match s.site {
                        ReplicaSite::AgentA => Some(PairPeer::AgentA),
                        ReplicaSite::AgentB => Some(PairPeer::AgentB),
                        ReplicaSite::Dev => None,
                    })
                });
                let edit_line = inferred_peer.and_then(|peer| {
                    edit_spans
                        .iter()
                        .find(|s| s.site == peer.replica_site())
                        .map(|s| s.active_lines.0)
                });
                if let Some(peer) = inferred_peer {
                    self.dual_track.upsert_edit(
                        peer,
                        format!("已同步 {}", display_rel_path(rel)),
                        rel.to_path_buf(),
                        edit_line,
                        true,
                    );
                }
                // 由文件监视器直接捕获并写回 `dev-worktree/` 的改动（无前置 `FileWritten` 事件），
                // 补充写入一条 `CodeEdit` 时间线记录以便界面展示与跳转。
                if actor_peer.is_none() && dev_updated {
                    self.consecutive_relays_without_edit = 0;
                    let actor = inferred_peer.map_or(TimelineActor::System, TimelineActor::Peer);
                    let jump = JumpLocation {
                        rel_path: rel.to_path_buf(),
                        line: edit_line.unwrap_or(1).max(1),
                    };
                    self.push_timeline(
                        TrackKind::Edit,
                        actor,
                        TimelineEventKind::CodeEdit {
                            rel_path: rel.to_path_buf(),
                        },
                        format!("同步更新 `{}`", display_rel_path(rel)),
                        Some(jump),
                    );
                }
            }
            SyncOutcome::Deleted { deleted_sites } => {
                report.files_synced += 1;
                let dev_deleted = deleted_sites.contains(&ReplicaSite::Dev);
                if dev_deleted && !report.synced_dev_files.iter().any(|p| p == rel) {
                    report.synced_dev_files.push(rel.to_path_buf());
                }
                if let Some(peer) = actor_peer {
                    self.dual_track.upsert_edit(
                        peer,
                        format!("已同步删除 {}", display_rel_path(rel)),
                        rel.to_path_buf(),
                        None,
                        true,
                    );
                } else if dev_deleted {
                    self.consecutive_relays_without_edit = 0;
                    self.push_timeline(
                        TrackKind::Edit,
                        TimelineActor::System,
                        TimelineEventKind::CodeEdit {
                            rel_path: rel.to_path_buf(),
                        },
                        format!("同步删除 `{}`", display_rel_path(rel)),
                        None,
                    );
                }
            }
            SyncOutcome::NoChange | SyncOutcome::EchoSuppressed | SyncOutcome::Skipped => {}
        }
    }

    /// 将智能体上报的绝对路径或相对路径规范化为相对沙盒路径。
    fn to_rel_path_for_peer(&self, peer: PairPeer, raw: &Path) -> Option<PathBuf> {
        let candidate = if raw.is_absolute() {
            let own_root = self.sandbox.replica_dir(peer.replica_site());
            let dev_root = self.sandbox.dev_worktree();
            raw.strip_prefix(own_root)
                .or_else(|_| raw.strip_prefix(dev_root))
                .map(Path::to_path_buf)
                .or_else(|_| {
                    let norm_raw = normalize_path_best_effort(raw);
                    let norm_own = normalize_path_best_effort(own_root);
                    let norm_dev = normalize_path_best_effort(dev_root);
                    norm_raw
                        .strip_prefix(&norm_own)
                        .or_else(|_| norm_raw.strip_prefix(&norm_dev))
                        .map(Path::to_path_buf)
                })
                .ok()?
        } else {
            raw.to_path_buf()
        };
        let norm = normalize_rel_path(&candidate).ok()?;
        (!norm.as_os_str().is_empty()).then_some(norm)
    }

    /// 向统一时间线追加一条带时间戳和序号的新记录。
    fn push_timeline(
        &mut self,
        track: TrackKind,
        actor: TimelineActor,
        kind: TimelineEventKind,
        content: String,
        jump_target: Option<JumpLocation>,
    ) {
        let seq = self.next_seq;
        self.next_seq += 1;
        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        self.timeline.push(TimelineEntry {
            seq,
            timestamp_ms,
            track,
            actor,
            kind,
            content,
            jump_target,
        });
    }

    /// 获取伙伴当前展示名。
    fn peer_label(&self, peer: PairPeer) -> &str {
        &self.runtime(peer).label
    }

    /// 获取伙伴只读运行态。
    const fn runtime(&self, peer: PairPeer) -> &PeerRuntime {
        match peer {
            PairPeer::AgentA => &self.runtime_a,
            PairPeer::AgentB => &self.runtime_b,
        }
    }

    /// 获取伙伴可变运行态。
    fn runtime_mut(&mut self, peer: PairPeer) -> &mut PeerRuntime {
        match peer {
            PairPeer::AgentA => &mut self.runtime_a,
            PairPeer::AgentB => &mut self.runtime_b,
        }
    }

    /// 将 CRDT 合并后的各站点编辑范围映射并写入对应伙伴的 [`PeerPresence`]。
    fn apply_edit_spans_to_presence(&mut self, rel: &Path, edit_spans: &[SiteEditSpan]) {
        for span in edit_spans {
            let peer = match span.site {
                ReplicaSite::AgentA => PairPeer::AgentA,
                ReplicaSite::AgentB => PairPeer::AgentB,
                ReplicaSite::Dev => continue,
            };
            let presence = self.presence_mut(peer);
            presence.active_file = Some(rel.to_path_buf());
            presence.caret = Some(span.caret);
            presence.active_lines = Some(span.active_lines);
            presence.activity_kind = PeerActivityKind::Editing;
            self.runtime_mut(peer).last_jump = Some(JumpLocation {
                rel_path: rel.to_path_buf(),
                line: span.active_lines.0,
            });
        }
    }

    /// 获取伙伴对应的在场状态可变引用。
    fn presence_mut(&mut self, peer: PairPeer) -> &mut PeerPresence {
        match peer {
            PairPeer::AgentA => &mut self.presence_a,
            PairPeer::AgentB => &mut self.presence_b,
        }
    }

    /// 获取伙伴对应的底层智能体可变引用。
    fn agent_mut(&mut self, peer: PairPeer) -> &mut dyn PairAgent {
        match peer {
            PairPeer::AgentA => self.agent_a.as_mut(),
            PairPeer::AgentB => self.agent_b.as_mut(),
        }
    }
}

/// 生成面向平等结对伙伴的开场协作引导提示词。
///
/// 明确告知智能体自身角色、伙伴名称、共享需求、实时序列 CRDT 文件同步机制，以及如何用
/// `[方案]`/`[PROPOSAL]`、`[反例]`/`[COUNTEREXAMPLE]`、`[约定]`/`[CONTRACT]` 和 `@peer`
/// 高效互动并避免无意义乒乓循环。
#[must_use]
pub fn build_initial_framing_prompt(
    peer: PairPeer,
    self_label: &str,
    peer_label: &str,
    requirement: &str,
    workspace_dir: &Path,
) -> String {
    let role_hint = match peer {
        PairPeer::AgentA => {
            "你与伙伴地位完全平等，可主动提出首个拆分方案或核心逻辑实现，并与伙伴实时校准边界条件。"
        }
        PairPeer::AgentB => {
            "你与伙伴地位完全平等，可并行推进互补模块或视图/交互实现，并随时对共享接口提出改进或反例。"
        }
    };
    format!(
        "【双智能体实时结对编程协作指引】\n\
         - 你的身份：{self_label}（工作目录：`{workspace}`）\n\
         - 结对伙伴：{peer_label}（平等编码伙伴，共享同一代码库）\n\
         - 协作定位：{role_hint}\n\
         - 本次共同需求：{requirement}\n\n\
         【实时 CRDT 同步原则】\n\
         1. 你在工作目录中的源码保存会通过纯 Rust 序列 CRDT 毫秒级同步到伙伴目录与 `dev-worktree/`。\n\
         2. 常规代码编辑无需复述或粘贴整份文件；请尽量与伙伴错开函数/区域并行编辑，减少重叠整文件覆写。\n\n\
         【结构化伙伴交互协议（每条单行精炼表达）】\n\
         仅当你的想法会影响伙伴的设计、接口或正确性时，使用以下前缀之一，协调器会自动通过非打断式 Steering 精炼转发给 {peer_label}：\n\
         - `[方案]` 或 `[PROPOSAL]`：提出架构思路、职责拆分或关键状态设计；\n\
         - `[反例]` 或 `[COUNTEREXAMPLE]`：指出竞态条件、边界 Bug 或对伙伴方案的具体反例；\n\
         - `[约定]` 或 `[CONTRACT]`：敲定双方必须共同遵守的函数签名、类型定义或数据不变式；\n\
         - `@peer`（或 `@{peer_label}`）：直接向伙伴发出简短问题或交接提示。\n\n\
         【收敛礼仪（防乒乓循环）】\n\
         - 一旦 `[约定]` 达成共识且你的代码改动已完成，请直接落地代码并结束回合，不要再发“收到/OK/好的”等带标记的纯客套回复。",
        workspace = workspace_dir.display(),
    )
}

/// 构造通过非打断式 Steering 投递给对端伙伴的精炼消息。
#[must_use]
pub fn format_peer_steer_message(from_label: &str, intent: &PeerIntent) -> String {
    let mut msg = format!(
        "[结对伙伴 {from_label} 传来{tag}] {summary}",
        tag = intent.kind.zh_label(),
        summary = intent.summary
    );
    if let Some(jump) = &intent.jump_target {
        msg.push_str(&format!(
            "\n参考位置：{}:{}",
            display_rel_path(&jump.rel_path),
            jump.line
        ));
    }
    msg.push_str(
        "\n提示：代码改动会经 CRDT 自动同步；若需修正接口或提出反例请用 `[约定]`/`[反例]` 简短回复，若已达成共识请直接改码收敛，勿发纯客套确认。",
    );
    msg
}

/// 从单行或多行输出文本中提取结构化结对交互意图（`[方案]`、`[反例]`、`[约定]`、`@peer`）。
#[must_use]
pub fn extract_peer_intents(text: &str, peer_label: &str) -> Vec<PeerIntent> {
    let mut intents = Vec::new();
    let peer_mention_compact = format!("@{}", peer_label.replace(' ', "")).to_ascii_lowercase();
    let peer_mention_raw = format!("@{peer_label}").to_ascii_lowercase();

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // 去掉常见的列表前缀（`- `、`* `、`> `）。
        let line = trimmed
            .trim_start_matches(['-', '*', '>', '•'])
            .trim_start();
        if let Some((kind, body)) =
            parse_intent_line(line, &peer_mention_raw, &peer_mention_compact)
        {
            let clean_body = body.trim();
            if !clean_body.is_empty() {
                let jump_target = extract_inline_jump(clean_body);
                intents.push(PeerIntent {
                    kind,
                    summary: clean_body.to_owned(),
                    jump_target,
                });
            }
        }
    }
    intents
}

/// 解析单行是否命中结构化结对意图标记，并返回意图类别与剥离标记后的正文。
fn parse_intent_line<'a>(
    line: &'a str,
    peer_mention_raw: &str,
    peer_mention_compact: &str,
) -> Option<(PeerIntentKind, &'a str)> {
    const TAGS: [(&str, PeerIntentKind); 6] = [
        ("[方案]", PeerIntentKind::Proposal),
        ("[PROPOSAL]", PeerIntentKind::Proposal),
        ("[反例]", PeerIntentKind::Counterexample),
        ("[COUNTEREXAMPLE]", PeerIntentKind::Counterexample),
        ("[约定]", PeerIntentKind::Contract),
        ("[CONTRACT]", PeerIntentKind::Contract),
    ];

    // 优先匹配明确的语义标签（支持行首或 `@peer [反例]` 组合写法）。
    let upper = line.to_ascii_uppercase();
    for (tag, kind) in TAGS {
        if let Some(rest) = strip_tag_case_insensitive(line, &upper, tag) {
            return Some((kind, rest));
        }
    }

    // 检查是否以 `@peer`、`@agenta`、`@agentb` 或 `@<伙伴名>` 开头。
    let lower = line.to_ascii_lowercase();
    for prefix in [
        "@peer",
        "@agent-a",
        "@agent-b",
        "@agenta",
        "@agentb",
        peer_mention_raw,
        peer_mention_compact,
    ] {
        if !prefix.is_empty() && lower.starts_with(prefix) {
            let after = &line[prefix.len()..];
            // 确保后面是边界字符而不是更长标识符的前缀。
            if after.is_empty()
                || after.starts_with(|c: char| {
                    c.is_whitespace() || matches!(c, ':' | '：' | ',' | '，')
                })
            {
                let rest = after.trim_start_matches(|c: char| {
                    c.is_whitespace() || matches!(c, ':' | '：' | ',' | '，')
                });
                return Some((PeerIntentKind::DirectMention, rest));
            }
        }
    }
    None
}

/// 匹配行首或 `@mention` 后紧跟的标签，返回标签之后的正文切片。
fn strip_tag_case_insensitive<'a>(line: &'a str, upper: &str, tag: &str) -> Option<&'a str> {
    if let Some(pos) = upper.find(tag) {
        // 只把位于行首或 `@mention` 之后的标签当作主动意图，避免误抓引号里提及规则的普通句子。
        let before = line[..pos].trim();
        if before.is_empty() || before.starts_with('@') {
            let after = &line[pos + tag.len()..];
            let cleaned = after.trim_start_matches(|c: char| {
                c.is_whitespace() || matches!(c, ':' | '：' | '-' | '—')
            });
            return Some(cleaned);
        }
    }
    None
}

/// 从意图文本中尝试解析形如 `src/SearchBox.tsx:42` 的内联代码位置提示。
fn extract_inline_jump(text: &str) -> Option<JumpLocation> {
    for token in text.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| {
            matches!(
                c,
                '`' | '(' | ')' | '[' | ']' | ',' | '，' | '。' | ';' | '；' | '\'' | '"'
            )
        });
        let Some((path_part, line_part)) = cleaned.rsplit_once(':') else {
            continue;
        };
        if path_part.is_empty() || !path_part.contains('.') || path_part.contains("://") {
            continue;
        }
        let Ok(line) = line_part.parse::<usize>() else {
            continue;
        };
        if line == 0 {
            continue;
        }
        if let Ok(rel) = normalize_rel_path(Path::new(path_part))
            && !rel.as_os_str().is_empty()
        {
            return Some(JumpLocation {
                rel_path: rel,
                line,
            });
        }
    }
    None
}

/// 判断意图正文是否仅为无实质信息量的客套确认（用于防乒乓收敛）。
fn is_empty_acknowledgement(summary: &str) -> bool {
    let trimmed = summary
        .trim()
        .trim_matches(|c: char| {
            c.is_whitespace() || matches!(c, '!' | '！' | '.' | '。' | '~' | '，' | ',')
        })
        .to_ascii_lowercase();
    matches!(
        trimmed.as_str(),
        "" | "ok"
            | "okay"
            | "ack"
            | "lgtm"
            | "got it"
            | "sounds good"
            | "agreed"
            | "thanks"
            | "thank you"
            | "roger"
            | "收到"
            | "好的"
            | "明白"
            | "同意"
            | "没问题"
            | "了解"
            | "谢谢"
    )
}

/// 计算忽略大小写和多余空白后的确定性文本指纹，用于意图去重与回声拦截。
fn normalized_text_fingerprint(text: &str) -> u64 {
    let mut hasher = Fnv::new();
    let mut prev_space = true;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                hasher.push(b' ');
                prev_space = true;
            }
        } else {
            for lower in ch.to_lowercase() {
                let mut buf = [0u8; 4];
                hasher.write(lower.encode_utf8(&mut buf).as_bytes());
            }
            prev_space = false;
        }
    }
    hasher.finish()
}

/// 按字符数安全截断摘要字符串，避免切分多字节 UTF-8 字符。
fn truncate_summary(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

/// 根据工具调用标题粗粒度区分为读类活动（`Reading`）或写类活动（`Editing`）。
fn classify_tool_activity(title: &str) -> PeerActivityKind {
    let lower = title.to_ascii_lowercase();
    if lower.contains("edit")
        || lower.contains("write")
        || lower.contains("patch")
        || lower.contains("replace")
        || lower.contains("create")
        || lower.contains("apply")
        || lower.contains("delete")
        || title.contains("编辑")
        || title.contains("写入")
        || title.contains("修改")
        || title.contains("替换")
    {
        PeerActivityKind::Editing
    } else {
        PeerActivityKind::Reading
    }
}

/// 将相对路径统一格式化为正斜杠形式，便于跨平台时间线展示与匹配。
fn display_rel_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}
