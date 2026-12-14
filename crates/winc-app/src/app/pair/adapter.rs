//! `wincco-agent` 到 `wincco-pair` 的薄适配层。
//!
//! 负责将 [`wincco_agent::AgentSession`] 包装为 [`wincco_pair::PairAgent`]，统一映射
//! `Codex` 与 `Agy` 预设、事件流（[`AgentEvent`] -> [`PairAgentEvent`]）以及实时引导策略
//! （`interrupt` -> [`SteerMode`]）。

use std::path::PathBuf;

use wincco_agent::{
    AgentError, AgentEvent, AgentKind, AgentSession, FileWrittenCallback, SessionConfig, SteerMode,
    ToolStatus, WakeCallback,
};
use wincco_pair::{PairAgent, PairAgentEvent, PairError, PairPeer};

use super::roster::AgentEmployee;

/// 结对创建界面中可选的原生智能体预设。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentPreset {
    /// `OpenAI` Codex CLI（`codex app-server --stdio`）。
    Codex,
    /// Google Antigravity CLI（`agy acp`）。
    Agy,
}

impl AgentPreset {
    /// 全部可选客户端列表（用于「客户端」下拉选择菜单）。
    pub(crate) const ALL: [Self; 2] = [Self::Codex, Self::Agy];

    /// 返回简短的后端显示名称。
    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Agy => "Agy",
        }
    }

    /// 返回面向配置界面「客户端」设置行的完整客户端名称（`Codex` / `Antigravity`）。
    #[must_use]
    pub(crate) const fn client_label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Agy => "Antigravity",
        }
    }

    /// 转换为 `wincco-agent` 的 [`AgentKind`]。
    #[must_use]
    pub(crate) const fn to_agent_kind(self) -> AgentKind {
        match self {
            Self::Codex => AgentKind::Codex,
            Self::Agy => AgentKind::Agy,
        }
    }

    /// 构造用于顶部胶囊与编辑器远端光标名牌的紧凑标签（如 `"A · Codex"` / `"B · Agy"`）。
    #[must_use]
    pub(crate) fn peer_badge_label(self, peer: PairPeer) -> String {
        let prefix = match peer {
            PairPeer::AgentA => "A",
            PairPeer::AgentB => "B",
        };
        format!("{prefix} · {}", self.label())
    }
}

/// 将 `wincco_pair::PairAgent::steer` 的 `interrupt` 标志映射为 [`SteerMode`]。
#[must_use]
pub(crate) const fn steer_mode_for_interrupt(interrupt: bool) -> SteerMode {
    if interrupt {
        SteerMode::InterruptAndPrompt
    } else {
        SteerMode::Auto
    }
}

/// 将一条 [`AgentEvent`] 归一化为 [`PairAgentEvent`]。
///
/// 对于不直接对应结对协调器事件的条目（例如 `PlanUpdated`）返回 `None`。
#[must_use]
pub(crate) fn map_agent_event(event: AgentEvent) -> Option<PairAgentEvent> {
    match event {
        AgentEvent::Ready {
            session_id,
            agent_label,
            ..
        } => Some(PairAgentEvent::Ready {
            session_id,
            label: agent_label,
        }),
        AgentEvent::ThoughtChunk { text } => Some(PairAgentEvent::ThoughtChunk(text)),
        AgentEvent::MessageChunk { text } => Some(PairAgentEvent::MessageChunk(text)),
        AgentEvent::ToolActivity {
            id,
            title,
            status,
            locations,
            ..
        } => {
            let finished = matches!(
                status,
                ToolStatus::Completed | ToolStatus::Failed | ToolStatus::Cancelled
            );
            let file_locations = locations
                .into_iter()
                .map(|loc| (loc.path, loc.line))
                .collect();
            Some(PairAgentEvent::ToolActivity {
                id,
                title,
                finished,
                file_locations,
            })
        }
        AgentEvent::FileWritten { path } => Some(PairAgentEvent::FileWritten(path)),
        AgentEvent::TurnFinished { stop_reason } => {
            Some(PairAgentEvent::TurnFinished { stop_reason })
        }
        AgentEvent::Error { message } => Some(PairAgentEvent::Error(message)),
        AgentEvent::Exited {
            success,
            status,
            stderr_tail,
        } => {
            if success {
                Some(PairAgentEvent::TurnFinished {
                    stop_reason: status,
                })
            } else {
                let tail = stderr_tail.trim();
                let msg = if tail.is_empty() {
                    format!("进程异常退出：{status}")
                } else {
                    format!("进程异常退出（{status}）：{tail}")
                };
                Some(PairAgentEvent::Error(msg))
            }
        }
        AgentEvent::PlanUpdated { .. } => None,
    }
}

/// 将 [`AgentError`] 包装为带伙伴标识的 [`PairError::AgentError`]。
fn map_agent_error(peer: &str, err: AgentError) -> PairError {
    PairError::AgentError {
        peer: peer.to_owned(),
        message: err.to_string(),
    }
}

/// 包装 [`AgentSession`] 并实现 [`PairAgent`] 的轻量适配器。
pub(crate) struct AgentSessionPairAdapter {
    peer_label: String,
    session: AgentSession,
}

/// 按 Agent 配置构造底层 [`SessionConfig`]（仅 Codex 后端传递 `service_tier`）。
#[must_use]
pub(crate) fn build_session_config(
    employee: &AgentEmployee,
    cwd: PathBuf,
    system_prompt: Option<String>,
) -> SessionConfig {
    let mut config = SessionConfig::new(employee.harness.to_agent_kind(), cwd);
    config.model = employee.model.clone();
    config.effort = employee.effort.clone();
    config.service_tier = (employee.harness == AgentPreset::Codex)
        .then(|| employee.service_tier.clone())
        .flatten();
    config.system_prompt = system_prompt;
    config
}

impl AgentSessionPairAdapter {
    /// 启动指定 Agent 配置的底层智能体会话，绑定到 `cwd` 目录并挂载环境变量、唤醒、文件写入与系统指令。
    pub(crate) fn spawn(
        employee: &AgentEmployee,
        cwd: PathBuf,
        env: Vec<(String, String)>,
        system_prompt: Option<String>,
        on_wake: Option<WakeCallback>,
        on_file_written: Option<FileWrittenCallback>,
    ) -> Result<Self, PairError> {
        let peer_label = employee.full_label();
        let mut config = build_session_config(employee, cwd, system_prompt);
        config.env = env;
        config.on_wake = on_wake;
        config.on_file_written = on_file_written;
        let session = AgentSession::spawn(config).map_err(|e| map_agent_error(&peer_label, e))?;
        Ok(Self {
            peer_label,
            session,
        })
    }
}

impl PairAgent for AgentSessionPairAdapter {
    fn prompt(&mut self, text: &str) -> Result<(), PairError> {
        self.session
            .prompt(text)
            .map_err(|e| map_agent_error(&self.peer_label, e))
    }

    fn steer(&mut self, text: &str, interrupt: bool) -> Result<(), PairError> {
        let mode = steer_mode_for_interrupt(interrupt);
        self.session
            .steer(text, mode)
            .map_err(|e| map_agent_error(&self.peer_label, e))
    }

    fn cancel(&mut self) -> Result<(), PairError> {
        self.session
            .cancel()
            .map_err(|e| map_agent_error(&self.peer_label, e))
    }

    fn try_recv(&mut self) -> Option<PairAgentEvent> {
        while let Some(ev) = self.session.try_recv() {
            if let Some(mapped) = map_agent_event(ev) {
                return Some(mapped);
            }
        }
        None
    }

    fn is_turn_active(&self) -> bool {
        self.session.is_turn_active()
    }

    fn shutdown(&mut self) {
        self.session.shutdown();
    }
}
