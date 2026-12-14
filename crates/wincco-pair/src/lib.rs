//! `wincco-pair`：双智能体实时结对编程内核。
//!
//! 本 crate 以低侵入插件化方式为 Winc 提供实时双智能体结对编程能力，包含三大核心模块：
//! 1. [`sandbox`]：在主仓库之外管理单个 Git 工作树（`dev-worktree/`）与两份纯文件项目副本
//!    （`agent-a/`、`agent-b/`），全程不动用户当前分支与未提交改动，最终支持将全部改动整理为
//!    单个提交并交付到主仓库的新本地分支；
//! 2. [`crdt`] 与 [`sync`]：纯 Rust 确定性 RGA 序列 CRDT 与无回声实时三向文件同步引擎，
//!    自动保留 Windows `\r\n` 换行风格，所有并发编辑（含同行修改、重叠区间、整文件改写、并发新建
//!    与 Modify-Wins 并发删改）均自动无冲突收敛，并在合并后输出 `dev-worktree` 坐标系下的精确
//!    [`SiteEditSpan`]；
//! 3. [`coordinator`]：面向两位平等编码智能体的统一 [`PairAgent`] 驱动接口、双轨实时状态
//!    （**思考主导**与**实际编辑活动**）、实时协同在场状态（[`PeerPresence`]、[`PeerActivityKind`]）、
//!    带代码位置跳转的统一时间线、结构化伙伴交互协议（`[方案]`/`[PROPOSAL]`、`[反例]`/`[COUNTEREXAMPLE]`、
//!    `[约定]`/`[CONTRACT]`、`@peer`）、选择性非打断式 Steering 转发与防乒乓收敛保护。

pub mod coordinator;
pub mod crdt;
pub mod error;
pub mod sandbox;
mod sandbox_ops;
pub mod sync;
mod sync_guard;

pub use coordinator::{
    DualTrackState, JumpLocation, PairAgent, PairAgentEvent, PairPeer, PairSession,
    PairSessionConfig, PairSessionState, PeerActivityKind, PeerIntent, PeerIntentKind,
    PeerPresence, PollReport, RelayPolicy, SelectionContext, TargetPeer, TimelineActor,
    TimelineEntry, TimelineEventKind, TrackActivity, TrackKind, build_initial_framing_prompt,
    extract_peer_intents, format_peer_steer_message,
};
pub use crdt::{CrdtDoc, CrdtOp, OpId, ReplicaSite, diff_to_ops};
pub use error::PairError;
pub use sandbox::{
    ChangedFile, ChangedFileKind, CommandCheckResult, DEFAULT_VERIFY_TIMEOUT, DeliveredBranch,
    DeliveryPreview, PairSandbox, RETIRED_MARKER_FILE,
};
pub use sync::{
    FileLineEnding, SiteEditSpan, SyncEngine, SyncMetrics, SyncOutcome, WatcherPollBatch,
};
