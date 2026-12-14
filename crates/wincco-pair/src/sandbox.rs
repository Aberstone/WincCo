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
pub(crate) const EXCLUDED_NAMES: [&str; 9] = [
    ".git",
    ".wincco",
    ".DS_Store",
    "target",
    "node_modules",
    ".venv",
    "dist",
    "build",
    "__pycache__",
];

/// 默认验证命令超时时间（120 秒）。
pub const DEFAULT_VERIFY_TIMEOUT: Duration = Duration::from_secs(120);

/// 写入已退役沙盒目录的墓碑标记文件名，供 [`PairSandbox::sweep_retired_sandboxes`] 延迟回收。
pub const RETIRED_MARKER_FILE: &str = ".winc-pair-retired";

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
    /// 供 `git` 与验证命令继承的额外环境变量（如 macOS 图形界面启动时解析的登录 shell `PATH`）。
    env: Vec<(String, String)>,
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
        Self::create_with_env(repo_root, base_ref, target_branch, storage_root, &[])
    }

    /// 带显式环境变量覆盖创建单工作树三目录沙盒（供 macOS GUI 透传登录 shell `PATH` 等变量）。
    ///
    /// `env` 会应用于沙盒创建、`git` 操作及后续验证命令执行；仓库级 `GIT_*` 内部变量仍会被强制清理。
    ///
    /// # Errors
    ///
    /// 当 `repo_root` 不存在、`target_branch` 非法或已存在、`base_ref` 无法解析、
    /// `git worktree add` 失败或复制副本时发生 I/O 错误时返回 [`PairError`]。
    pub fn create_with_env(
        repo_root: &Path,
        base_ref: Option<&str>,
        target_branch: &str,
        storage_root: Option<&Path>,
        env: &[(String, String)],
    ) -> Result<Self, PairError> {
        if !repo_root.exists() {
            return Err(PairError::SandboxNotFound(repo_root.to_path_buf()));
        }
        let repo_root = normalize_path(repo_root)?;

        validate_target_branch(&repo_root, target_branch, env)?;
        let base_oid = resolve_base_oid(&repo_root, base_ref.unwrap_or("HEAD"), env)?;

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
            env,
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
                env,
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
            env: env.to_vec(),
        })
    }

    /// 返回沙盒为 `git` 与验证命令配置的额外环境变量覆盖表。
    #[must_use]
    pub fn env(&self) -> &[(String, String)] {
        &self.env
    }

    /// 更新沙盒为 `git` 与验证命令配置的额外环境变量覆盖表。
    pub fn set_env(&mut self, env: Vec<(String, String)>) {
        self.env = env;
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
            Some(cmd) if !cmd.trim().is_empty() => Some(run_shell_command(
                &self.dev_worktree,
                cmd,
                timeout,
                &self.env,
            )?),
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

    /// 将 `dev-worktree/` 中的全部改动整理为单个提交，在主仓库创建目标本地分支，并执行尽力而为的沙盒清理。
    ///
    /// 主仓库当前检出的分支及其未提交的工作区文件全程不受影响。
    /// 一旦主仓库 `git branch` 创建成功，后续目录清理采用尽力而为策略，绝不因文件占用而返回错误。
    ///
    /// # Errors
    ///
    /// 当目标分支非法或已存在、相对基线没有改动（[`PairError::EmptyDelivery`]）或 `git commit` /
    /// `git branch` 执行失败时返回 [`PairError`]。
    pub fn deliver_local_branch(
        mut self,
        commit_message: &str,
    ) -> Result<DeliveredBranch, PairError> {
        self.try_deliver_local_branch_with_options(None, commit_message, false)
    }

    /// 借用式交付本地分支：先完成目标分支校验、暂存、提交与创建本地分支，全部成功后再执行尽力而为的沙盒清理。
    ///
    /// 若在创建目标分支前任一步失败，本方法保留完整三目录沙盒与工作树修改内容，方便调用方
    /// 修改提交信息或分支名重试交付，或切回继续开发。一旦 `git branch` 创建成功，绝不因目录清理失败而返回 `Err`。
    ///
    /// # Errors
    ///
    /// 当目标分支非法或已存在、相对基线没有改动（[`PairError::EmptyDelivery`]）或 `git commit` /
    /// `git branch` 执行失败时返回 [`PairError`]。
    pub fn try_deliver_local_branch(
        &self,
        commit_message: &str,
    ) -> Result<DeliveredBranch, PairError> {
        let delivered = self.deliver_git_branch_core(&self.target_branch, commit_message)?;
        self.retire_and_cleanup_best_effort(false);
        Ok(delivered)
    }

    /// 带选项的借用式交付本地分支：支持临时覆写目标分支名、幂等复用/修订提交，并在分支创建成功后
    /// 根据 `keep_dev_worktree` 执行非阻塞尽力而为清理。
    ///
    /// - `target_branch_override`：当为 `Some(name)` 时改用新的目标分支名（解决分支重名碰撞时无需重建沙盒），
    ///   分支创建成功后会同步更新 `self.target_branch()`；
    /// - `keep_dev_worktree`：为 `true` 时保留 `dev-worktree/` 原样不动（保护用户已打开的查看/监视标签页），
    ///   仅写入 `.winc-pair-retired` 墓碑并尽力删除 `agent-a/` 与 `agent-b/`；
    /// - 一旦 `git branch` 在主仓库创建成功，**绝不**因目录锁占用（如 Windows `os error 32`）返回错误。
    ///
    /// # Errors
    ///
    /// 当目标分支非法或已存在、相对基线没有改动（[`PairError::EmptyDelivery`]）或 `git commit` /
    /// `git branch` 执行失败时返回 [`PairError`]。
    pub fn try_deliver_local_branch_with_options(
        &mut self,
        target_branch_override: Option<&str>,
        commit_message: &str,
        keep_dev_worktree: bool,
    ) -> Result<DeliveredBranch, PairError> {
        let delivered = self.deliver_git_branch_only(target_branch_override, commit_message)?;
        self.retire_and_cleanup_best_effort(keep_dev_worktree);
        Ok(delivered)
    }

    /// 仅执行原子 Git 分支交付（校验分支、幂等生成单提交、在主仓库创建目标分支），不清理任何目录。
    ///
    /// 供 [`crate::PairSession::try_deliver_branch_with_options`] 在分支成功落盘后再依次停止文件监视器、
    /// 同步关闭两个智能体进程并调用 [`Self::retire_and_cleanup_best_effort`]。
    ///
    /// - 若先前尝试已将 `dev-worktree` 的 `HEAD` 移至 `base_oid` 之外，则自动复用/修订该单个提交
    ///   （`git commit --amend -m <commit_message>`），避免重试改名时误报 [`PairError::EmptyDelivery`]；
    /// - 若 `git branch` 创建失败，会自动执行 `git reset --mixed <base_oid>` 回滚 `dev-worktree` 的 `HEAD`
    ///   以保留全部代码改动供后续重试。
    ///
    /// # Errors
    ///
    /// 当目标分支非法或已存在、相对基线没有改动（[`PairError::EmptyDelivery`]）或 `git commit` /
    /// `git branch` 执行失败时返回 [`PairError`]。
    pub fn deliver_git_branch_only(
        &mut self,
        target_branch_override: Option<&str>,
        commit_message: &str,
    ) -> Result<DeliveredBranch, PairError> {
        let effective_branch = target_branch_override
            .map(str::to_owned)
            .unwrap_or_else(|| self.target_branch.clone());
        let delivered = self.deliver_git_branch_core(&effective_branch, commit_message)?;
        self.target_branch = effective_branch;
        Ok(delivered)
    }

    /// 尽力而为删除 `agent-a/` 与 `agent-b/` 两个纯文件副本目录；忽略瞬时锁或权限错误，永不失败。
    pub fn cleanup_agent_dirs_best_effort(&self) {
        if self.agent_a_dir.exists() {
            let _ = remove_dir_with_retry(&self.agent_a_dir);
        }
        if self.agent_b_dir.exists() {
            let _ = remove_dir_with_retry(&self.agent_b_dir);
        }
    }

    /// 将当前沙盒标记为已退役（写入 `.winc-pair-retired` 墓碑）并执行非阻塞尽力而为清理。
    ///
    /// 1. 先在 `storage_dir` 写入 `.winc-pair-retired` 墓碑标记，确保后续延迟 GC 可识别并回收；
    /// 2. 尽力删除 `agent-a/` 与 `agent-b/`；
    /// 3. 若 `keep_dev_worktree` 为 `true`，完全不触碰 `dev-worktree/`，保护已打开的编辑器标签页、
    ///    LSP 与外部监视器；若为 `false`，则尽力注销并删除 `dev-worktree/`（遇到 Windows `os error 32`
    ///    等锁占用时静默吞掉错误，留给 [`Self::sweep_retired_sandboxes`] 稍后回收）；
    /// 4. 仅当三个子目录全部不存在时才删除整个 `storage_dir`（连同墓碑一并清除）。
    pub fn retire_and_cleanup_best_effort(&self, keep_dev_worktree: bool) {
        self.write_retired_marker();
        self.cleanup_agent_dirs_best_effort();

        if !keep_dev_worktree {
            if self.dev_worktree.exists() {
                let remove_res = run_git(
                    &self.repo_root,
                    &[
                        OsStr::new("worktree"),
                        OsStr::new("remove"),
                        OsStr::new("--force"),
                        self.dev_worktree.as_os_str(),
                    ],
                    None,
                    &self.env,
                );
                if remove_res.is_err() && self.dev_worktree.exists() {
                    let _ = remove_dir_with_retry(&self.dev_worktree);
                    let _ = run_git(
                        &self.repo_root,
                        &[OsStr::new("worktree"), OsStr::new("prune")],
                        None,
                        &self.env,
                    );
                }
            } else {
                let _ = run_git(
                    &self.repo_root,
                    &[OsStr::new("worktree"), OsStr::new("prune")],
                    None,
                    &self.env,
                );
            }
        }

        if !self.agent_a_dir.exists()
            && !self.agent_b_dir.exists()
            && !self.dev_worktree.exists()
            && self.storage_dir.exists()
        {
            let _ = remove_dir_with_retry(&self.storage_dir);
        }
    }

    /// 延迟非阻塞垃圾回收：扫描已写入 `.winc-pair-retired` 墓碑的历史退役沙盒并尽力清理。
    ///
    /// - 仅扫描 `<storage_parent>/pair-*` 中存在 `.winc-pair-retired` 文件的目录，绝不触碰活跃会话；
    /// - 凡 `dev-worktree` 与 `protected_paths` 中任意路径相同或是其祖先目录（例如用户仍打开的标签页、
    ///   工作区根目录或终端），跳过 `dev-worktree/` 与会话目录（仍会顺带清理残留的 `agent-a/`、`agent-b/`）；
    /// - 单次非阻塞尝试，忽略任何仍被外部进程占用的锁错误；若有任意工作树被成功删除，则在末尾执行
    ///   一次 `git worktree prune`。
    /// - 返回本次完全回收删除的退役沙盒目录数量。
    #[must_use]
    pub fn sweep_retired_sandboxes(
        repo_root: &Path,
        storage_root: Option<&Path>,
        protected_paths: &[PathBuf],
    ) -> usize {
        Self::sweep_retired_sandboxes_with_env(repo_root, storage_root, protected_paths, &[])
    }

    /// 带显式环境变量覆盖执行延迟非阻塞垃圾回收（供 macOS GUI 透传登录 shell `PATH`）。
    #[must_use]
    pub fn sweep_retired_sandboxes_with_env(
        repo_root: &Path,
        storage_root: Option<&Path>,
        protected_paths: &[PathBuf],
        env: &[(String, String)],
    ) -> usize {
        let Ok(norm_repo) = normalize_path(repo_root) else {
            return 0;
        };
        let storage_parent = match storage_root {
            Some(root) => {
                if !root.is_dir() {
                    return 0;
                }
                normalize_path(root).unwrap_or_else(|_| root.to_path_buf())
            }
            None => {
                let Some(default_dir) = existing_default_storage_root(&norm_repo) else {
                    return 0;
                };
                default_dir
            }
        };

        let norm_protected: Vec<PathBuf> = protected_paths
            .iter()
            .map(|p| normalize_path_best_effort(p))
            .collect();

        let Ok(entries) = fs::read_dir(&storage_parent) else {
            return 0;
        };

        let mut swept = 0usize;
        let mut any_worktree_removed = false;

        for entry in entries.flatten() {
            let entry_path = entry.path();
            if !entry_path.is_dir() {
                continue;
            }
            let Some(name) = entry_path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.starts_with("pair-") {
                continue;
            }
            let marker = entry_path.join(RETIRED_MARKER_FILE);
            if !marker.is_file() {
                continue;
            }

            let agent_a = entry_path.join("agent-a");
            let agent_b = entry_path.join("agent-b");
            let dev_worktree = entry_path.join("dev-worktree");

            if agent_a.exists() {
                let _ = fs::remove_dir_all(&agent_a);
            }
            if agent_b.exists() {
                let _ = fs::remove_dir_all(&agent_b);
            }

            let norm_dev = normalize_path_best_effort(&dev_worktree);
            if is_dev_worktree_protected(&norm_dev, &norm_protected) {
                continue;
            }

            if dev_worktree.exists() {
                let remove_res = run_git(
                    &norm_repo,
                    &[
                        OsStr::new("worktree"),
                        OsStr::new("remove"),
                        OsStr::new("--force"),
                        dev_worktree.as_os_str(),
                    ],
                    None,
                    env,
                );
                if remove_res.is_err() && dev_worktree.exists() {
                    let _ = fs::remove_dir_all(&dev_worktree);
                }
                if !dev_worktree.exists() {
                    any_worktree_removed = true;
                }
            }

            if !agent_a.exists() && !agent_b.exists() && !dev_worktree.exists() {
                let _ = fs::remove_dir_all(&entry_path);
                if !entry_path.exists() {
                    swept += 1;
                }
            }
        }

        if any_worktree_removed {
            let _ = run_git(
                &norm_repo,
                &[OsStr::new("worktree"), OsStr::new("prune")],
                None,
                env,
            );
        }

        swept
    }

    /// 取消结对会话时退役并尽力清理整个三目录沙盒，并从主仓库注销 `dev-worktree/`。
    ///
    /// 采用非致命尽力而为清理：若外部进程正占用 `dev-worktree/`，会保留 `.winc-pair-retired`
    /// 墓碑供后续延迟回收而不会抛出错误。
    ///
    /// # Errors
    ///
    /// 为保持调用方兼容性保留 `Result` 返回类型；当前采用尽力而为退役清理，始终返回 `Ok(())`。
    pub fn cleanup(self) -> Result<(), PairError> {
        self.retire_and_cleanup_best_effort(false);
        Ok(())
    }

    /// 在 `dev-worktree/` 中执行原子提交与主仓库分支创建核心流程（不触碰目录清理）。
    fn deliver_git_branch_core(
        &self,
        effective_branch: &str,
        commit_message: &str,
    ) -> Result<DeliveredBranch, PairError> {
        validate_target_branch(&self.repo_root, effective_branch, &self.env)?;

        let head_out = run_git(
            &self.dev_worktree,
            &[OsStr::new("rev-parse"), OsStr::new("HEAD")],
            None,
            &self.env,
        )?;
        let current_head = String::from_utf8_lossy(&head_out.stdout).trim().to_owned();
        let already_committed_ahead = current_head != self.base_oid;

        self.stage_all_excluding_macos_metadata(None)?;

        let staged_clean = git_command(&self.dev_worktree, None, &self.env)
            .args(["diff", "--cached", "--quiet"])
            .status()
            .map_err(|e| PairError::io("检查暂存区改动失败", e))?;

        if staged_clean.success() {
            if !already_committed_ahead {
                return Err(PairError::EmptyDelivery);
            }
            // 先前尝试已形成相对 `base_oid` 的单个提交：幂等修订提交信息以复用该提交，
            // 避免因重命名目标分支重试时误报 `EmptyDelivery`。
            run_git(
                &self.dev_worktree,
                &[
                    OsStr::new("commit"),
                    OsStr::new("--amend"),
                    OsStr::new("-m"),
                    OsStr::new(commit_message),
                ],
                None,
                &self.env,
            )?;
        } else if already_committed_ahead {
            run_git(
                &self.dev_worktree,
                &[
                    OsStr::new("commit"),
                    OsStr::new("--amend"),
                    OsStr::new("-m"),
                    OsStr::new(commit_message),
                ],
                None,
                &self.env,
            )?;
        } else {
            run_git(
                &self.dev_worktree,
                &[
                    OsStr::new("commit"),
                    OsStr::new("-m"),
                    OsStr::new(commit_message),
                ],
                None,
                &self.env,
            )?;
        }

        let commit_out = run_git(
            &self.dev_worktree,
            &[OsStr::new("rev-parse"), OsStr::new("HEAD")],
            None,
            &self.env,
        )?;
        let commit_oid = String::from_utf8_lossy(&commit_out.stdout)
            .trim()
            .to_owned();

        if let Err(err) = run_git(
            &self.repo_root,
            &[
                OsStr::new("branch"),
                OsStr::new(effective_branch),
                OsStr::new(&commit_oid),
            ],
            None,
            &self.env,
        ) {
            let _ = run_git(
                &self.dev_worktree,
                &[
                    OsStr::new("reset"),
                    OsStr::new("--mixed"),
                    OsStr::new(&self.base_oid),
                ],
                None,
                &self.env,
            );
            return Err(err);
        }

        Ok(DeliveredBranch {
            repo_root: self.repo_root.clone(),
            target_branch: effective_branch.to_owned(),
            base_oid: self.base_oid.clone(),
            commit_oid,
            commit_message: commit_message.to_owned(),
        })
    }

    /// 暂存 `dev-worktree/` 的全部工作区改动，并自动撤销任何新增的 macOS Finder 元数据文件
    /// （`.DS_Store`、`._*` `AppleDouble`），确保它们不会进入交付预览或最终本地分支提交。
    fn stage_all_excluding_macos_metadata(
        &self,
        temp_index: Option<&Path>,
    ) -> Result<(), PairError> {
        run_git(
            &self.dev_worktree,
            &[OsStr::new("add"), OsStr::new("-A")],
            temp_index,
            &self.env,
        )?;

        let staged = run_git(
            &self.dev_worktree,
            &[
                OsStr::new("diff"),
                OsStr::new("--cached"),
                OsStr::new("--name-only"),
                OsStr::new("-z"),
                OsStr::new(&self.base_oid),
            ],
            temp_index,
            &self.env,
        )?;

        let metadata_paths: Vec<PathBuf> = staged
            .stdout
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|raw| PathBuf::from(String::from_utf8_lossy(raw).into_owned()))
            .filter(|rel| is_macos_metadata_path(rel))
            .collect();

        if !metadata_paths.is_empty() {
            let mut reset_args: Vec<&OsStr> = Vec::with_capacity(metadata_paths.len() + 4);
            reset_args.push(OsStr::new("reset"));
            reset_args.push(OsStr::new("-q"));
            reset_args.push(OsStr::new(&self.base_oid));
            reset_args.push(OsStr::new("--"));
            for path in &metadata_paths {
                reset_args.push(path.as_os_str());
            }
            let _ = run_git(&self.dev_worktree, &reset_args, temp_index, &self.env);
        }

        Ok(())
    }

    /// 在 `storage_dir` 写入 `.winc-pair-retired` 墓碑标记文件（尽力而为，忽略 I/O 错误）。
    fn write_retired_marker(&self) {
        if !self.storage_dir.exists() {
            return;
        }
        let retired_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let payload = format!(
            "repo_root={}\ndev_worktree={}\ntarget_branch={}\nretired_at_ms={retired_at_ms}\n",
            self.repo_root.display(),
            self.dev_worktree.display(),
            self.target_branch,
        );
        let _ = fs::write(self.storage_dir.join(RETIRED_MARKER_FILE), payload);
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
                &self.env,
            )?;
            self.stage_all_excluding_macos_metadata(Some(&tmp_index))?;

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
                &self.env,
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
                &self.env,
            )?;
            let unified_diff = String::from_utf8_lossy(&diff_out.stdout).into_owned();
            Ok((changed_files, unified_diff))
        })();

        let _ = fs::remove_file(&tmp_index);
        result
    }
}

/// 判断文件名是否为 macOS `AppleDouble` 资源分叉元数据文件（`._*`）。
fn is_apple_double_name(name: &str) -> bool {
    name.starts_with("._") && name.len() > 2
}

/// 判断相对路径中是否包含 macOS Finder 元数据文件（`.DS_Store` 或 `._*`）。
fn is_macos_metadata_path(rel_path: &Path) -> bool {
    rel_path.components().any(|c| {
        c.as_os_str()
            .to_str()
            .is_some_and(|s| s == ".DS_Store" || is_apple_double_name(s))
    })
}

/// 判断给定路径是否为副本复制与同步应排除的目录或文件。
pub(crate) fn is_excluded_component(name: &OsStr) -> bool {
    let Some(s) = name.to_str() else {
        return false;
    };
    EXCLUDED_NAMES.contains(&s) || is_apple_double_name(s)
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

/// 构造已应用环境覆盖、清理继承 `GIT_*` 环境变量并启用无窗口标志的 `git` 命令。
fn git_command(cwd: &Path, temp_index: Option<&Path>, env: &[(String, String)]) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(cwd);
    for (k, v) in env {
        cmd.env(k, v);
    }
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
fn run_git(
    cwd: &Path,
    args: &[&OsStr],
    temp_index: Option<&Path>,
    env: &[(String, String)],
) -> Result<Output, PairError> {
    let mut cmd = git_command(cwd, temp_index, env);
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
fn validate_target_branch(
    repo_root: &Path,
    target_branch: &str,
    env: &[(String, String)],
) -> Result<(), PairError> {
    if target_branch.trim().is_empty() {
        return Err(PairError::InvalidBranchName(target_branch.to_owned()));
    }
    let format_status = git_command(repo_root, None, env)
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
    let exists_status = git_command(repo_root, None, env)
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
fn resolve_base_oid(
    repo_root: &Path,
    base_ref: &str,
    env: &[(String, String)],
) -> Result<String, PairError> {
    let spec = format!("{base_ref}^{{commit}}");
    let output = git_command(repo_root, None, env)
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
    normalize_path(&root)
}

/// 查找默认沙盒父目录 `<repo_parent>/<repo_name>.pair`（不自动创建）。
fn existing_default_storage_root(repo_root: &Path) -> Option<PathBuf> {
    let parent = repo_root.parent()?;
    let name = repo_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repo");
    let root = parent.join(format!("{name}.pair"));
    if root.is_dir() {
        Some(normalize_path_best_effort(&root))
    } else {
        None
    }
}

/// 尽力规范化路径（目录已删除或叶文件尚未存在时，规范化最深已存在祖先目录以消除 macOS `/var` 符号链接差异）。
pub(crate) fn normalize_path_best_effort(path: &Path) -> PathBuf {
    if let Ok(canon) = winc_config::files::canonicalize(path) {
        return canon;
    }
    let mut existing = path.to_path_buf();
    let mut tail = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            return path.to_path_buf();
        };
        tail.push(name.to_os_string());
        if !existing.pop() {
            return path.to_path_buf();
        }
    }
    let Ok(mut base) = winc_config::files::canonicalize(&existing) else {
        return path.to_path_buf();
    };
    for part in tail.into_iter().rev() {
        base.push(part);
    }
    base
}

/// 判断退役沙盒的 `dev-worktree` 是否被任意受保护路径（打开的标签页、工作区或终端）引用。
fn is_dev_worktree_protected(dev_worktree: &Path, protected_paths: &[PathBuf]) -> bool {
    let dev_key = comparable_path_key(dev_worktree);
    if dev_key.is_empty() {
        return false;
    }
    let dev_prefix = format!("{dev_key}/");
    protected_paths.iter().any(|prot| {
        let prot_key = comparable_path_key(prot);
        prot_key == dev_key || prot_key.starts_with(&dev_prefix)
    })
}

/// 生成跨平台统一分隔符的路径比较键（Windows 与 macOS 默认文件系统均不区分大小写）。
fn comparable_path_key(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let trimmed = s.trim_end_matches('/');
    #[cfg(any(windows, target_os = "macos"))]
    {
        trimmed.to_ascii_lowercase()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        trimmed.to_owned()
    }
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
    env: &[(String, String)],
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
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut c, 0);
        c
    };

    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    for var in REPOSITORY_ENV {
        cmd.env_remove(var);
    }
    apply_no_window(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| PairError::io(format!("启动验证命令 `{command_str}` 失败"), e))?;
    #[cfg(unix)]
    let pgid = libc::pid_t::try_from(child.id()).ok();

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
                    #[cfg(unix)]
                    if let Some(group) = pgid {
                        kill_unix_process_group(group);
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    #[cfg(unix)]
                    if let Some(group) = pgid {
                        wait_unix_process_group_empty(
                            group,
                            Instant::now() + Duration::from_secs(1),
                        );
                    }
                    break None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                #[cfg(unix)]
                if let Some(group) = pgid {
                    kill_unix_process_group(group);
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err(PairError::io(
                    format!("等待验证命令 `{command_str}` 结束失败"),
                    e,
                ));
            }
        }
    };

    // 验证命令正常退出后，也清理可能遗留并占用管道写端的后台孙进程，防止读线程永久阻塞。
    #[cfg(unix)]
    if !timed_out
        && let Some(group) = pgid
        && may_signal_unix_group(group)
    {
        kill_unix_process_group(group);
        wait_unix_process_group_empty(group, Instant::now() + Duration::from_millis(500));
    }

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

/// 向 Unix 独立进程组 `-group` 发送 `SIGKILL`，终止验证壳及其派生的全部子进程。
#[cfg(unix)]
#[allow(
    unsafe_code,
    reason = "超时或结束时通过 Unix 进程组终止验证命令及其全部子进程"
)]
fn kill_unix_process_group(group: libc::pid_t) {
    if group > 0 {
        // SAFETY: 负 PID 指向独立进程组，`kill` 仅发送信号，不访问调用方内存。
        unsafe { libc::kill(-group, libc::SIGKILL) };
    }
}

/// 判断已回收组长的进程组是否可安全发信号（组长 PID 未被其他新进程复用）。
#[cfg(unix)]
#[allow(unsafe_code, reason = "查询已回收进程组组长 PID 是否已被复用")]
fn may_signal_unix_group(group: libc::pid_t) -> bool {
    if group <= 0 {
        return false;
    }
    // SAFETY: `getpgid` 仅做只读查询，不访问调用方内存。
    let pgid = unsafe { libc::getpgid(group) };
    pgid == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// 轮询 Unix 独立进程组 `-group` 直到 `kill(-group, 0)` 返回 `ESRCH` 或超过 `deadline`。
#[cfg(unix)]
#[allow(unsafe_code, reason = "轮询验证命令的独立进程组是否已全部退出")]
fn wait_unix_process_group_empty(group: libc::pid_t, deadline: Instant) {
    if group <= 0 {
        return;
    }
    loop {
        // SAFETY: 信号 0 仅探测进程组是否存在存活成员。
        let rc = unsafe { libc::kill(-group, 0) };
        if rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            return;
        }
        if Instant::now() >= deadline {
            return;
        }
        if rc == 0 {
            kill_unix_process_group(group);
        }
        thread::sleep(Duration::from_millis(10));
    }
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
    env: &[(String, String)],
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
            env,
        );
        if remove_res.is_err() && dev_worktree.exists() {
            remove_dir_with_retry(dev_worktree)?;
            let _ = run_git(
                repo_root,
                &[OsStr::new("worktree"), OsStr::new("prune")],
                None,
                env,
            );
        }
    } else {
        let _ = run_git(
            repo_root,
            &[OsStr::new("worktree"), OsStr::new("prune")],
            None,
            env,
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
