//! 单工作树三目录沙盒与本地单提交分支交付生命周期。
//!
//! 每次结对会话在主仓库之外创建独立的会话目录，包含三个子目录：
//! - `dev-worktree/`：唯一的 Git 工作树（通过 `git worktree add --detach` 创建），负责验证测试与最终提交；
//! - `agent-a/`：纯文件项目副本，供 Agent A 自由读写，不附带 `.git`；
//! - `agent-b/`：纯文件项目副本，供 Agent B 自由读写，不附带 `.git`。
//!
//! 全程不切换主仓库当前分支、不碰主仓库工作区中未提交的改动，也不修改任何远程仓库配置。

use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ignore::WalkBuilder;

use crate::crdt::ReplicaSite;
use crate::error::PairError;

/// 与 `winc-editor` 一致的 Git 仓库环境变量清理列表，防止从外部 Git 钩子或父进程继承
/// 错误的仓库/暂存区上下文。
const REPOSITORY_ENV: [&str; 13] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
];

/// 复制副本和实时同步时始终排除的目录或特殊文件名。
pub(crate) const EXCLUDED_NAMES: [&str; 8] = [
    ".git",
    ".wincco",
    "target",
    "node_modules",
    ".venv",
    "dist",
    "build",
    "__pycache__",
];

/// 默认验证命令超时时间（120 秒）。
pub const DEFAULT_VERIFY_TIMEOUT: Duration = Duration::from_secs(120);

/// 用于生成同一进程内唯一会话标识的自增序号。
static SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

/// 验证预览中单个文件的变更类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangedFileKind {
    /// 相对基线提交新增的文件。
    Added,
    /// 相对基线提交被修改的文件。
    Modified,
    /// 相对基线提交被删除的文件。
    Deleted,
    /// 相对基线提交被重命名的文件。
    Renamed,
}

/// 验证预览中的单条文件变更记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    /// 相对于 `dev-worktree/` 根目录的文件路径。
    pub path: PathBuf,
    /// 文件变更类别。
    pub kind: ChangedFileKind,
}

/// 在 `dev-worktree/` 中执行可选验证测试命令的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandCheckResult {
    /// 实际执行的命令字符串。
    pub command: String,
    /// 进程退出码；超时或被信号终止时为 `None`。
    pub exit_code: Option<i32>,
    /// 命令是否以退出码 `0` 正常通过。
    pub passed: bool,
    /// 捕获的标准输出文本。
    pub stdout: String,
    /// 捕获的标准错误文本。
    pub stderr: String,
    /// 命令是否因超过超时上限而被强制终止。
    pub timed_out: bool,
}

/// 交付前的验证预览快照：包含改动文件清单、统一差异补丁及可选测试结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryPreview {
    /// 本次结对会话基于的基线提交完整哈希。
    pub base_oid: String,
    /// 即将创建的目标本地分支名。
    pub target_branch: String,
    /// 相对 `base_oid` 的全部文件改动清单。
    pub changed_files: Vec<ChangedFile>,
    /// 相对 `base_oid` 的完整统一差异文本（包含新增、修改与删除文件）。
    pub unified_diff: String,
    /// 可选验证测试命令的执行结果。
    pub test_result: Option<CommandCheckResult>,
}

/// 成功交付本地单提交分支后的结果描述。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveredBranch {
    /// 主仓库根目录路径。
    pub repo_root: PathBuf,
    /// 在主仓库中新创建的本地分支名。
    pub target_branch: String,
    /// 本次结对开始时的基线提交哈希。
    pub base_oid: String,
    /// 新生成的单个提交完整哈希。
    pub commit_oid: String,
    /// 提交信息正文。
    pub commit_message: String,
}

/// 单工作树三目录结对沙盒。
///
/// 持有 `dev-worktree/`、`agent-a/`、`agent-b/` 三个目录的路径与基线元信息，
/// 并提供验证预览、单提交本地分支交付以及取消清理能力。
#[derive(Debug, Clone)]
pub struct PairSandbox {
    session_id: String,
    repo_root: PathBuf,
    base_oid: String,
    target_branch: String,
    storage_dir: PathBuf,
    dev_worktree: PathBuf,
    agent_a_dir: PathBuf,
    agent_b_dir: PathBuf,
}

impl PairSandbox {
    /// 为指定仓库创建单工作树三目录沙盒。
    ///
    /// - `repo_root`：用户主仓库根目录；其当前分支与未提交改动全程保持原样。
    /// - `base_ref`：基线提交引用，传 `None` 时默认使用 `"HEAD"`。
    /// - `target_branch`：交付时要在主仓库新建的本地分支名，不能与已有本地分支重名。
    /// - `storage_root`：沙盒父目录；传 `None` 时默认落在
    ///   `<repo_parent>/<repo_name>.pair/<session_id>/`。
    ///
    /// # Errors
    ///
    /// 当 `repo_root` 不存在、`target_branch` 非法或已存在、`base_ref` 无法解析、
    /// `git worktree add` 失败或复制副本时发生 I/O 错误时返回 [`PairError`]。
    pub fn create(
        repo_root: &Path,
        base_ref: Option<&str>,
        target_branch: &str,
        storage_root: Option<&Path>,
    ) -> Result<Self, PairError> {
        if !repo_root.exists() {
            return Err(PairError::SandboxNotFound(repo_root.to_path_buf()));
        }
        let repo_root = normalize_path(repo_root)?;

        validate_target_branch(&repo_root, target_branch)?;
        let base_oid = resolve_base_oid(&repo_root, base_ref.unwrap_or("HEAD"))?;

        let session_id = next_session_id();
        let storage_parent = match storage_root {
            Some(root) => {
                fs::create_dir_all(root).map_err(|e| {
                    PairError::io(format!("创建沙盒根目录 `{}` 失败", root.display()), e)
                })?;
                normalize_path(root)?
            }
            None => default_storage_root(&repo_root)?,
        };
        let storage_dir = storage_parent.join(&session_id);
        let dev_worktree = storage_dir.join("dev-worktree");
        let agent_a_dir = storage_dir.join("agent-a");
        let agent_b_dir = storage_dir.join("agent-b");

        fs::create_dir_all(&storage_dir).map_err(|e| {
            PairError::io(
                format!("创建会话沙盒目录 `{}` 失败", storage_dir.display()),
                e,
            )
        })?;

        let worktree_add = run_git(
            &repo_root,
            &[
                OsStr::new("worktree"),
                OsStr::new("add"),
                OsStr::new("--detach"),
                dev_worktree.as_os_str(),
                OsStr::new(&base_oid),
            ],
            None,
        );
        if let Err(err) = worktree_add {
            let _ = remove_dir_with_retry(&storage_dir);
            return Err(err);
        }

        if let Err(err) = replicate_project_files(&dev_worktree, &[&agent_a_dir, &agent_b_dir]) {
            let _ = cleanup_paths(
                &repo_root,
                &storage_dir,
                &dev_worktree,
                &agent_a_dir,
                &agent_b_dir,
            );
            return Err(err);
        }

        Ok(Self {
            session_id,
            repo_root,
            base_oid,
            target_branch: target_branch.to_owned(),
            storage_dir,
            dev_worktree,
            agent_a_dir,
            agent_b_dir,
        })
    }

    /// 返回本次沙盒会话的唯一标识符。
    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// 返回主仓库根目录路径。
    #[must_use]
    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    /// 返回本次会话基线提交的完整哈希。
    #[must_use]
    pub fn base_oid(&self) -> &str {
        &self.base_oid
    }

    /// 返回计划交付的目标本地分支名。
    #[must_use]
    pub fn target_branch(&self) -> &str {
        &self.target_branch
    }

    /// 返回包含三个子目录的会话沙盒根目录。
    #[must_use]
    pub fn storage_dir(&self) -> &Path {
        &self.storage_dir
    }

    /// 返回唯一的 Git 工作树目录 `dev-worktree/`。
    #[must_use]
    pub fn dev_worktree(&self) -> &Path {
        &self.dev_worktree
    }

    /// 返回 Agent A 的纯文件副本目录 `agent-a/`。
    #[must_use]
    pub fn agent_a_dir(&self) -> &Path {
        &self.agent_a_dir
    }

    /// 返回 Agent B 的纯文件副本目录 `agent-b/`。
    #[must_use]
    pub fn agent_b_dir(&self) -> &Path {
        &self.agent_b_dir
    }

    /// 根据副本站点返回对应的目录路径。
    #[must_use]
    pub fn replica_dir(&self, site: ReplicaSite) -> &Path {
        match site {
            ReplicaSite::Dev => &self.dev_worktree,
            ReplicaSite::AgentA => &self.agent_a_dir,
            ReplicaSite::AgentB => &self.agent_b_dir,
        }
    }

    /// 在 `dev-worktree/` 中执行可选验证测试命令（使用默认超时 [`DEFAULT_VERIFY_TIMEOUT`]），
    /// 并收集相对 `base_oid` 的文件变更清单与统一差异补丁。
    ///
    /// # Errors
    ///
    /// 当调用 `git` 或启动验证命令失败时返回 [`PairError`]。
    pub fn verify(&self, test_command: Option<&str>) -> Result<DeliveryPreview, PairError> {
        self.verify_with_timeout(test_command, DEFAULT_VERIFY_TIMEOUT)
    }

    /// 在 `dev-worktree/` 中以指定超时执行可选验证测试命令，并收集相对 `base_oid` 的变更预览。
    ///
    /// 差异收集通过临时 `GIT_INDEX_FILE` 完成，不会修改 `dev-worktree/` 实际的暂存区，
    /// 因而可以安全多次调用或与继续开发交替使用。
    ///
    /// # Errors
    ///
    /// 当调用 `git` 或启动验证命令失败时返回 [`PairError`]。
    pub fn verify_with_timeout(
        &self,
        test_command: Option<&str>,
        timeout: Duration,
    ) -> Result<DeliveryPreview, PairError> {
        let test_result = match test_command {
            Some(cmd) if !cmd.trim().is_empty() => {
                Some(run_shell_command(&self.dev_worktree, cmd, timeout)?)
            }
            _ => None,
        };

        let (changed_files, unified_diff) = self.collect_diff_against_base()?;

        Ok(DeliveryPreview {
            base_oid: self.base_oid.clone(),
            target_branch: self.target_branch.clone(),
            changed_files,
            unified_diff,
            test_result,
        })
    }

    /// 将 `dev-worktree/` 中的全部改动整理为单个提交，在主仓库创建目标本地分支，并清理沙盒。
    ///
    /// 主仓库当前检出的分支及其未提交的工作区文件全程不受影响。
    ///
    /// # Errors
    ///
    /// 当目标分支已存在、相对基线没有改动（[`PairError::EmptyDelivery`]）、`git commit` /
    /// `git branch` 执行失败或沙盒清理失败时返回 [`PairError`]。
    pub fn deliver_local_branch(self, commit_message: &str) -> Result<DeliveredBranch, PairError> {
        self.try_deliver_local_branch(commit_message)
    }

    /// 借用式交付本地分支：先完成目标分支校验、暂存、提交与创建本地分支，全部成功后再清理沙盒。
    ///
    /// 若在创建目标分支前任一步失败，本方法保留完整三目录沙盒与工作树修改内容，方便调用方
    /// 修改提交信息重试交付或切回继续开发。
    ///
    /// # Errors
    ///
    /// 当目标分支已存在、相对基线没有改动（[`PairError::EmptyDelivery`]）、`git commit` /
    /// `git branch` 执行失败或沙盒清理失败时返回 [`PairError`]。
    pub fn try_deliver_local_branch(
        &self,
        commit_message: &str,
    ) -> Result<DeliveredBranch, PairError> {
        validate_target_branch(&self.repo_root, &self.target_branch)?;

        run_git(
            &self.dev_worktree,
            &[OsStr::new("add"), OsStr::new("-A")],
            None,
        )?;

        let staged_clean = git_command(&self.dev_worktree, None)
            .args(["diff", "--cached", "--quiet"])
            .status()
            .map_err(|e| PairError::io("检查暂存区改动失败", e))?;
        if staged_clean.success() {
            return Err(PairError::EmptyDelivery);
        }

        run_git(
            &self.dev_worktree,
            &[
                OsStr::new("commit"),
                OsStr::new("-m"),
                OsStr::new(commit_message),
            ],
            None,
        )?;

        let commit_out = run_git(
            &self.dev_worktree,
            &[OsStr::new("rev-parse"), OsStr::new("HEAD")],
            None,
        )?;
        let commit_oid = String::from_utf8_lossy(&commit_out.stdout)
            .trim()
            .to_owned();

        if let Err(err) = run_git(
            &self.repo_root,
            &[
                OsStr::new("branch"),
                OsStr::new(&self.target_branch),
                OsStr::new(&commit_oid),
            ],
            None,
        ) {
            let _ = run_git(
                &self.dev_worktree,
                &[
                    OsStr::new("reset"),
                    OsStr::new("--mixed"),
                    OsStr::new(&self.base_oid),
                ],
                None,
            );
            return Err(err);
        }

        cleanup_paths(
            &self.repo_root,
            &self.storage_dir,
            &self.dev_worktree,
            &self.agent_a_dir,
            &self.agent_b_dir,
        )?;

        Ok(DeliveredBranch {
            repo_root: self.repo_root.clone(),
            target_branch: self.target_branch.clone(),
            base_oid: self.base_oid.clone(),
            commit_oid,
            commit_message: commit_message.to_owned(),
        })
    }

    /// 取消结对会话时销毁整个三目录沙盒，并从主仓库注销 `dev-worktree/`。
    ///
    /// # Errors
    ///
    /// 当注销工作树或删除沙盒目录失败时返回 [`PairError`]。
    pub fn cleanup(self) -> Result<(), PairError> {
        cleanup_paths(
            &self.repo_root,
            &self.storage_dir,
            &self.dev_worktree,
            &self.agent_a_dir,
            &self.agent_b_dir,
        )
    }

    /// 使用临时索引文件计算 `dev-worktree/` 相对 `base_oid` 的全部文件变更与统一差异文本。
    fn collect_diff_against_base(&self) -> Result<(Vec<ChangedFile>, String), PairError> {
        let tmp_index = self.storage_dir.join(format!(
            ".verify-index-{}",
            SESSION_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_file(&tmp_index);

        let result = (|| {
            run_git(
                &self.dev_worktree,
                &[OsStr::new("read-tree"), OsStr::new(&self.base_oid)],
                Some(&tmp_index),
            )?;
            run_git(
                &self.dev_worktree,
                &[OsStr::new("add"), OsStr::new("-A")],
                Some(&tmp_index),
            )?;

            let status_out = run_git(
                &self.dev_worktree,
                &[
                    OsStr::new("diff"),
                    OsStr::new("--cached"),
                    OsStr::new("--name-status"),
                    OsStr::new("-z"),
                    OsStr::new(&self.base_oid),
                ],
                Some(&tmp_index),
            )?;
            let changed_files = parse_name_status_z(&status_out.stdout);

            let diff_out = run_git(
                &self.dev_worktree,
                &[
                    OsStr::new("diff"),
                    OsStr::new("--cached"),
                    OsStr::new("--no-color"),
                    OsStr::new(&self.base_oid),
                ],
                Some(&tmp_index),
            )?;
            let unified_diff = String::from_utf8_lossy(&diff_out.stdout).into_owned();
            Ok((changed_files, unified_diff))
        })();

        let _ = fs::remove_file(&tmp_index);
        result
    }
}

/// 判断给定路径是否为副本复制与同步应排除的目录或文件。
pub(crate) fn is_excluded_component(name: &OsStr) -> bool {
    let Some(s) = name.to_str() else {
        return false;
    };
    EXCLUDED_NAMES.contains(&s)
}

/// 判断相对路径中是否包含任何应排除的目录或文件组件。
pub(crate) fn has_excluded_component(rel_path: &Path) -> bool {
    rel_path
        .components()
        .any(|c| is_excluded_component(c.as_os_str()))
}

/// 为命令应用 Windows 隐藏控制台窗口标志（`CREATE_NO_WINDOW`，零 `unsafe`）。
pub(crate) fn apply_no_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = command;
    }
}

/// 构造已清理继承 `GIT_*` 环境变量并启用无窗口标志的 `git` 命令。
fn git_command(cwd: &Path, temp_index: Option<&Path>) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(cwd);
    for var in REPOSITORY_ENV {
        cmd.env_remove(var);
    }
    if let Some(index) = temp_index {
        cmd.env("GIT_INDEX_FILE", index);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    apply_no_window(&mut cmd);
    cmd
}

/// 执行 `git` 子命令并校验零退出码。
fn run_git(cwd: &Path, args: &[&OsStr], temp_index: Option<&Path>) -> Result<Output, PairError> {
    let mut cmd = git_command(cwd, temp_index);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let output = cmd
        .output()
        .map_err(|e| PairError::io(format!("在 `{}` 中执行 git 失败", cwd.display()), e))?;

    if !output.status.success() {
        let joined = args
            .iter()
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        return Err(PairError::GitFailed {
            command: format!("git {joined}"),
            code: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    Ok(output)
}

/// 校验目标分支名格式合法且在主仓库中尚未存在。
fn validate_target_branch(repo_root: &Path, target_branch: &str) -> Result<(), PairError> {
    if target_branch.trim().is_empty() {
        return Err(PairError::InvalidBranchName(target_branch.to_owned()));
    }
    let format_status = git_command(repo_root, None)
        .args(["check-ref-format", "--branch", target_branch])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| PairError::io("校验分支名格式失败", e))?;
    if !format_status.success() {
        return Err(PairError::InvalidBranchName(target_branch.to_owned()));
    }

    let ref_name = format!("refs/heads/{target_branch}");
    let exists_status = git_command(repo_root, None)
        .args(["show-ref", "--verify", "--quiet", &ref_name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| PairError::io("检查目标分支是否存在失败", e))?;
    if exists_status.success() {
        return Err(PairError::BranchAlreadyExists(target_branch.to_owned()));
    }
    Ok(())
}

/// 解析基线引用对应的完整提交哈希。
fn resolve_base_oid(repo_root: &Path, base_ref: &str) -> Result<String, PairError> {
    let spec = format!("{base_ref}^{{commit}}");
    let output = git_command(repo_root, None)
        .args(["rev-parse", "--verify", &spec])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| PairError::io("解析基线提交失败", e))?;
    if !output.status.success() {
        return Err(PairError::InvalidBaseRef(base_ref.to_owned()));
    }
    let oid = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if oid.is_empty() {
        return Err(PairError::InvalidBaseRef(base_ref.to_owned()));
    }
    Ok(oid)
}

/// 计算默认的沙盒父目录：`<repo_parent>/<repo_name>.pair`。
fn default_storage_root(repo_root: &Path) -> Result<PathBuf, PairError> {
    let parent = repo_root
        .parent()
        .ok_or_else(|| PairError::SandboxNotFound(repo_root.to_path_buf()))?;
    let name = repo_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repo");
    let root = parent.join(format!("{name}.pair"));
    fs::create_dir_all(&root)
        .map_err(|e| PairError::io(format!("创建默认沙盒根目录 `{}` 失败", root.display()), e))?;
    Ok(root)
}

/// 生成唯一的沙盒会话标识符。
fn next_session_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let pid = std::process::id();
    let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("pair-{millis}-{pid}-{seq}")
}

/// 规范化路径并借助 `winc_config::files::canonicalize` 移除 Windows `\\?\` 逐字前缀，
/// 确保 `git worktree` 参数兼容。
fn normalize_path(path: &Path) -> Result<PathBuf, PairError> {
    winc_config::files::canonicalize(path)
        .map_err(|e| PairError::io(format!("规范化路径 `{}` 失败", path.display()), e))
}

/// 从 `dev-worktree/` 复制非忽略项目文件到纯副本目录（如 `agent-a/` 与 `agent-b/`）。
fn replicate_project_files(dev_dir: &Path, targets: &[&Path]) -> Result<(), PairError> {
    for target in targets {
        fs::create_dir_all(target)
            .map_err(|e| PairError::io(format!("创建副本目录 `{}` 失败", target.display()), e))?;
    }

    let dev_owned = dev_dir.to_path_buf();
    let walker = WalkBuilder::new(dev_dir)
        .hidden(false)
        .git_ignore(true)
        .git_exclude(true)
        .git_global(false)
        .parents(false)
        .require_git(false)
        .filter_entry(move |entry| {
            if entry.path() == dev_owned {
                return true;
            }
            !is_excluded_component(entry.file_name())
        })
        .build();

    for entry in walker {
        let entry = entry.map_err(|e| PairError::WatchError(format!("遍历工作树失败：{e}")))?;
        let path = entry.path();
        if path == dev_dir {
            continue;
        }
        let Ok(rel) = path.strip_prefix(dev_dir) else {
            continue;
        };
        if has_excluded_component(rel) {
            continue;
        }
        let Some(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            for target in targets {
                let dst_dir = target.join(rel);
                fs::create_dir_all(&dst_dir).map_err(|e| {
                    PairError::io(format!("创建副本子目录 `{}` 失败", dst_dir.display()), e)
                })?;
            }
        } else if ft.is_file() {
            for target in targets {
                let dst = target.join(rel);
                if let Some(parent) = dst.parent() {
                    fs::create_dir_all(parent).map_err(|e| {
                        PairError::io(format!("创建目标父目录 `{}` 失败", parent.display()), e)
                    })?;
                }
                fs::copy(path, &dst).map_err(|e| {
                    PairError::io(
                        format!("复制文件 `{}` 到 `{}` 失败", path.display(), dst.display()),
                        e,
                    )
                })?;
            }
        }
    }

    Ok(())
}

/// 在 `dev-worktree/` 中以带超时控制的方式执行验证测试命令。
fn run_shell_command(
    cwd: &Path,
    command_str: &str,
    timeout: Duration,
) -> Result<CommandCheckResult, PairError> {
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("cmd.exe");
        c.args(["/d", "/s", "/c"]);
        c.raw_arg(format!("\"{command_str}\""));
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = Command::new("sh");
        c.args(["-c", command_str]);
        c
    };

    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for var in REPOSITORY_ENV {
        cmd.env_remove(var);
    }
    apply_no_window(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| PairError::io(format!("启动验证命令 `{command_str}` 失败"), e))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stdout_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stderr_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });

    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                let _ = child.kill();
                return Err(PairError::io(
                    format!("等待验证命令 `{command_str}` 结束失败"),
                    e,
                ));
            }
        }
    };

    let stdout = String::from_utf8_lossy(&stdout_handle.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&stderr_handle.join().unwrap_or_default()).into_owned();
    let exit_code = status.and_then(|s| s.code());
    let passed = !timed_out && status.is_some_and(|s| s.success());

    Ok(CommandCheckResult {
        command: command_str.to_owned(),
        exit_code,
        passed,
        stdout,
        stderr,
        timed_out,
    })
}

/// 解析 `git diff --cached --name-status -z` 的 NUL 分隔输出。
fn parse_name_status_z(raw: &[u8]) -> Vec<ChangedFile> {
    let mut parts = raw.split(|&b| b == 0).filter(|s| !s.is_empty());
    let mut out = Vec::new();
    while let Some(status_bytes) = parts.next() {
        let status = String::from_utf8_lossy(status_bytes);
        let first = status.chars().next().unwrap_or('M');
        match first {
            'R' | 'C' => {
                let _old = parts.next();
                if let Some(new_path) = parts.next() {
                    out.push(ChangedFile {
                        path: PathBuf::from(String::from_utf8_lossy(new_path).into_owned()),
                        kind: ChangedFileKind::Renamed,
                    });
                }
            }
            'A' => {
                if let Some(p) = parts.next() {
                    out.push(ChangedFile {
                        path: PathBuf::from(String::from_utf8_lossy(p).into_owned()),
                        kind: ChangedFileKind::Added,
                    });
                }
            }
            'D' => {
                if let Some(p) = parts.next() {
                    out.push(ChangedFile {
                        path: PathBuf::from(String::from_utf8_lossy(p).into_owned()),
                        kind: ChangedFileKind::Deleted,
                    });
                }
            }
            _ => {
                if let Some(p) = parts.next() {
                    out.push(ChangedFile {
                        path: PathBuf::from(String::from_utf8_lossy(p).into_owned()),
                        kind: ChangedFileKind::Modified,
                    });
                }
            }
        }
    }
    out
}

/// 清理 `agent-a/`、`agent-b/`、注销 `dev-worktree/` 并删除整个会话沙盒目录。
fn cleanup_paths(
    repo_root: &Path,
    storage_dir: &Path,
    dev_worktree: &Path,
    agent_a_dir: &Path,
    agent_b_dir: &Path,
) -> Result<(), PairError> {
    if agent_a_dir.exists() {
        remove_dir_with_retry(agent_a_dir)?;
    }
    if agent_b_dir.exists() {
        remove_dir_with_retry(agent_b_dir)?;
    }
    if dev_worktree.exists() {
        let remove_res = run_git(
            repo_root,
            &[
                OsStr::new("worktree"),
                OsStr::new("remove"),
                OsStr::new("--force"),
                dev_worktree.as_os_str(),
            ],
            None,
        );
        if remove_res.is_err() && dev_worktree.exists() {
            remove_dir_with_retry(dev_worktree)?;
            let _ = run_git(
                repo_root,
                &[OsStr::new("worktree"), OsStr::new("prune")],
                None,
            );
        }
    } else {
        let _ = run_git(
            repo_root,
            &[OsStr::new("worktree"), OsStr::new("prune")],
            None,
        );
    }
    if storage_dir.exists() {
        remove_dir_with_retry(storage_dir)?;
    }
    Ok(())
}

/// 带短暂重试的目录删除，应对 Windows 文件索引器或防病毒扫描导致的瞬时句柄占用。
fn remove_dir_with_retry(path: &Path) -> Result<(), PairError> {
    let mut last_err = None;
    for attempt in 0..6 {
        match fs::remove_dir_all(path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                thread::sleep(Duration::from_millis(25 * (attempt + 1)));
            }
        }
    }
    Err(PairError::io(
        format!("删除目录 `{}` 失败", path.display()),
        last_err.unwrap_or_else(|| std::io::Error::other("未知删除错误")),
    ))
}
