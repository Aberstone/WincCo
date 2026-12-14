//! 智能体会话的公共类型：驱动标识、启动配置、引导模式、统一事件流与错误定义。
//!
//! 所有后端（`Codex app-server` 与 `Agy ACP`）均归一化到本模块定义的同一套类型上，
//! 使上层调用方无需区分具体协议即可统一发起回合、实时引导（steer）、中断与消费事件。

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 智能体后端类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentKind {
    /// `OpenAI` Codex CLI 内置的 `codex app-server --stdio` 后端。
    Codex,
    /// Google Antigravity CLI 内置的 `agy acp`（或旧版独立 `agy_acp_server`）后端。
    Agy,
    /// 自定义的通用 ACP（Agent Client Protocol）标准输入输出服务器。
    CustomAcp {
        /// 展示给用户的智能体名称。
        name: String,
        /// 可执行文件路径或 `PATH` 中的命令名。
        program: PathBuf,
        /// 启动时传递给可执行文件的固定参数列表。
        args: Vec<String>,
    },
}

impl AgentKind {
    /// 返回用于展示和日志的简短后端名称。
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::Codex => "Codex",
            Self::Agy => "Agy",
            Self::CustomAcp { name, .. } => name.as_str(),
        }
    }
}

/// 实时引导（steer）策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SteerMode {
    /// 自动优先使用后端原生实时引导（Codex 的 `turn/steer` 或 `agy acp` 1.5.4+ 并发 `session/prompt`），
    /// 若后端不支持或当前回合刚结束则平滑降级为下一回合排队或立即开启新回合。
    #[default]
    Auto,
    /// 先中断当前进行中的回合，待回合结束后立即发送新提示。
    InterruptAndPrompt,
    /// 不打断当前回合，将新提示排队等待当前回合自然完成后自动发送。
    NextTurnOnly,
}

/// 单个工具或文件活动的执行状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    /// 已声明、尚未开始执行。
    Pending,
    /// 正在执行中。
    Running,
    /// 已成功完成。
    Completed,
    /// 执行失败或被拒绝。
    Failed,
    /// 已被用户或回合中断取消。
    Cancelled,
}

/// 工具活动关联的文件路径与可选行号（从 1 开始）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolLocation {
    /// 关联文件的路径（尽量解析为工作区内的规范路径）。
    pub path: PathBuf,
    /// 可选的 1 基行号。
    pub line: Option<usize>,
}

/// 计划条目的完成状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanEntryStatus {
    /// 待执行。
    Pending,
    /// 正在执行。
    InProgress,
    /// 已完成。
    Completed,
}

/// 智能体规划中的单条任务步骤。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanEntry {
    /// 步骤描述文本。
    pub content: String,
    /// 当前状态。
    pub status: PlanEntryStatus,
    /// 可选优先级标签（如 `"high"`、`"medium"`、`"low"`）。
    pub priority: Option<String>,
}

/// 唤醒回调类型：每当新事件入队时触发，用于通知 UI 事件循环及时拉取事件。
pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

/// 文件写入回调类型：每当智能体修改或写入工作区内文件时触发。
pub type FileWrittenCallback = Arc<dyn Fn(&Path) + Send + Sync>;

/// 启动一个编程智能体会话所需的配置。
///
/// 所有后端均作为受限于 `cwd` 工作目录的编程智能体运行，并自动继承本机已登录的订阅凭证
/// （例如 `~/.codex` 与 `~/.gemini`）。
#[derive(Clone)]
pub struct SessionConfig {
    /// 目标智能体后端。
    pub kind: AgentKind,
    /// 智能体工作的根目录；必须是绝对路径，防止子进程按自身进程目录静默解析相对路径。
    pub cwd: PathBuf,
    /// 可选的系统级常驻指令（Codex 映射为 `developerInstructions`，Agy 作为首回合纯文本前置块发送）。
    pub system_prompt: Option<String>,
    /// 可选的模型标识（如 `"gpt-5.4"` 或 `"gemini-3.8-flash-high"`）。
    pub model: Option<String>,
    /// 可选的推理强度/思考等级（如 `"low"`、`"medium"`、`"high"`、`"xhigh"`）。
    pub effort: Option<String>,
    /// 可选的 Codex 服务加速档位（如 `"priority"`、`"fast"`、`None` 表示默认档位）。
    pub service_tier: Option<String>,
    /// 可选的可执行文件显式覆盖路径；指定时若不存在直接报错，绝不静默回退到 `PATH`。
    pub program_override: Option<PathBuf>,
    /// 附加在默认启动参数之后的额外命令行参数。
    pub extra_args: Vec<String>,
    /// 叠加到子进程环境中的环境变量键值对（不清空宿主环境，确保登录态与工具链可用）。
    pub env: Vec<(String, String)>,
    /// 事件入队时的唤醒回调。
    pub on_wake: Option<WakeCallback>,
    /// 检测到工作区文件被写入或修改时的回调。
    pub on_file_written: Option<FileWrittenCallback>,
}

impl SessionConfig {
    /// 以最小必填项构造会话配置：指定后端类型与绝对工作目录。
    #[must_use]
    pub fn new(kind: AgentKind, cwd: PathBuf) -> Self {
        Self {
            kind,
            cwd,
            system_prompt: None,
            model: None,
            effort: None,
            service_tier: None,
            program_override: None,
            extra_args: Vec::new(),
            env: Vec::new(),
            on_wake: None,
            on_file_written: None,
        }
    }

    /// 校验配置的基本前置条件。
    ///
    /// # Errors
    ///
    /// 当 `cwd` 不是绝对路径、目录不存在或不是目录，或 `service_tier` 包含换行/控制字符时返回
    /// [`AgentError::InvalidConfig`]。
    pub fn validate(&self) -> Result<(), AgentError> {
        if !self.cwd.is_absolute() {
            return Err(AgentError::InvalidConfig(format!(
                "工作目录 cwd 必须是绝对路径，实际为 {:?}",
                self.cwd
            )));
        }
        if !self.cwd.is_dir() {
            return Err(AgentError::InvalidConfig(format!(
                "工作目录 cwd 不存在或不是目录：{:?}",
                self.cwd
            )));
        }
        if let Some(ref tier) = self.service_tier
            && !tier.is_empty()
            && tier.chars().any(char::is_control)
        {
            return Err(AgentError::InvalidConfig(
                "service_tier 不能包含换行或控制字符".into(),
            ));
        }
        Ok(())
    }
}

impl fmt::Debug for SessionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionConfig")
            .field("kind", &self.kind)
            .field("cwd", &self.cwd)
            .field("system_prompt", &self.system_prompt)
            .field("model", &self.model)
            .field("effort", &self.effort)
            .field("service_tier", &self.service_tier)
            .field("program_override", &self.program_override)
            .field("extra_args", &self.extra_args)
            .field("env_len", &self.env.len())
            .field("has_on_wake", &self.on_wake.is_some())
            .field("has_on_file_written", &self.on_file_written.is_some())
            .finish()
    }
}

/// 所有智能体后端统一输出的规范化事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentEvent {
    /// 协议握手与会话创建完成，可以开始发送提示。
    Ready {
        /// 后端返回的原生会话或线程标识（Codex 的 `threadId` 或 ACP 的 `sessionId`）。
        session_id: String,
        /// 后端展示名称（如 `"Codex"`、`"Agy"`）。
        agent_label: String,
        /// 当前会话生效的模型名称（若后端返回）。
        model: Option<String>,
    },
    /// 智能体思考/推理过程的增量文本块。
    ThoughtChunk {
        /// 增量推理文本。
        text: String,
    },
    /// 智能体面向用户的正文回复增量文本块。
    MessageChunk {
        /// 增量回复文本。
        text: String,
    },
    /// 工具调用、命令执行或文件变更的活动事件。
    ToolActivity {
        /// 工具活动在后端协议中的唯一标识。
        id: String,
        /// 面向用户的一行摘要标题。
        title: String,
        /// 可选活动类别（如 `"command"`、`"edit"`、`"mcp"`、`"search"`）。
        kind: Option<String>,
        /// 当前执行状态。
        status: ToolStatus,
        /// 本次活动涉及的文件位置列表。
        locations: Vec<ToolLocation>,
    },
    /// 工作区内的某个文件已被写入或修改。
    FileWritten {
        /// 被写入文件的路径。
        path: PathBuf,
    },
    /// 智能体更新了本回合的计划步骤列表。
    PlanUpdated {
        /// 最新的完整计划步骤列表。
        entries: Vec<PlanEntry>,
    },
    /// 当前回合已结束（自然完成、被中断或失败）。
    TurnFinished {
        /// 后端报告的结束原因（如 `"completed"`、`"end_turn"`、`"interrupted"`、`"cancelled"`）。
        stop_reason: String,
    },
    /// 运行期间出现的非致命协议或后端错误。
    Error {
        /// 可读错误说明。
        message: String,
    },
    /// 智能体子进程已退出且管道关闭。
    Exited {
        /// 进程是否以退出码 0 正常结束。
        success: bool,
        /// 退出状态描述。
        status: String,
        /// 标准错误流尾部保留的诊断文本。
        stderr_tail: String,
    },
}

/// 环境就绪预检结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadinessReport {
    /// 被探测的智能体后端类型。
    pub kind: AgentKind,
    /// 解析到的最终可执行文件路径。
    pub binary: PathBuf,
    /// 探测到的版本号文本（若支持 `--version`）。
    pub version: Option<String>,
    /// 登录态探测结果：`Some(true)` 已登录，`Some(false)` 未登录，`None` 未定论。
    pub signed_in: Option<bool>,
    /// 面向日志与诊断的简要说明。
    pub detail: String,
}

/// 智能体会话与协议传输的统一错误类型。
#[derive(Debug)]
pub enum AgentError {
    /// 调用方传入的配置或参数不合法（例如相对路径 `cwd` 或空提示词）。
    InvalidConfig(String),
    /// 未找到目标可执行文件，或显式覆盖路径不存在。
    BinaryNotFound(String),
    /// 已安装的 CLI 版本低于协议要求的最低版本。
    IncompatibleVersion {
        /// 智能体名称。
        agent: String,
        /// 实际探测到的版本输出。
        found: String,
        /// 要求的最低版本。
        minimum: String,
    },
    /// 检测到需要用户先完成本机订阅登录。
    AuthRequired(String),
    /// 底层系统进程或管道 I/O 错误。
    Io(io::Error),
    /// 协议响应缺失必要字段或格式不符合预期。
    Protocol(String),
    /// 远端 RPC 返回了错误对象。
    Rpc {
        /// JSON-RPC 错误码。
        code: i64,
        /// 错误消息。
        message: String,
    },
    /// 底层连接或子进程已关闭。
    Closed(String),
    /// 请求等待响应超时。
    Timeout(String),
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "配置无效：{msg}"),
            Self::BinaryNotFound(msg) => write!(f, "未找到可执行文件：{msg}"),
            Self::IncompatibleVersion {
                agent,
                found,
                minimum,
            } => write!(
                f,
                "{agent} 版本不兼容：当前为 {found:?}，至少需要 {minimum}"
            ),
            Self::AuthRequired(msg) => write!(f, "需要登录：{msg}"),
            Self::Io(err) => write!(f, "I/O 错误：{err}"),
            Self::Protocol(msg) => write!(f, "协议错误：{msg}"),
            Self::Rpc { code, message } => write!(f, "RPC 错误 ({code})：{message}"),
            Self::Closed(msg) => write!(f, "连接已关闭：{msg}"),
            Self::Timeout(msg) => write!(f, "请求超时：{msg}"),
        }
    }
}

impl std::error::Error for AgentError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for AgentError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}
