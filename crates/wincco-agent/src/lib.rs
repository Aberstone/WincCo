//! Windows 优先的编程智能体会话客户端，统一驱动 `Codex app-server` 与 `Agy ACP`。
//!
//! 本 crate 参照 `OrchestratorInc/agent-orchestrator` 的 `chatdriver` 生产架构设计，
//! 通过单一的协议无关接口（[`AgentDriver`] 与 [`AgentSession`]）将多种原生编程智能体归一化：
//! - **Codex 后端**（[`codex::CodexDriver`]）：启动 `codex app-server --stdio`，采用无 `"jsonrpc"`
//!   字段的 `NDJSON` 协议帧、`workspace-write` 沙箱、工作区限定自动审批以及原生 `turn/steer` 实时引导；
//! - **Agy 后端**（[`agy::AgyDriver`]）：启动 `agy acp --app-data-dir antigravity-acp`（旧版自动回退至
//!   `agy_acp_server`），注入 `AGY_ACP_DISABLE_WORKSPACE_TRUST=1`、首回合纯文本前置指令、模型变体拆分、
//!   `accept-edits` + `allow_once` 路径受限审批，以及 `agy acp >= 1.5.4` 并发 `session/prompt` 实时引导。
//!
//! 所有后端均作为受限于 `cwd` 的编程智能体运行，自动继承本机已有的订阅登录态（`~/.codex` / `~/.gemini`），
//! 并将推理流、回复流、工具与文件变更、计划更新及回合生命周期统一归一化为 [`AgentEvent`]。

pub mod agy;
pub mod codex;
pub mod rpc;
pub mod telemetry;
pub mod transport;
pub mod types;

use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

pub use agy::{AgyDriver, AgyLaunchTarget, MINIMUM_AGY_CLI_ACP_VERSION, split_model_variant};
pub use codex::{CodexDriver, MINIMUM_CODEX_VERSION};
pub use rpc::{RpcConnection, RpcMode, RpcNotification, RpcNotificationReceiver, RpcServerRequest};
pub use telemetry::{
    DiscoveredModel, HarnessTelemetry, QuotaWindow, ServiceTierOption, format_reset_clock,
    query_agy_telemetry, query_agy_usage_only, query_all_telemetry, query_codex_telemetry,
    query_codex_usage_only,
};
pub use transport::{SemVer, resolve_confined_path};
pub use types::{
    AgentError, AgentEvent, AgentKind, FileWrittenCallback, PlanEntry, PlanEntryStatus,
    ReadinessReport, SessionConfig, SteerMode, ToolLocation, ToolStatus, WakeCallback,
};

/// 协议无关的智能体驱动契约，对应 `chatdriver` 的统一驱动抽象。
///
/// [`CodexDriver`] 与 [`AgyDriver`] 均实现本 trait，使上层会话编排器能够用完全一致的方式
/// 探测环境并启动原生编程智能体。
pub trait AgentDriver: Send + Sync {
    /// 返回该驱动负责的智能体类型标识。
    fn kind(&self) -> AgentKind;

    /// 探测该智能体的本机安装、版本与登录就绪状态，不创建会话状态。
    ///
    /// # Errors
    ///
    /// 当可执行文件缺失、版本过旧或检测到未登录时返回 [`AgentError`]。
    fn probe(
        &self,
        program_override: Option<&Path>,
        env: &[(String, String)],
    ) -> Result<ReadinessReport, AgentError>;

    /// 启动子进程、完成协议握手并创建一个绑定于 `config.cwd` 的活跃会话。
    ///
    /// # Errors
    ///
    /// 当配置不合法、子进程启动失败或协议握手失败时返回 [`AgentError`]。
    fn start(&self, config: SessionConfig) -> Result<AgentSession, AgentError>;
}

/// 供内部具体后端实现的会话操作接口。
pub(crate) trait SessionBackend: Send + Sync {
    fn session_id(&self) -> &str;
    fn prompt(&self, text: String) -> Result<(), AgentError>;
    fn steer(&self, text: String, mode: SteerMode) -> Result<(), AgentError>;
    fn cancel(&self) -> Result<(), AgentError>;
    fn is_turn_active(&self) -> bool;
    fn shutdown(&self);
}

/// 统一事件总线：负责把后端归一化后的 [`AgentEvent`] 推送给会话读取端，并触发文件写入与唤醒回调。
pub(crate) struct EventBus {
    tx: Mutex<Option<mpsc::Sender<AgentEvent>>>,
    on_wake: Option<WakeCallback>,
    on_file_written: Option<FileWrittenCallback>,
}

impl EventBus {
    pub(crate) fn new(
        on_wake: Option<WakeCallback>,
        on_file_written: Option<FileWrittenCallback>,
    ) -> (Arc<Self>, mpsc::Receiver<AgentEvent>) {
        let (tx, rx) = mpsc::channel();
        let bus = Arc::new(Self {
            tx: Mutex::new(Some(tx)),
            on_wake,
            on_file_written,
        });
        (bus, rx)
    }

    pub(crate) fn emit(&self, event: AgentEvent) {
        if let AgentEvent::FileWritten { ref path } = event
            && let Some(cb) = &self.on_file_written
        {
            cb(path);
        }
        let sent = self
            .tx
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|tx| tx.send(event).is_ok()))
            .unwrap_or(false);
        if sent && let Some(wake) = &self.on_wake {
            wake();
        }
    }

    pub(crate) fn close(&self) {
        if let Ok(mut guard) = self.tx.lock() {
            let _ = guard.take();
        }
    }
}

/// 面向调用方的统一编程智能体会话句柄。
///
/// 释放（`Drop`）时会自动执行 [`AgentSession::shutdown`]，关闭写端并清理整个 Windows/Unix 进程树。
pub struct AgentSession {
    kind: AgentKind,
    backend: Arc<dyn SessionBackend>,
    events: Mutex<mpsc::Receiver<AgentEvent>>,
}

impl AgentSession {
    pub(crate) fn from_backend(
        kind: AgentKind,
        backend: Arc<dyn SessionBackend>,
        events: mpsc::Receiver<AgentEvent>,
    ) -> Self {
        Self {
            kind,
            backend,
            events: Mutex::new(events),
        }
    }

    /// 探测指定后端的本机就绪状态（可执行文件、版本要求及可选登录态）。
    ///
    /// # Errors
    ///
    /// 当可执行文件不可用、版本低于最低要求或明确未登录时返回 [`AgentError`]。
    pub fn probe_readiness(
        kind: &AgentKind,
        program_override: Option<&Path>,
        env: &[(String, String)],
    ) -> Result<ReadinessReport, AgentError> {
        match kind {
            AgentKind::Codex => CodexDriver.probe(program_override, env),
            AgentKind::Agy => AgyDriver.probe(program_override, env),
            AgentKind::CustomAcp { program, .. } => {
                agy::probe_custom_acp(kind, program, program_override, env)
            }
        }
    }

    /// 按 [`SessionConfig`] 启动对应后端进程并完成协议握手。
    ///
    /// # Errors
    ///
    /// 当配置无效、可执行文件缺失、版本不兼容或协议初始化失败时返回 [`AgentError`]。
    pub fn spawn(config: SessionConfig) -> Result<Self, AgentError> {
        match config.kind {
            AgentKind::Codex => CodexDriver.start(config),
            AgentKind::Agy | AgentKind::CustomAcp { .. } => AgyDriver.start(config),
        }
    }

    /// 向当前会话发起一个新回合。
    ///
    /// # Errors
    ///
    /// 当提示文本为空、连接已关闭或后端拒绝启动回合时返回 [`AgentError`]。
    pub fn prompt(&self, text: impl Into<String>) -> Result<(), AgentError> {
        self.backend.prompt(text.into())
    }

    /// [`AgentSession::prompt`] 的语义别名，对应 `chatdriver` 的 `SendTurn`。
    ///
    /// # Errors
    ///
    /// 同 [`AgentSession::prompt`]。
    pub fn send_turn(&self, text: impl Into<String>) -> Result<(), AgentError> {
        self.prompt(text)
    }

    /// 按指定的 [`SteerMode`] 向当前会话发送引导提示。
    ///
    /// 若当前没有活跃回合，则直接开启一个新回合；若回合正在进行，则按 `mode` 执行原生实时引导、
    /// 中断重发或下一回合排队。
    ///
    /// # Errors
    ///
    /// 当提示文本为空、连接已关闭或底层 RPC 调用失败时返回 [`AgentError`]。
    pub fn steer(&self, text: impl Into<String>, mode: SteerMode) -> Result<(), AgentError> {
        self.backend.steer(text.into(), mode)
    }

    /// 中断当前正在进行的回合；若当前空闲则安全返回 `Ok(())`。
    ///
    /// # Errors
    ///
    /// 当底层连接已关闭或发送中断指令失败时返回 [`AgentError`]。
    pub fn cancel(&self) -> Result<(), AgentError> {
        self.backend.cancel()
    }

    /// [`AgentSession::cancel`] 的语义别名，对应 `chatdriver` 的 `Interrupt`。
    ///
    /// # Errors
    ///
    /// 同 [`AgentSession::cancel`]。
    pub fn interrupt(&self) -> Result<(), AgentError> {
        self.cancel()
    }

    /// 非阻塞拉取下一条归一化事件；队列为空时返回 `None`。
    #[must_use]
    pub fn try_recv(&self) -> Option<AgentEvent> {
        self.events.lock().ok()?.try_recv().ok()
    }

    /// 在指定超时时间内阻塞等待下一条归一化事件；超时或通道关闭时返回 `None`。
    #[must_use]
    pub fn recv_timeout(&self, timeout: Duration) -> Option<AgentEvent> {
        self.events.lock().ok()?.recv_timeout(timeout).ok()
    }

    /// 返回当前是否有回合正在执行中。
    #[must_use]
    pub fn is_turn_active(&self) -> bool {
        self.backend.is_turn_active()
    }

    /// 返回该会话使用的智能体后端类型。
    #[must_use]
    pub fn kind(&self) -> &AgentKind {
        &self.kind
    }

    /// 返回后端握手生成的原生会话或线程 ID（Codex `threadId` 或 ACP `sessionId`）。
    #[must_use]
    pub fn session_id(&self) -> &str {
        self.backend.session_id()
    }

    /// 优雅关闭会话并终止底层子进程及其整个进程树（幂等）。
    pub fn shutdown(&self) {
        self.backend.shutdown();
    }
}

impl Drop for AgentSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests;
