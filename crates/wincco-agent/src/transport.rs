//! 进程启动、跨平台进程树清理、标准错误尾部缓冲、工作区路径隔离与版本/可执行文件解析。
//!
//! - Windows 上子进程以 `CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP` 启动并绑定到
//!   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 作业对象；主动终止时还会尝试调用 `taskkill /PID <pid> /T /F`
//!   并终止整个作业对象，确保 `.cmd` 或 Node 包装脚本派生的子进程不会被孤立残留。
//! - Unix / macOS 上子进程以独立进程组（`process_group(0)`）启动，终止时向 `-pgid` 发送
//!   `SIGKILL` 并轮询 `kill(-pgid, 0)` 直到返回 `ESRCH`，确保孙进程树全部退出后再返回。

use std::collections::BTreeMap;
#[cfg(windows)]
use std::ffi::OsStr;
#[cfg(not(windows))]
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime};

use crate::types::AgentError;

/// 标准错误尾部缓冲保留的最大字节数（16 KiB）。
const MAX_STDERR_TAIL_BYTES: usize = 16 << 10;

/// 子进程与作业对象退出后，从管道读取线程接收剩余字节的最大等待时长。
const STREAM_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

/// 已启动的智能体子进程及其进程树控制器。
///
/// 释放（`Drop`）时会自动终止整个进程树并等待回收子进程，防止孤儿进程驻留。
pub(crate) struct ManagedProcess {
    /// 底层子进程句柄。
    child: Child,
    /// 是否已经执行过进程树终止，避免重复向可能已被复用的 PID 发信号。
    killed: bool,
    /// Unix 下仅在 `kill()` 确认进程组归属并实际发送过 `SIGKILL` 后记录目标 PGID，
    /// 避免在 PID 复用被拒绝后仍对无关进程组轮询或发信号。
    #[cfg(unix)]
    signaled_group: Option<libc::pid_t>,
    /// Windows 作业对象句柄；关闭或显式终止时会一并结束所有派生进程。
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
}

/// 进程退出状态摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessExit {
    /// 是否以退出码 0 正常退出。
    pub success: bool,
    /// 人类可读的退出状态描述。
    pub status: String,
}

impl From<ExitStatus> for ProcessExit {
    fn from(status: ExitStatus) -> Self {
        Self {
            success: status.success(),
            status: status.to_string(),
        }
    }
}

impl ManagedProcess {
    /// 以无控制台窗口、独立进程组和管道化 `stdin`/`stdout`/`stderr` 启动普通子进程（原样保留调用方环境）。
    ///
    /// 支持 Windows 下的 `.exe`、`.cmd` 与 `.bat` 目标。
    ///
    /// # Errors
    ///
    /// 当进程无法创建或管道分配失败时返回底层 [`io::Error`]。
    pub(crate) fn spawn(
        program: &Path,
        args: &[String],
        cwd: &Path,
        env_overrides: &[(String, String)],
    ) -> io::Result<Self> {
        let command = build_command(program, args, Some(cwd), env_overrides);
        Self::spawn_configured(command)
    }

    /// 启动智能体 CLI / 包装脚本子进程（在 Unix 上按需向 `PATH` 尾部补全脚本所在目录与 `node` 目录）。
    ///
    /// # Errors
    ///
    /// 当进程无法创建或管道分配失败时返回底层 [`io::Error`]。
    pub(crate) fn spawn_agent(
        program: &Path,
        args: &[String],
        cwd: &Path,
        env_overrides: &[(String, String)],
    ) -> io::Result<Self> {
        let command = build_agent_command(program, args, Some(cwd), env_overrides);
        Self::spawn_configured(command)
    }

    fn spawn_configured(mut command: Command) -> io::Result<Self> {
        configure_background_process(&mut command);

        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = spawn_command_retry_busy(&mut command)?;

        #[cfg(windows)]
        let job = job_for(&child);

        Ok(Self {
            child,
            killed: false,
            #[cfg(unix)]
            signaled_group: None,
            #[cfg(windows)]
            job,
        })
    }

    /// 取出子进程的 `stdin` 写入管道。
    pub(crate) fn take_stdin(&mut self) -> Option<std::process::ChildStdin> {
        self.child.stdin.take()
    }

    /// 取出子进程的 `stdout` 读取管道。
    pub(crate) fn take_stdout(&mut self) -> Option<std::process::ChildStdout> {
        self.child.stdout.take()
    }

    /// 取出子进程的 `stderr` 读取管道。
    pub(crate) fn take_stderr(&mut self) -> Option<std::process::ChildStderr> {
        self.child.stderr.take()
    }

    /// 返回子进程的本机 PID。
    #[cfg(test)]
    #[must_use]
    pub(crate) fn pid(&self) -> u32 {
        self.child.id()
    }

    /// 非阻塞检查子进程是否已退出。
    ///
    /// # Errors
    ///
    /// 无法查询操作系统进程状态时返回错误。
    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ProcessExit>> {
        Ok(self.child.try_wait()?.map(ProcessExit::from))
    }

    /// 阻塞等待子进程退出并返回状态。
    ///
    /// # Errors
    ///
    /// 等待失败时返回错误。
    #[cfg(test)]
    pub(crate) fn wait(&mut self) -> io::Result<ProcessExit> {
        Ok(self.child.wait()?.into())
    }

    /// 终止子进程及其派生的整个进程树；多次调用幂等。
    pub(crate) fn kill(&mut self) {
        if std::mem::replace(&mut self.killed, true) {
            return;
        }
        let reaped = matches!(self.child.try_wait(), Ok(Some(_)));

        #[cfg(windows)]
        {
            // 优先直接通过内核作业对象瞬时终止整棵进程树；未绑定作业对象或终止失败时无条件回退 `taskkill`，
            // 确保 `.cmd` 包装进程即使已提前退出，其派生的孙进程树仍会被清理。
            let terminated_via_job = terminate_job(self.job.as_ref());
            if !terminated_via_job {
                let mut taskkill = Command::new("taskkill");
                taskkill
                    .args(["/PID", &self.child.id().to_string(), "/T", "/F"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                configure_no_window(&mut taskkill);
                let _ = taskkill.status();
            }
        }

        #[cfg(unix)]
        if let Ok(group) = libc::pid_t::try_from(self.child.id()) {
            self.signaled_group = kill_unix_group_if_allowed(group, reaped);
        }

        if !reaped {
            let _ = self.child.kill();
        }
    }

    /// 终止子进程及其整个进程树，并同步等待直属子进程及全部后代进程彻底退出。
    ///
    /// - Windows 上 `TerminateJobObject` 属于异步内核操作；轮询 `QueryInformationJobObject`
    ///   直到 `ActiveProcesses == 0` 可保证所有后代进程（如 `cmd.exe`、`node.exe`、`codex.exe`、
    ///   `agy.exe`、终端工具）彻底释放 `cwd` 目录句柄，避免紧随其后的目录清理触发 `os error 32`。
    /// - Unix / macOS 上仅当 `kill()` 确认进程组未被 PID 复用并向 `-pgid` 发送 `SIGKILL` 后，
    ///   才在回收直属子进程之后只读轮询 `kill(-pgid, 0)` 直到返回 `ESRCH`，确保组内所有孙进程彻底退出。
    pub(crate) fn kill_and_wait(&mut self, timeout: Duration) {
        self.kill();
        let deadline = Instant::now() + timeout;
        #[cfg(unix)]
        let mut child_reaped = false;

        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => {
                    #[cfg(unix)]
                    {
                        child_reaped = true;
                    }
                    break;
                }
                Err(_) => break,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }

        #[cfg(windows)]
        wait_job_empty(self.job.as_ref(), deadline);

        #[cfg(unix)]
        if let Some(pgid) = self.signaled_group.take() {
            wait_process_group_empty(pgid, child_reaped, deadline);
        }
    }
}

impl Drop for ManagedProcess {
    fn drop(&mut self) {
        self.kill_and_wait(Duration::from_secs(2));
    }
}

/// 启动子进程；在 Linux 多线程并发 `fork`/`exec` 窗口中若短暂命中 `ETXTBSY`（`ExecutableFileBusy`），
/// 执行短时指数退避重试，避免因兄弟线程尚未完成 `execve` 释放 `O_CLOEXEC` 写句柄而偶发启动失败。
fn spawn_command_retry_busy(command: &mut Command) -> io::Result<Child> {
    #[cfg(target_os = "linux")]
    {
        let mut delay_ms = 5u64;
        for attempt in 0..6 {
            match command.spawn() {
                Ok(child) => return Ok(child),
                Err(err) if err.raw_os_error() == Some(libc::ETXTBSY) && attempt < 5 => {
                    std::thread::sleep(Duration::from_millis(delay_ms));
                    delay_ms *= 2;
                }
                Err(err) => return Err(err),
            }
        }
    }
    command.spawn()
}

/// 构造待执行的 [`Command`]，并在保留宿主环境的前提下原样合并环境变量覆盖项（不修改 `PATH`）。
///
/// Windows 下对 `.cmd` / `.bat` 包装脚本使用 `Command::new(program)`，由 Rust 标准库按
/// 安全转义规则经由 `cmd.exe` 启动，同时保证 `stdin`/`stdout`/`stderr` 管道直连。
pub(crate) fn build_command(
    program: &Path,
    args: &[String],
    cwd: Option<&Path>,
    env_overrides: &[(String, String)],
) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    if !env_overrides.is_empty() {
        for (key, value) in env_overrides {
            cmd.env(key, value);
        }
    }
    cmd
}

/// 构造用于智能体 CLI 启动与版本/登录探测的 [`Command`]。
///
/// Unix 下若通过回退路径解析到不在当前 `PATH` 中的包装脚本（如 Linux 桌面启动器最小 `PATH` 下
/// 的 pnpm/npm `codex` 脚本），在完整保留原始 `PATH` 字节（含非 UTF-8 项与空当前目录项）的前提下，
/// 仅向 `PATH` 末尾追加脚本所在目录及可发现的 `node` 目录。
pub(crate) fn build_agent_command(
    program: &Path,
    args: &[String],
    cwd: Option<&Path>,
    env_overrides: &[(String, String)],
) -> Command {
    #[cfg_attr(windows, allow(unused_mut))]
    let mut cmd = build_command(program, args, cwd, env_overrides);
    #[cfg(not(windows))]
    if let Some(augmented_path) = augmented_unix_path(program, env_overrides) {
        cmd.env("PATH", augmented_path);
    }
    cmd
}

/// 在 Unix 版本管理器目录中扫描子目录并按语义化版本号降序（同版本按目录名降序）拼接后缀路径。
#[cfg(not(windows))]
pub(crate) fn sorted_semver_subdirs(versions_dir: &Path, tail: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(versions_dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<(Option<SemVer>, String, PathBuf)> = entries
        .flatten()
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let ver = SemVer::parse_from_output(&name);
            (ver, name, entry.path().join(tail))
        })
        .collect();
    dirs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    dirs.into_iter().map(|(_, _, path)| path).collect()
}

/// 读取合并后的原始操作系统环境变量值（覆盖列表优先于当前进程环境，保留非 UTF-8 字节）。
#[cfg(not(windows))]
fn effective_env_os(env_overrides: &[(String, String)], key: &str) -> Option<OsString> {
    for (k, v) in env_overrides.iter().rev() {
        if k == key {
            return Some(OsString::from(v));
        }
    }
    std::env::var_os(key)
}

/// 为 Unix 智能体包装脚本（如 pnpm/npm shim）按需补全 `PATH` 尾部目录。
///
/// 以原始 [`OsString`] 读取并保留调用方 `PATH`（不丢弃非 UTF-8 目录或空当前目录项），仅向末尾追加
/// 尚未包含的 `program` 所在目录；若当前 `PATH` 中缺少可执行的 `node`，再补充解析到的规范父目录或
/// 常见用户态/系统态 `node` 目录，避免 `.desktop` / AppImage 最小环境下 `exec node` 失败。
#[cfg(not(windows))]
fn augmented_unix_path(program: &Path, env_overrides: &[(String, String)]) -> Option<OsString> {
    let current_path = effective_env_os(env_overrides, "PATH");
    augmented_unix_path_from(current_path.as_deref(), program, env_overrides)
}

/// Unix `PATH` 未设置时 POSIX / glibc 默认的系统命令搜索路径。
#[cfg(not(windows))]
const DEFAULT_UNIX_SYSTEM_PATH: &str = "/usr/bin:/bin";

/// 校验单个候选目录能否作为独立条目合法编码进 `PATH`（例如拒绝含 `:` 的 Unix 目录名）。
#[cfg(not(windows))]
fn is_valid_path_entry(dir: &Path) -> bool {
    !dir.as_os_str().is_empty() && std::env::join_paths([dir]).is_ok()
}

/// 以显式传入的 `current_path`（[`OsStr`](std::ffi::OsStr)）计算尾部追加后的 Unix `PATH`。
///
/// - `Some("")` 保留原始单条空当前目录项（追加为 `:<extra>`）；
/// - `None`（未设置 `PATH`）以系统默认路径 `/usr/bin:/bin` 作为前缀再追加，防止隐藏系统解释器；
/// - 每个待追加目录先经 `std::env::join_paths` 校验，跳过无法编码的目录（如含 `:` 的路径）。
#[cfg(not(windows))]
fn augmented_unix_path_from(
    current_path: Option<&std::ffi::OsStr>,
    program: &Path,
    env_overrides: &[(String, String)],
) -> Option<OsString> {
    let base: &std::ffi::OsStr =
        current_path.unwrap_or_else(|| std::ffi::OsStr::new(DEFAULT_UNIX_SYSTEM_PATH));
    let existing_dirs: Vec<PathBuf> = std::env::split_paths(base).collect();
    let mut extras: Vec<PathBuf> = Vec::new();

    if let Some(parent) = program.parent()
        && parent.is_absolute()
        && is_valid_path_entry(parent)
        && !existing_dirs.iter().any(|d| d == parent)
    {
        extras.push(parent.to_path_buf());
    }

    let has_node = existing_dirs
        .iter()
        .chain(&extras)
        .any(|d| !d.as_os_str().is_empty() && is_executable_file(&d.join("node")));
    if !has_node {
        let canon_parent = winc_config::files::canonicalize(program)
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .filter(|dir| {
                dir.is_absolute()
                    && is_valid_path_entry(dir)
                    && is_executable_file(&dir.join("node"))
            });
        let node_dir = canon_parent.or_else(|| find_unix_node_bin_dir(env_overrides));
        if let Some(dir) = node_dir
            && is_valid_path_entry(&dir)
            && !existing_dirs.iter().any(|d| d == &dir)
            && !extras.iter().any(|d| d == &dir)
        {
            extras.push(dir);
        }
    }

    if extras.is_empty() {
        return None;
    }

    let mut out = base.to_os_string();
    for dir in extras {
        out.push(":");
        out.push(dir.as_os_str());
    }
    Some(out)
}

/// 在常见 Unix Node 运行时目录中查找首个包含可执行 `node` 的目录。
#[cfg(not(windows))]
fn find_unix_node_bin_dir(env_overrides: &[(String, String)]) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let non_empty = |key: &str| {
        effective_env(env_overrides, key)
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
    };

    if let Some(nvm_bin) = non_empty("NVM_BIN") {
        candidates.push(nvm_bin);
    }
    if let Some(volta_home) = non_empty("VOLTA_HOME") {
        candidates.push(volta_home.join("bin"));
    }
    if let Some(fnm_dir) = non_empty("FNM_DIR") {
        push_fnm_bin_dirs(&fnm_dir, &mut candidates);
    }
    if let Some(xdg_data_home) = non_empty("XDG_DATA_HOME") {
        push_fnm_bin_dirs(&xdg_data_home.join("fnm"), &mut candidates);
    }

    let home = non_empty("HOME");
    if let Some(ref home_dir) = home {
        candidates.push(home_dir.join(".local/bin"));
        candidates.push(home_dir.join(".volta/bin"));
        candidates.push(home_dir.join(".bun/bin"));
        push_fnm_bin_dirs(&home_dir.join(".local/share/fnm"), &mut candidates);
        push_fnm_bin_dirs(&home_dir.join(".fnm"), &mut candidates);
    }

    let nvm_root = non_empty("NVM_DIR").or_else(|| home.as_ref().map(|h| h.join(".nvm")));
    if let Some(nvm_dir) = nvm_root {
        candidates.extend(sorted_semver_subdirs(
            &nvm_dir.join("versions/node"),
            Path::new("bin"),
        ));
    }

    candidates.push(PathBuf::from("/opt/homebrew/bin"));
    candidates.push(PathBuf::from("/home/linuxbrew/.linuxbrew/bin"));
    candidates.push(PathBuf::from("/usr/local/bin"));

    candidates
        .into_iter()
        .find(|dir| is_executable_file(&dir.join("node")))
}

/// 收集指定 `fnm` 根目录下的默认别名及按版本号降序排列的 `bin` 目录。
#[cfg(not(windows))]
pub(crate) fn push_fnm_bin_dirs(fnm_root: &Path, out: &mut Vec<PathBuf>) {
    out.push(fnm_root.join("aliases/default/bin"));
    out.extend(sorted_semver_subdirs(
        &fnm_root.join("node-versions"),
        Path::new("installation/bin"),
    ));
}

/// 为短命探测命令（如 `--version`、`agy models`）执行带超时的输出采集。
///
/// 返回 `(exit_status, combined_utf8_output)`。
///
/// # Errors
///
/// 当命令无法启动、等待超时或管道读取失败时返回错误。
pub(crate) fn run_command_with_timeout(
    program: &Path,
    args: &[String],
    cwd: Option<&Path>,
    env_overrides: &[(String, String)],
    timeout: Duration,
) -> Result<(ExitStatus, String), AgentError> {
    let mut cmd = build_agent_command(program, args, cwd, env_overrides);
    configure_background_process(&mut cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn_command_retry_busy(&mut cmd)?;

    #[cfg(windows)]
    let job = job_for(&child);

    let stdout_rx = spawn_pipe_reader(child.stdout.take());
    let stderr_rx = spawn_pipe_reader(child.stderr.take());

    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            #[cfg(windows)]
            {
                kill_child_and_job(&mut child, job.as_ref());
                drop(job);
            }
            #[cfg(not(windows))]
            let signaled_group = kill_child_process_group(&mut child);
            let _ = child.wait();
            #[cfg(unix)]
            if let Some(pgid) = signaled_group {
                wait_process_group_empty(pgid, true, Instant::now() + Duration::from_secs(1));
            }
            return Err(AgentError::Timeout(format!(
                "命令 {:?} {:?} 执行超过 {}s",
                program,
                args,
                timeout.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(15));
    };

    // 在接收管道读线程结果之前先终止并清理进程树，确保继承了管道写端的派生孙进程立刻关闭句柄，避免永久阻塞。
    #[cfg(windows)]
    {
        let _ = terminate_job(job.as_ref());
        drop(job);
    }
    #[cfg(unix)]
    if let Ok(group) = libc::pid_t::try_from(child.id())
        && may_signal_group(group, true)
    {
        terminate_unix_process_group(group);
    }

    let mut combined = Vec::new();
    if let Some(rx) = stdout_rx
        && let Ok(bytes) = rx.recv_timeout(STREAM_DRAIN_TIMEOUT)
    {
        combined.extend_from_slice(&bytes);
    }
    if let Some(rx) = stderr_rx
        && let Ok(bytes) = rx.recv_timeout(STREAM_DRAIN_TIMEOUT)
    {
        if !combined.is_empty() && !combined.ends_with(b"\n") && !bytes.is_empty() {
            combined.push(b'\n');
        }
        combined.extend_from_slice(&bytes);
    }

    Ok((status, String::from_utf8_lossy(&combined).into_owned()))
}

/// 为短命遥测命令（如 `agy usage --json`、`agy models`）执行带超时的分流输出采集，
/// 分别返回 `(exit_status, stdout, stderr)`。
///
/// # Errors
///
/// 当命令无法启动、等待超时或管道读取失败时返回错误。
pub(crate) fn run_command_capture_streams(
    program: &Path,
    args: &[String],
    cwd: Option<&Path>,
    env_overrides: &[(String, String)],
    timeout: Duration,
) -> Result<(ExitStatus, String, String), AgentError> {
    let mut cmd = build_agent_command(program, args, cwd, env_overrides);
    configure_background_process(&mut cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn_command_retry_busy(&mut cmd)?;

    #[cfg(windows)]
    let job = job_for(&child);

    let stdout_rx = spawn_pipe_reader(child.stdout.take());
    let stderr_rx = spawn_pipe_reader(child.stderr.take());

    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            #[cfg(windows)]
            {
                kill_child_and_job(&mut child, job.as_ref());
                drop(job);
            }
            #[cfg(not(windows))]
            let signaled_group = kill_child_process_group(&mut child);
            let _ = child.wait();
            #[cfg(unix)]
            if let Some(pgid) = signaled_group {
                wait_process_group_empty(pgid, true, Instant::now() + Duration::from_secs(1));
            }
            return Err(AgentError::Timeout(format!(
                "命令 {:?} {:?} 执行超过 {}s",
                program,
                args,
                timeout.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(15));
    };

    // 在接收管道读线程结果之前先终止并清理进程树，确保继承了管道写端的派生孙进程立刻关闭句柄，避免永久阻塞。
    #[cfg(windows)]
    {
        let _ = terminate_job(job.as_ref());
        drop(job);
    }
    #[cfg(unix)]
    if let Ok(group) = libc::pid_t::try_from(child.id())
        && may_signal_group(group, true)
    {
        terminate_unix_process_group(group);
    }

    let stdout = stdout_rx
        .and_then(|rx| rx.recv_timeout(STREAM_DRAIN_TIMEOUT).ok())
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let stderr = stderr_rx
        .and_then(|rx| rx.recv_timeout(STREAM_DRAIN_TIMEOUT).ok())
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();

    Ok((status, stdout, stderr))
}

/// 在后台读线程中排空子进程管道，并通过有界单次通道返回读到的字节，避免调用方无限期 `join`。
fn spawn_pipe_reader<R: Read + Send + 'static>(pipe: Option<R>) -> Option<mpsc::Receiver<Vec<u8>>> {
    let mut pipe = pipe?;
    let (tx, rx) = mpsc::sync_channel(1);
    let _ = std::thread::Builder::new()
        .name("wincco-pipe-drain".into())
        .spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            let _ = tx.send(buf);
        });
    Some(rx)
}

#[cfg(windows)]
#[allow(unsafe_code, reason = "通过 Windows 作业对象内核态立即终止子进程树")]
fn terminate_job(job: Option<&std::os::windows::io::OwnedHandle>) -> bool {
    let Some(job) = job else {
        return false;
    };
    use std::os::windows::io::AsRawHandle;
    // SAFETY: `job` 在调用期间有效；终止作业仅结束归属于该作业的子进程。
    unsafe {
        windows_sys::Win32::System::JobObjects::TerminateJobObject(job.as_raw_handle(), 1) != 0
    }
}

/// 轮询 Windows 作业对象的 `ActiveProcesses`，直至归零或超过 `deadline`。
#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "调用 Win32 QueryInformationJobObject 等待作业内全部后代进程彻底退出并释放目录句柄"
)]
fn wait_job_empty(job: Option<&std::os::windows::io::OwnedHandle>, deadline: Instant) {
    let Some(job) = job else {
        return;
    };
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::{
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JobObjectBasicAccountingInformation,
        QueryInformationJobObject,
    };

    loop {
        // SAFETY: 全零是 `JOBOBJECT_BASIC_ACCOUNTING_INFORMATION` 的有效初始值。
        let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
        let Ok(size) = u32::try_from(std::mem::size_of_val(&info)) else {
            return;
        };
        let mut returned = 0u32;
        // SAFETY: `job` 句柄在调用期间有效，`info` 指针与长度 `size` 精确匹配。
        let ok = unsafe {
            QueryInformationJobObject(
                job.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                std::ptr::from_mut(&mut info).cast(),
                size,
                &mut returned,
            )
        };
        if ok == 0 || info.ActiveProcesses == 0 {
            return;
        }
        if Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(windows)]
fn kill_child_and_job(child: &mut Child, job: Option<&std::os::windows::io::OwnedHandle>) {
    if !terminate_job(job) {
        let mut taskkill = Command::new("taskkill");
        taskkill
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_no_window(&mut taskkill);
        let _ = taskkill.status();
    }
    let _ = child.kill();
}

/// 在确认未发生 PID 复用时向 Unix 独立进程组 `-group` 发送 `SIGKILL`，成功发信号后返回 `Some(group)`。
#[cfg(unix)]
#[allow(unsafe_code, reason = "确认进程组归属后向独立进程组发送 SIGKILL")]
fn kill_unix_group_if_allowed(group: libc::pid_t, reaped: bool) -> Option<libc::pid_t> {
    if !may_signal_group(group, reaped) {
        return None;
    }
    // SAFETY: 负 PID 指向已确认归属的独立进程组，`kill` 仅发送信号，不访问调用方内存。
    unsafe { libc::kill(-group, libc::SIGKILL) };
    Some(group)
}

#[cfg(unix)]
#[allow(unsafe_code, reason = "通过 Unix 进程组向组内残留孙进程发送 SIGKILL")]
fn terminate_unix_process_group(group: libc::pid_t) {
    if group > 0 {
        // SAFETY: 负 PID 指向已创建的独立进程组，`kill` 仅发送信号，不访问调用方内存。
        unsafe { libc::kill(-group, libc::SIGKILL) };
    }
}

/// 仅只读轮询 Unix 独立进程组 `-group` 是否已全部退出（`kill(-group, 0)` 返回 `ESRCH`），
/// 绝不在回收后再发送破坏性信号，并在检测到 PID 复用时立即停止轮询。
#[cfg(unix)]
#[allow(
    unsafe_code,
    reason = "通过只读 libc::kill(-pgid, 0) 检测独立进程组内是否仍有存活后代进程"
)]
fn wait_process_group_empty(group: libc::pid_t, reaped: bool, deadline: Instant) {
    loop {
        if !may_signal_group(group, reaped) {
            return;
        }
        // SAFETY: 信号 0 不向进程发送实际信号，仅探测进程组 `-group` 是否存在存活进程。
        let rc = unsafe { libc::kill(-group, 0) };
        if rc == -1 {
            let err = io::Error::last_os_error().raw_os_error();
            if matches!(err, Some(libc::ESRCH | libc::EPERM)) {
                return;
            }
        }
        if Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(not(windows))]
fn kill_child_process_group(child: &mut Child) -> Option<libc::pid_t> {
    let reaped = matches!(child.try_wait(), Ok(Some(_)));
    let signaled = libc::pid_t::try_from(child.id())
        .ok()
        .and_then(|group| kill_unix_group_if_allowed(group, reaped));
    if !reaped {
        let _ = child.kill();
    }
    signaled
}

/// 为后台命令设置无控制台窗口与独立进程组标志。
pub(crate) fn configure_background_process(command: &mut Command) {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);

    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(
        command,
        windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP
            | windows_sys::Win32::System::Threading::CREATE_NO_WINDOW,
    );
}

#[cfg(windows)]
fn configure_no_window(command: &mut Command) {
    std::os::windows::process::CommandExt::creation_flags(
        command,
        windows_sys::Win32::System::Threading::CREATE_NO_WINDOW,
    );
}

/// 标准错误流的线程安全尾部缓冲：后台持续排空管道，避免管道满导致子进程死锁。
#[derive(Clone, Default)]
pub(crate) struct StderrTail {
    buf: Arc<Mutex<Vec<u8>>>,
}

impl StderrTail {
    /// 启动后台线程持续读取 `stderr`，仅保留最后 16 KiB。
    pub(crate) fn spawn_drain<R: Read + Send + 'static>(mut reader: R) -> Self {
        let tail = Self::default();
        let buf = Arc::clone(&tail.buf);
        let _ = std::thread::Builder::new()
            .name("wincco-agent-stderr".into())
            .spawn(move || {
                let mut chunk = [0u8; 4096];
                loop {
                    match reader.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if let Ok(mut guard) = buf.lock() {
                                guard.extend_from_slice(&chunk[..n]);
                                if guard.len() > MAX_STDERR_TAIL_BYTES {
                                    let excess = guard.len() - MAX_STDERR_TAIL_BYTES;
                                    guard.drain(..excess);
                                }
                            }
                        }
                    }
                }
            });
        tail
    }

    /// 导出当前捕获到的标准错误尾部文本（UTF-8 容错）。
    #[must_use]
    pub(crate) fn snapshot(&self) -> String {
        let Ok(guard) = self.buf.lock() else {
            return String::new();
        };
        String::from_utf8_lossy(&guard).trim().to_owned()
    }
}

/// 三段式语义化版本号（`major.minor.patch`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemVer {
    /// 主版本号。
    pub major: u32,
    /// 次版本号。
    pub minor: u32,
    /// 修订号。
    pub patch: u32,
}

impl SemVer {
    /// 构造语义化版本号。
    #[must_use]
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// 从任意 CLI 版本输出（如 `"codex-cli 0.177.1"` 或 `"v1.5.30"`）中提取首个 `x.y.z` 版本号。
    #[must_use]
    pub fn parse_from_output(output: &str) -> Option<Self> {
        let bytes = output.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i].is_ascii_digit()
                && (i == 0
                    || !bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1].eq_ignore_ascii_case(&b'v'))
                && let Some((ver, end)) = parse_triple_at(output, i)
            {
                let next_ok =
                    end >= bytes.len() || (!bytes[end].is_ascii_digit() && bytes[end] != b'.');
                if next_ok {
                    return Some(ver);
                }
            }
            i += 1;
        }
        None
    }
}

impl std::fmt::Display for SemVer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

fn parse_triple_at(text: &str, start: usize) -> Option<(SemVer, usize)> {
    let bytes = text.as_bytes();
    let (major, p1) = take_u32(text, start)?;
    if bytes.get(p1) != Some(&b'.') {
        return None;
    }
    let (minor, p2) = take_u32(text, p1 + 1)?;
    if bytes.get(p2) != Some(&b'.') {
        return None;
    }
    let (patch, end) = take_u32(text, p2 + 1)?;
    Some((SemVer::new(major, minor, patch), end))
}

fn take_u32(text: &str, start: usize) -> Option<(u32, usize)> {
    let bytes = text.as_bytes();
    let mut end = start;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == start {
        return None;
    }
    let value = text[start..end].parse::<u32>().ok()?;
    Some((value, end))
}

/// 校验并解析位于工作区 `workspace_root` 之内的目标路径。
///
/// 支持相对路径（相对于 `workspace_root`）和绝对路径，且允许目标文件尚未存在
/// （例如即将新建的子目录和文件）：通过规范化最深已存在祖先目录并规约剩余词法组件，
/// 严格拦截 `..` 逃逸、跨盘符路径和指向工作区外的符号链接。
///
/// # Errors
///
/// 当目标路径为空、无法规范化工作区根目录或路径逃逸出 `workspace_root` 时返回 [`AgentError::InvalidConfig`]。
pub fn resolve_confined_path(
    workspace_root: &Path,
    candidate: &Path,
) -> Result<PathBuf, AgentError> {
    if candidate.as_os_str().is_empty() {
        return Err(AgentError::InvalidConfig("目标路径不能为空".into()));
    }
    let root_canon = canonicalize_strip_verbatim(workspace_root).map_err(|err| {
        AgentError::InvalidConfig(format!(
            "无法规范化工作区根目录 {:?}：{err}",
            workspace_root
        ))
    })?;

    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root_canon.join(candidate)
    };

    let resolved = canonicalize_with_nonexistent_tail(&joined)?;
    if !path_starts_with(&resolved, &root_canon) {
        return Err(AgentError::InvalidConfig(format!(
            "路径 {:?} 超出工作区根目录 {:?}，已拒绝访问",
            candidate, root_canon
        )));
    }
    Ok(resolved)
}

/// 对可能尚未存在或包含符号链接（如 macOS `/var` -> `/private/var`、`/tmp` -> `/private/tmp`）
/// 的路径执行逐段规范化：已存在前缀与符号链接（含悬空符号链接）均按真实目标展开，未存在后缀做词法规约。
fn canonicalize_with_nonexistent_tail(path: &Path) -> Result<PathBuf, AgentError> {
    resolve_components_with_symlinks(path, 0)
}

/// 递归解析路径组件与符号链接（限制最大展开深度以防止循环符号链接死循环）。
fn resolve_components_with_symlinks(path: &Path, depth: usize) -> Result<PathBuf, AgentError> {
    const MAX_SYMLINK_DEPTH: usize = 40;
    if depth > MAX_SYMLINK_DEPTH {
        return Err(AgentError::InvalidConfig(format!(
            "路径 {:?} 符号链接层级过深，已拒绝访问",
            path
        )));
    }

    let mut cur = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(prefix) => cur.push(prefix.as_os_str()),
            Component::RootDir => cur.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if cur.exists() {
                    cur = canonicalize_strip_verbatim(&cur).map_err(|err| {
                        AgentError::InvalidConfig(format!("无法解析路径 {:?}：{err}", cur))
                    })?;
                }
                if !matches!(
                    cur.components().next_back(),
                    None | Some(Component::RootDir | Component::Prefix(_))
                ) {
                    cur.pop();
                }
            }
            Component::Normal(part) => {
                cur.push(part);
                if let Ok(meta) = std::fs::symlink_metadata(&cur) {
                    if meta.file_type().is_symlink() {
                        if cur.exists() {
                            cur = canonicalize_strip_verbatim(&cur).map_err(|err| {
                                AgentError::InvalidConfig(format!("无法解析路径 {:?}：{err}", cur))
                            })?;
                        } else {
                            // 悬空符号链接也必须解析其目标，防止通过尚未创建的目标绕过工作区隔离。
                            let target = std::fs::read_link(&cur).map_err(|err| {
                                AgentError::InvalidConfig(format!(
                                    "无法读取符号链接 {:?}：{err}",
                                    cur
                                ))
                            })?;
                            let expanded = if target.is_absolute() {
                                target
                            } else {
                                cur.parent()
                                    .map_or_else(|| target.clone(), |p| p.join(&target))
                            };
                            cur = resolve_components_with_symlinks(&expanded, depth + 1)?;
                        }
                    } else if cur.exists() {
                        cur = canonicalize_strip_verbatim(&cur).map_err(|err| {
                            AgentError::InvalidConfig(format!("无法解析路径 {:?}：{err}", cur))
                        })?;
                    }
                }
            }
        }
    }

    Ok(normalize_lexical(&cur))
}

/// 词法规约 `.` 与 `..` 组件（不触发磁盘访问）。
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    None | Some(Component::RootDir | Component::Prefix(_))
                ) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn canonicalize_strip_verbatim(path: &Path) -> io::Result<PathBuf> {
    Ok(strip_verbatim_prefix(&winc_config::files::canonicalize(
        path,
    )?))
}

/// 去除 Windows 上 `fs::canonicalize` 产生的 `\\?\` 扩展前缀，便于路径比较与展示。
#[must_use]
pub(crate) fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str() {
            if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
                return PathBuf::from(format!(r"\\{rest}"));
            }
            if let Some(rest) = s.strip_prefix(r"\\?\") {
                return PathBuf::from(rest);
            }
        }
    }
    path.to_path_buf()
}

/// 判断 `path` 是否位于 `root` 目录之内（Windows 上按大小写不敏感的组件比较）。
fn path_starts_with(path: &Path, root: &Path) -> bool {
    let mut p_iter = path.components();
    for r_comp in root.components() {
        let Some(p_comp) = p_iter.next() else {
            return false;
        };
        if !components_equal(p_comp, r_comp) {
            return false;
        }
    }
    true
}

fn components_equal(a: Component<'_>, b: Component<'_>) -> bool {
    #[cfg(windows)]
    {
        os_str_eq_ignore_ascii_case(a.as_os_str(), b.as_os_str())
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

#[cfg(windows)]
fn os_str_eq_ignore_ascii_case(a: &OsStr, b: &OsStr) -> bool {
    match (a.to_str(), b.to_str()) {
        (Some(sa), Some(sb)) => sa.eq_ignore_ascii_case(sb),
        _ => a == b,
    }
}

/// 读取合并后的环境变量值（覆盖列表优先于当前进程环境）。
#[must_use]
pub(crate) fn effective_env(env_overrides: &[(String, String)], key: &str) -> Option<String> {
    for (k, v) in env_overrides.iter().rev() {
        #[cfg(windows)]
        let matched = k.eq_ignore_ascii_case(key);
        #[cfg(not(windows))]
        let matched = k == key;
        if matched {
            return Some(v.clone());
        }
    }
    std::env::var(key).ok()
}

/// 将覆盖表合并为有序键值对（用于向子进程传递或构造额外默认变量）。
#[must_use]
pub(crate) fn merge_env_with_default(
    env_overrides: &[(String, String)],
    key: &str,
    default_value: &str,
) -> Vec<(String, String)> {
    let mut out = env_overrides.to_vec();
    let already_set = out.iter().any(|(k, v)| {
        #[cfg(windows)]
        let matched = k.eq_ignore_ascii_case(key);
        #[cfg(not(windows))]
        let matched = k == key;
        matched && !v.trim().is_empty()
    });
    if !already_set {
        out.push((key.to_owned(), default_value.to_owned()));
    }
    out
}

/// 可执行文件的缓存指纹（规范路径 + 字节长度 + 修改时间），用于跳过重复 `--version` 探测并在文件变更时自动失效。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct BinaryFingerprint {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
}

impl BinaryFingerprint {
    /// 为当前磁盘上的可执行文件生成指纹；若文件不存在或不可读取元数据则返回 `None`。
    #[must_use]
    pub(crate) fn for_path(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        let canon = canonicalize_strip_verbatim(path).unwrap_or_else(|_| path.to_path_buf());
        Some(Self {
            path: canon,
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
}

/// 检查路径是否为真实存在的可执行文件（非目录）。
#[must_use]
pub(crate) fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// 校验显式指定的 `program_override`；若不存在则直接报错而不静默回退。
///
/// # Errors
///
/// 覆盖路径不存在或不是可执行文件时返回 [`AgentError::BinaryNotFound`]。
pub(crate) fn validate_program_override(path: &Path) -> Result<PathBuf, AgentError> {
    if is_executable_file(path) {
        return Ok(path.to_path_buf());
    }
    Err(AgentError::BinaryNotFound(format!(
        "显式指定的可执行文件不存在或不可执行：{:?}",
        path
    )))
}

/// 在 `PATH` 中按顺序查找候选文件名（Windows 优先 `.exe` / `.cmd`，避免选中受 `ExecutionPolicy` 限制的 `.ps1`）。
#[must_use]
pub(crate) fn find_in_path(names: &[&str], env_overrides: &[(String, String)]) -> Option<PathBuf> {
    let path_var = effective_env(env_overrides, "PATH")?;
    for dir in std::env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for name in names {
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// 构造 `BTreeMap` 形式的环境视图，便于在测试或诊断中检索变量。
#[must_use]
#[allow(dead_code)]
pub(crate) fn env_map(env_overrides: &[(String, String)]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for (k, v) in env_overrides {
        map.insert(k.clone(), v.clone());
    }
    map
}

#[cfg(unix)]
#[allow(unsafe_code, reason = "查询独立进程组组长 PID 是否已被回收复用")]
fn may_signal_group(group: libc::pid_t, reaped: bool) -> bool {
    if group <= 0 {
        return false;
    }
    // SAFETY: `getpgid` 仅做只读查询，不访问调用方内存。
    !reaped
        || (unsafe { libc::getpgid(group) } == -1
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH))
}

/// 创建带有 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 标志的 Windows 作业对象并绑定 `child`。
#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "调用 Win32 JobObject API 确保关闭或终止时一并结束所有派生进程"
)]
fn job_for(child: &Child) -> Option<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };

    // SAFETY: 两个指针参数均允许为空，表示默认安全属性与匿名作业对象。
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` 为刚创建的有效句柄，由 `OwnedHandle` 独占并在释放时关闭。
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    // SAFETY: 全零是 `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` 的有效初始值。
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let size = u32::try_from(std::mem::size_of_val(&limits)).ok()?;
    // SAFETY: 指向局部结构体 `limits`，大小与类型严格匹配且在调用期间存活。
    let set = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            size,
        )
    };
    // SAFETY: `job` 与 `child` 句柄在调用期间均有效。
    let assigned = set != 0
        && unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } != 0;
    assigned.then_some(job)
}

#[cfg(all(test, unix))]
mod unix_pgid_tests {
    use super::*;

    #[test]
    fn reaped_pid_reuse_guard_skips_signaling_and_polling_unrelated_group() {
        // 启动一个处于独立进程组的无关长驻进程，模拟“原进程已回收且 PID 已被无关进程复用”的场景。
        let mut unrelated_cmd = Command::new("sleep");
        unrelated_cmd
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_background_process(&mut unrelated_cmd);
        let mut unrelated = unrelated_cmd.spawn().expect("spawn unrelated process");
        let reused_pgid = libc::pid_t::try_from(unrelated.id()).expect("valid pid_t");

        // 1. 非法 PGID（<= 0）必须无条件拒绝；已回收且目标 PID 存活（发生复用）必须拒绝。
        assert!(!may_signal_group(0, false));
        assert!(!may_signal_group(-1, false));
        assert!(may_signal_group(reused_pgid, false));
        assert!(!may_signal_group(reused_pgid, true));

        // 2. `kill_unix_group_if_allowed` 在 `reaped = true` 且 PID 已被复用时返回 `None`，不发任何信号。
        assert_eq!(kill_unix_group_if_allowed(reused_pgid, true), None);

        // 3. `wait_process_group_empty` 在 `reaped = true` 且 PID 已被复用时立刻返回，不轮询也不发 `SIGKILL`。
        let started = Instant::now();
        wait_process_group_empty(reused_pgid, true, started + Duration::from_secs(2));
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "发生 PID 复用时必须立即退出轮询，实际耗时 {:?}",
            started.elapsed()
        );

        // 4. 无关进程必须依然存活。
        assert!(
            unrelated
                .try_wait()
                .expect("check unrelated status")
                .is_none(),
            "PID 复用防护触发后绝不可误杀无关进程组"
        );

        // 5. 测试结束前清理无关进程。
        let _ = unrelated.kill();
        let _ = unrelated.wait();
    }

    #[test]
    fn managed_process_kill_and_wait_does_not_poll_when_signaled_group_is_none() {
        let cwd = std::env::temp_dir();
        let mut proc = ManagedProcess::spawn(
            Path::new("/bin/sh"),
            &["-c".to_owned(), "exit 0".to_owned()],
            &cwd,
            &[],
        )
        .expect("spawn short-lived process");
        let exit = proc.wait().expect("reap short-lived process");
        assert!(exit.success);

        // 模拟 `kill()` 已执行且因 PID 复用而拒绝记录 `signaled_group`。
        proc.killed = true;
        proc.signaled_group = None;
        let started = Instant::now();
        proc.kill_and_wait(Duration::from_secs(2));
        assert!(started.elapsed() < Duration::from_millis(250));
    }

    #[test]
    fn augmented_unix_path_preserves_non_utf8_and_empty_components() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;

        let dir =
            std::env::temp_dir().join(format!("wincco-agent-path-osstr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shim_dir = dir.join("shim-bin");
        std::fs::create_dir_all(&shim_dir).expect("create shim dir");
        let node_bin = shim_dir.join("node");
        std::fs::write(&node_bin, "#!/bin/sh\nexit 0\n").expect("write node");
        std::fs::set_permissions(&node_bin, std::fs::Permissions::from_mode(0o755))
            .expect("chmod node");

        let shim = shim_dir.join("codex");
        let raw_path = OsStr::from_bytes(b":/bad/\xff/bin::/usr/bin:");
        let augmented =
            augmented_unix_path_from(Some(raw_path), &shim, &[]).expect("should append shim_dir");
        let expected_prefix = b":/bad/\xff/bin::/usr/bin::";
        let actual_bytes = augmented.as_bytes();
        assert!(
            actual_bytes.starts_with(expected_prefix),
            "原始非 UTF-8 字节与空当前目录项必须原样保留，实际为 {:?}",
            actual_bytes
        );
        assert_eq!(
            &actual_bytes[expected_prefix.len()..],
            shim_dir.as_os_str().as_bytes()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn managed_process_spawn_preserves_explicit_minimal_path_without_augmentation() {
        let cwd = std::env::temp_dir();
        let custom_path = "/tmp/wincco-toolchain-only".to_owned();
        let mut proc = ManagedProcess::spawn(
            Path::new("/bin/sh"),
            &["-c".to_owned(), "printf '%s' \"$PATH\"".to_owned()],
            &cwd,
            &[("PATH".to_owned(), custom_path.clone())],
        )
        .expect("spawn general terminal command");
        let mut stdout = proc.take_stdout().expect("stdout");
        let mut out = String::new();
        stdout.read_to_string(&mut out).expect("read stdout");
        let exit = proc.wait().expect("wait child");
        assert!(exit.success);
        assert_eq!(
            out, custom_path,
            "普通终端命令（ACP terminal/create）不得被自动追加 `/bin` 等目录"
        );
    }

    #[test]
    fn augmented_unix_path_distinguishes_empty_vs_unset_and_skips_colon_dirs() {
        use std::ffi::OsStr;
        use std::os::unix::fs::PermissionsExt;

        let dir =
            std::env::temp_dir().join(format!("wincco-agent-path-edge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shim_dir = dir.join("shim-bin");
        let colon_dir = dir.join("tools:v2/bin");
        std::fs::create_dir_all(&shim_dir).expect("create shim dir");
        std::fs::create_dir_all(&colon_dir).expect("create colon dir");
        for bin_dir in [&shim_dir, &colon_dir] {
            let node_bin = bin_dir.join("node");
            std::fs::write(&node_bin, "#!/bin/sh\nexit 0\n").expect("write node");
            std::fs::set_permissions(&node_bin, std::fs::Permissions::from_mode(0o755))
                .expect("chmod node");
        }

        let shim = shim_dir.join("codex");

        // 1. `PATH=""`（已设置为空串）必须保留前导空当前目录项（`:<shim_dir>`）。
        let from_empty = augmented_unix_path_from(Some(OsStr::new("")), &shim, &[])
            .expect("empty PATH appends shim_dir");
        let empty_parts: Vec<PathBuf> = std::env::split_paths(&from_empty).collect();
        assert_eq!(empty_parts, vec![PathBuf::new(), shim_dir.clone()]);

        // 2. 未设置 `PATH`（`None`）必须保留默认系统路径 `/usr/bin:/bin` 前缀，再追加 `shim_dir`。
        let from_unset =
            augmented_unix_path_from(None, &shim, &[]).expect("unset PATH appends shim_dir");
        let unset_parts: Vec<PathBuf> = std::env::split_paths(&from_unset).collect();
        assert_eq!(unset_parts[0], PathBuf::from("/usr/bin"));
        assert_eq!(unset_parts[1], PathBuf::from("/bin"));
        assert!(unset_parts.contains(&shim_dir));

        // 3. 含 `:` 的合法 Unix 目录名无法作为单条 PATH 项表示，必须跳过而非被拆分成相对路径。
        let colon_shim = colon_dir.join("codex");
        let isolated_env = vec![
            ("HOME".into(), dir.to_string_lossy().into_owned()),
            ("NVM_BIN".into(), String::new()),
            ("VOLTA_HOME".into(), String::new()),
            ("FNM_DIR".into(), String::new()),
            ("XDG_DATA_HOME".into(), String::new()),
            ("NVM_DIR".into(), String::new()),
        ];
        let base_with_node = shim_dir.as_os_str();
        assert_eq!(
            augmented_unix_path_from(Some(base_with_node), &colon_shim, &isolated_env),
            None,
            "无法用 join_paths 编码的含冒号目录不得被拼入 PATH"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
