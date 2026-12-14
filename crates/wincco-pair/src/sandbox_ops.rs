//! 沙盒路径归属保护与 Unix 进程组清理辅助函数。

use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
#[cfg(any(unix, test))]
use std::time::Duration;
use std::time::Instant;

/// 后台管道增量收集器：按块持续累积输出，即使后台子进程占用写端导致排空超时，也不会丢失已读字节。
pub(crate) struct PipeCollector {
    buf: Arc<Mutex<Vec<u8>>>,
    done: mpsc::Receiver<()>,
}

impl PipeCollector {
    /// 启动后台线程按块读取管道内容，并在达到 EOF 或出错时发送完成通知。
    pub(crate) fn spawn<R: Read + Send + 'static>(pipe: Option<R>) -> Option<Self> {
        let mut pipe = pipe?;
        let buf = Arc::new(Mutex::new(Vec::new()));
        let buf_bg = Arc::clone(&buf);
        let (tx, done) = mpsc::sync_channel(1);
        let _ = thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        if let Ok(mut guard) = buf_bg.lock() {
                            guard.extend_from_slice(&chunk[..n]);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            let _ = tx.send(());
        });
        Some(Self { buf, done })
    }

    /// 最多等待到 `deadline` 排空管道至 EOF，超时后仍返回截至目前累积的全部 UTF-8 容错文本。
    pub(crate) fn finish_lossy_until(self, deadline: Instant) -> String {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !remaining.is_zero() {
            let _ = self.done.recv_timeout(remaining);
        }
        let bytes = self
            .buf
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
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

/// 词法规约 `.` 与 `..` 组件（不解析符号链接，不触发磁盘访问）。
pub(crate) fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                None | Some(Component::ParentDir | Component::CurDir) => out.push(comp.as_os_str()),
            },
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

/// 判断退役沙盒的 `dev-worktree` 是否被任意受保护路径（打开的标签页、工作区或终端）引用。
///
/// 同时接受词法包含、规范路径包含以及祖先规范匹配，既能保护 `dev-worktree/` 内部指向外部的符号链接，
/// 也能在 macOS `/var` 与 `/private/var` 别名下准确命中。
pub(crate) fn is_dev_worktree_protected(dev_worktree: &Path, protected_paths: &[PathBuf]) -> bool {
    let dev_lex_key = comparable_path_key(&normalize_lexical(dev_worktree));
    let dev_canon_key = comparable_path_key(&normalize_path_best_effort(dev_worktree));
    if dev_lex_key.is_empty() && dev_canon_key.is_empty() {
        return false;
    }
    protected_paths.iter().any(|prot| {
        let prot_lex = normalize_lexical(prot);
        let prot_lex_key = comparable_path_key(&prot_lex);
        if key_is_within(&prot_lex_key, &dev_lex_key) {
            return true;
        }
        let prot_canon_key = comparable_path_key(&normalize_path_best_effort(prot));
        if key_is_within(&prot_canon_key, &dev_canon_key) {
            return true;
        }
        if !dev_canon_key.is_empty() {
            let mut cur = prot_lex;
            while cur.pop() {
                if cur.exists()
                    && let Ok(anc_canon) = winc_config::files::canonicalize(&cur)
                    && comparable_path_key(&anc_canon) == dev_canon_key
                {
                    return true;
                }
            }
        }
        false
    })
}

/// 判断归一化路径键 `candidate_key` 是否等于或位于 `root_key` 内部。
fn key_is_within(candidate_key: &str, root_key: &str) -> bool {
    !root_key.is_empty()
        && (candidate_key == root_key
            || candidate_key
                .strip_prefix(root_key)
                .is_some_and(|rest| rest.starts_with('/')))
}

/// 生成跨平台统一分隔符的路径比较键（Windows 与 macOS 默认文件系统均不区分大小写）。
fn comparable_path_key(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let trimmed = s.strip_prefix("//?/").unwrap_or(&s).trim_end_matches('/');
    #[cfg(any(windows, target_os = "macos"))]
    {
        trimmed.to_ascii_lowercase()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        trimmed.to_owned()
    }
}

/// 向 Unix 独立进程组 `-group` 发送 `SIGKILL`（仅限子进程尚未回收时调用）。
#[cfg(unix)]
#[allow(
    unsafe_code,
    reason = "超时前通过尚未回收的 Unix 独立进程组终止验证命令及其全部子进程"
)]
pub(crate) fn kill_unix_process_group(group: libc::pid_t) {
    if group > 0 {
        // SAFETY: 负 PID 指向尚未回收的独立进程组，`kill` 仅发送信号，不访问调用方内存。
        unsafe { libc::kill(-group, libc::SIGKILL) };
    }
}

/// 判断已回收组长的进程组是否未发生 PID 复用（组长 PID 不再对应任何存活进程）。
#[cfg(unix)]
#[allow(unsafe_code, reason = "查询已回收进程组组长 PID 是否已被复用")]
pub(crate) fn may_signal_unix_group(group: libc::pid_t) -> bool {
    if group <= 0 {
        return false;
    }
    // SAFETY: `getpgid` 仅做只读查询，不访问调用方内存。
    let pgid = unsafe { libc::getpgid(group) };
    pgid == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// 仅只读轮询 Unix 独立进程组 `-group` 直到 `kill(-group, 0)` 返回 `ESRCH` 或超过 `deadline`，
/// 绝不在回收后发送破坏性信号，并在检测到 PID 复用时立即停止。
#[cfg(unix)]
#[allow(unsafe_code, reason = "只读轮询验证命令的独立进程组是否已全部退出")]
pub(crate) fn wait_unix_process_group_empty(group: libc::pid_t, deadline: Instant) {
    loop {
        if !may_signal_unix_group(group) {
            return;
        }
        // SAFETY: 信号 0 仅探测进程组是否存在存活成员，不发送破坏性信号。
        let rc = unsafe { libc::kill(-group, 0) };
        if rc == -1 {
            let err = std::io::Error::last_os_error().raw_os_error();
            if matches!(err, Some(libc::ESRCH | libc::EPERM)) {
                return;
            }
        }
        if Instant::now() >= deadline {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    use super::*;

    #[test]
    fn reused_pgid_is_never_polled_or_signaled_by_wait_unix_process_group_empty() {
        let mut cmd = Command::new("sleep");
        cmd.arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        let mut unrelated = cmd.spawn().expect("spawn unrelated process");
        let reused_pgid = libc::pid_t::try_from(unrelated.id()).expect("valid pid_t");

        assert!(!may_signal_unix_group(0));
        assert!(!may_signal_unix_group(-1));
        assert!(!may_signal_unix_group(reused_pgid));

        let started = Instant::now();
        wait_unix_process_group_empty(reused_pgid, started + Duration::from_secs(2));
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "检测到 PID 复用时必须立即退出只读轮询，实际耗时 {:?}",
            started.elapsed()
        );
        assert!(
            unrelated
                .try_wait()
                .expect("check unrelated process")
                .is_none(),
            "只读轮询绝不能终止或影响无关进程组"
        );

        let _ = unrelated.kill();
        let _ = unrelated.wait();
    }
}

#[cfg(test)]
mod pipe_collector_tests {
    use std::io;
    use std::sync::Condvar;

    use super::*;

    /// 模拟先输出诊断文本、随后因后台子进程未关闭写端而阻塞至释放的管道读取端。
    struct PartialThenBlockReader {
        payload: Option<Vec<u8>>,
        gate: Arc<(Mutex<bool>, Condvar)>,
    }

    impl Read for PartialThenBlockReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if let Some(data) = self.payload.take() {
                let n = data.len().min(buf.len());
                buf[..n].copy_from_slice(&data[..n]);
                return Ok(n);
            }
            let (lock, cvar) = &*self.gate;
            let mut released = lock.lock().expect("lock gate");
            while !*released {
                released = cvar.wait(released).expect("wait gate");
            }
            Ok(0)
        }
    }

    #[test]
    fn pipe_collector_preserves_accumulated_bytes_when_drain_times_out() {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let reader = PartialThenBlockReader {
            payload: Some(b"diagnostic line before hang\n".to_vec()),
            gate: Arc::clone(&gate),
        };
        let collector = PipeCollector::spawn(Some(reader)).expect("spawn collector");

        let started = Instant::now();
        let captured = collector.finish_lossy_until(started + Duration::from_millis(80));
        assert_eq!(captured, "diagnostic line before hang\n");
        assert!(started.elapsed() < Duration::from_secs(1));

        let (lock, cvar) = &*gate;
        *lock.lock().expect("lock gate") = true;
        cvar.notify_all();
    }
}
