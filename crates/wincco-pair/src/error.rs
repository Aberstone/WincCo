//! `wincco-pair` 统一错误类型定义。
//!
//! 覆盖单工作树沙盒管理、Git 子进程执行、三向 CRDT 文件同步、文件监视器与智能体协调器的
//! 全部可恢复错误。

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

/// `wincco-pair` 操作中可能返回的错误类型。
#[derive(Debug)]
pub enum PairError {
    /// 文件系统或进程 I/O 错误。
    Io {
        /// 发生错误时的操作说明。
        context: String,
        /// 底层系统 I/O 错误。
        source: io::Error,
    },
    /// 调用 `git` 子进程失败或返回非零退出码。
    GitFailed {
        /// 执行的 `git` 子命令描述。
        command: String,
        /// 子进程退出码；若被信号终止则为 `None`。
        code: Option<i32>,
        /// 子进程捕获的标准错误文本。
        stderr: String,
    },
    /// 目标分支名不符合 Git 引用命名规则。
    InvalidBranchName(String),
    /// 目标分支在主仓库中已经存在。
    BranchAlreadyExists(String),
    /// 指定的基线提交引用无法解析为有效提交对象。
    InvalidBaseRef(String),
    /// 期望的沙盒目录或工作副本不存在。
    SandboxNotFound(PathBuf),
    /// 相对路径试图越界访问副本根目录之外的位置。
    PathOutsideReplica(PathBuf),
    /// 验证测试命令执行超时。
    CommandTimeout {
        /// 超时的命令行字符串。
        command: String,
        /// 设定的超时上限。
        timeout: Duration,
    },
    /// 文件系统监视器初始化或运行出错。
    WatchError(String),
    /// 结对智能体驱动返回错误。
    AgentError {
        /// 触发错误的智能体标识。
        peer: String,
        /// 错误详情。
        message: String,
    },
    /// 当前结对会话状态不允许执行请求的操作。
    InvalidSessionState {
        /// 期望的会话状态描述。
        expected: &'static str,
        /// 实际的会话状态描述。
        actual: &'static str,
    },
    /// 尚有未解决的文件同步冲突，无法进入交付流程。
    UnresolvedConflicts(Vec<PathBuf>),
    /// 相比基线提交没有任何代码改动，无法生成交付提交。
    EmptyDelivery,
}

impl PairError {
    /// 以给定上下文构造 [`PairError::Io`]。
    pub(crate) fn io(context: impl Into<String>, source: io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }
}

impl fmt::Display for PairError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { context, source } => write!(f, "{context}: {source}"),
            Self::GitFailed {
                command,
                code,
                stderr,
            } => {
                let code_str = code.map_or_else(|| "信号终止".to_owned(), |c| c.to_string());
                let detail = stderr.trim();
                if detail.is_empty() {
                    write!(f, "Git 命令 `{command}` 执行失败（退出码 {code_str}）")
                } else {
                    write!(
                        f,
                        "Git 命令 `{command}` 执行失败（退出码 {code_str}）：{detail}"
                    )
                }
            }
            Self::InvalidBranchName(name) => write!(f, "非法的目标分支名：`{name}`"),
            Self::BranchAlreadyExists(name) => write!(f, "目标分支已存在：`{name}`"),
            Self::InvalidBaseRef(r) => write!(f, "无法解析基线提交引用：`{r}`"),
            Self::SandboxNotFound(path) => write!(f, "沙盒目录不存在：{}", path.display()),
            Self::PathOutsideReplica(path) => {
                write!(f, "路径越界，不在副本目录内：{}", path.display())
            }
            Self::CommandTimeout { command, timeout } => {
                write!(
                    f,
                    "验证命令 `{command}` 执行超过 {} 秒超时",
                    timeout.as_secs()
                )
            }
            Self::WatchError(msg) => write!(f, "文件监视器错误：{msg}"),
            Self::AgentError { peer, message } => write!(f, "智能体 `{peer}` 出错：{message}"),
            Self::InvalidSessionState { expected, actual } => {
                write!(f, "会话状态不匹配：期望 `{expected}`，当前为 `{actual}`")
            }
            Self::UnresolvedConflicts(paths) => {
                let joined = paths
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                write!(f, "存在未解决的同步冲突：{joined}")
            }
            Self::EmptyDelivery => write!(f, "当前工作树相对基线提交没有改动，无法生成交付提交"),
        }
    }
}

impl std::error::Error for PairError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
