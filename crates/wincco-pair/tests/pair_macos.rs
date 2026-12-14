//! macOS / Unix 结对沙盒与同步集成测试：`.DS_Store` / `AppleDouble` 排除、符号链接 `FSEvents` 监视、
//! 验证命令进程组超时清理以及自定义环境变量透传。

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use wincco_pair::{PairSandbox, ReplicaSite, SyncEngine, SyncOutcome};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "wincco-pair-macos-{prefix}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("创建临时测试目录失败");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(args)
        .output()
        .expect("执行 git 失败");
    assert!(
        out.status.success(),
        "git {:?} 失败：{}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn init_temp_repo(dir: &Path, files: &[(&str, &[u8])]) {
    fs::create_dir_all(dir).unwrap();
    run_git(dir, &["init", "-b", "main"]);
    run_git(dir, &["config", "user.name", "WincCo Test"]);
    run_git(dir, &["config", "user.email", "test@wincco.local"]);
    for (rel, bytes) in files {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }
    run_git(dir, &["add", "-A"]);
    run_git(dir, &["commit", "-m", "chore: initial commit"]);
}

#[test]
fn excludes_ds_store_and_apple_double_from_sync_replicas_and_delivery() {
    let tmp = TempDirGuard::new("ds-store");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(&repo, &[("src/app.rs", b"pub fn v() -> i32 { 1 }\n")]);

    // 显式屏蔽全局 `.gitignore`，确保即便宿主机未全局忽略 `.DS_Store` / `._*` 也不会进入交付提交。
    let env = vec![("GIT_CONFIG_GLOBAL".to_owned(), "/dev/null".to_owned())];
    let sandbox =
        PairSandbox::create_with_env(&repo, None, "feature/no-ds-store", Some(&storage), &env)
            .unwrap();
    let mut engine = SyncEngine::new(&sandbox).unwrap();

    // 在 `agent-a/` 与 `dev-worktree/` 放入 `.DS_Store`、`._app.rs` 与正常源码修改。
    fs::write(sandbox.agent_a_dir().join(".DS_Store"), b"finder-meta").unwrap();
    fs::write(sandbox.agent_a_dir().join("src/.DS_Store"), b"finder-sub").unwrap();
    fs::write(sandbox.agent_a_dir().join("src/._app.rs"), b"apple-double").unwrap();
    fs::write(sandbox.dev_worktree().join(".DS_Store"), b"finder-dev").unwrap();
    fs::write(
        sandbox.dev_worktree().join("src/._app.rs"),
        b"apple-double-dev",
    )
    .unwrap();
    fs::write(
        sandbox.agent_a_dir().join("src/app.rs"),
        "pub fn v() -> i32 { 2 }\n",
    )
    .unwrap();

    // CRDT 同步必须跳过 `.DS_Store` 和 `._*`，绝不扩散到 `agent-b/`。
    assert_eq!(
        engine
            .sync_file_from(ReplicaSite::AgentA, Path::new(".DS_Store"))
            .unwrap(),
        SyncOutcome::Skipped
    );
    assert_eq!(
        engine
            .sync_file_from(ReplicaSite::AgentA, Path::new("src/._app.rs"))
            .unwrap(),
        SyncOutcome::Skipped
    );
    assert!(engine.flush_and_check_converged().unwrap());
    assert!(!sandbox.agent_b_dir().join(".DS_Store").exists());
    assert!(!sandbox.agent_b_dir().join("src/.DS_Store").exists());
    assert!(!sandbox.agent_b_dir().join("src/._app.rs").exists());

    // 交付预览与最终提交中仅包含 `src/app.rs`，绝不包含 `.DS_Store` 或 `._*`。
    let preview = sandbox.verify(None).unwrap();
    assert_eq!(preview.changed_files.len(), 1);
    assert_eq!(preview.changed_files[0].path, PathBuf::from("src/app.rs"));

    let delivered = sandbox
        .deliver_local_branch("feat: update app without finder metadata")
        .unwrap();
    assert_eq!(delivered.target_branch, "feature/no-ds-store");
    let committed = run_git(
        &repo,
        &[
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "-r",
            &delivered.commit_oid,
        ],
    );
    assert_eq!(committed, "src/app.rs");
}

#[test]
fn watcher_syncs_via_symlinked_storage_root_and_canonical_fsevents() {
    let tmp = TempDirGuard::new("fsevents-symlink");
    let repo = tmp.path().join("repo");
    let real_storage = tmp.path().join("real-storage");
    let link_storage = tmp.path().join("link-storage");
    fs::create_dir_all(&real_storage).unwrap();
    symlink(&real_storage, &link_storage).unwrap();

    init_temp_repo(&repo, &[("src/lib.rs", b"pub fn a() -> i32 { 1 }\n")]);

    let sandbox =
        PairSandbox::create(&repo, None, "feature/fsevents-link", Some(&link_storage)).unwrap();
    let mut engine = SyncEngine::new(&sandbox).unwrap();
    engine.start_watcher().unwrap();

    // 经由符号链接路径写入 `agent-a/src/lib.rs`，验证 macOS FSEvents 规范路径事件能够正确匹配并同步。
    let session_dir_name = sandbox.storage_dir().file_name().unwrap();
    let symlinked_agent_file = link_storage
        .join(session_dir_name)
        .join("agent-a/src/lib.rs");
    fs::write(&symlinked_agent_file, "pub fn a() -> i32 { 42 }\n").unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut synced = false;
    while Instant::now() < deadline {
        let outcomes = engine.poll_watcher().unwrap();
        if outcomes
            .iter()
            .any(|(p, o)| p == Path::new("src/lib.rs") && matches!(o, SyncOutcome::Synced { .. }))
        {
            synced = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    engine.stop_watcher();

    assert!(synced, "FSEvents 监视器应在超时内捕获并同步文件变动");
    assert_eq!(
        fs::read_to_string(sandbox.dev_worktree().join("src/lib.rs")).unwrap(),
        "pub fn a() -> i32 { 42 }\n"
    );
    assert_eq!(
        fs::read_to_string(sandbox.agent_b_dir().join("src/lib.rs")).unwrap(),
        "pub fn a() -> i32 { 42 }\n"
    );
    sandbox.cleanup().unwrap();
}

#[test]
fn unix_verify_timeout_kills_shell_grandchild_process_group() {
    let tmp = TempDirGuard::new("verify-pgid");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(&repo, &[("src/lib.rs", b"pub fn ok() {}\n")]);

    let sandbox = PairSandbox::create(&repo, None, "feature/verify-pgid", Some(&storage)).unwrap();
    let pid_file = tmp.path().join("grandchild.pid");
    let cmd = format!("sleep 60 & echo $! > '{}' && wait", pid_file.display());

    let started = Instant::now();
    let preview = sandbox
        .verify_with_timeout(Some(&cmd), Duration::from_millis(300))
        .unwrap();
    let elapsed = started.elapsed();

    let check = preview.test_result.expect("应产生验证命令结果");
    assert!(check.timed_out, "验证命令应判定为超时");
    assert!(!check.passed);
    assert!(
        elapsed < Duration::from_secs(5),
        "超时后应立即终止整个进程组并解除管道阻塞，实际耗时：{elapsed:?}"
    );

    let pid_str = fs::read_to_string(&pid_file).expect("应写入孙进程 PID");
    let grandchild_pid: i32 = pid_str.trim().parse().expect("解析孙进程 PID");
    assert!(
        !unix_pid_alive(grandchild_pid),
        "验证超时后孙进程 PID {grandchild_pid} 必须已被进程组 SIGKILL 终止"
    );
    sandbox.cleanup().unwrap();
}

#[test]
fn sandbox_passes_custom_env_to_verify_command() {
    let tmp = TempDirGuard::new("verify-env");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(&repo, &[("src/lib.rs", b"pub fn ok() {}\n")]);

    let env = vec![(
        "WINCCO_TEST_MARKER".to_owned(),
        "macos-login-env".to_owned(),
    )];
    let sandbox =
        PairSandbox::create_with_env(&repo, None, "feature/verify-env", Some(&storage), &env)
            .unwrap();
    let preview = sandbox
        .verify(Some("printf '%s' \"$WINCCO_TEST_MARKER\""))
        .unwrap();
    let check = preview.test_result.expect("应产生验证命令结果");
    assert!(check.passed);
    assert_eq!(check.stdout, "macos-login-env");
    sandbox.cleanup().unwrap();
}

#[test]
fn verify_preserves_stdout_and_stderr_when_background_child_keeps_pipes_open() {
    let tmp = TempDirGuard::new("verify-partial-drain");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(&repo, &[("src/lib.rs", b"pub fn ok() {}\n")]);

    let sandbox =
        PairSandbox::create(&repo, None, "feature/verify-partial-drain", Some(&storage)).unwrap();
    // 验证命令输出诊断信息到 stdout/stderr 后立刻以非零状态退出，而后台子进程继续占用管道写端 3 秒。
    let cmd = "printf 'diag-stdout\\n'; printf 'diag-stderr\\n' >&2; (sleep 3) & exit 1";

    let started = Instant::now();
    let preview = sandbox.verify(Some(cmd)).unwrap();
    let elapsed = started.elapsed();

    let check = preview.test_result.expect("应产生验证命令结果");
    assert!(!check.timed_out, "主命令已正常退出，不应判定为命令超时");
    assert!(!check.passed);
    assert_eq!(check.exit_code, Some(1));
    assert!(
        elapsed < Duration::from_secs(2),
        "排空超时后应尽快返回而非无限等待后台子进程关闭管道，实际耗时：{elapsed:?}"
    );
    assert!(
        check.stdout.contains("diag-stdout"),
        "排空超时后必须保留已读取的 stdout 诊断内容，实际为：{:?}",
        check.stdout
    );
    assert!(
        check.stderr.contains("diag-stderr"),
        "排空超时后必须保留已读取的 stderr 诊断内容，实际为：{:?}",
        check.stderr
    );
    sandbox.cleanup().unwrap();
}

#[test]
fn sweep_retired_protects_symlinked_dev_worktree_paths() {
    let tmp = TempDirGuard::new("sweep-symlink");
    let repo = tmp.path().join("repo");
    let real_storage = tmp.path().join("real-storage");
    let link_storage = tmp.path().join("link-storage");
    fs::create_dir_all(&real_storage).unwrap();
    symlink(&real_storage, &link_storage).unwrap();
    init_temp_repo(&repo, &[("src/lib.rs", b"pub fn ok() {}\n")]);

    let sandbox =
        PairSandbox::create(&repo, None, "feature/sweep-link", Some(&real_storage)).unwrap();
    let session_name = sandbox.storage_dir().file_name().unwrap().to_os_string();
    let dev_dir = sandbox.dev_worktree().to_path_buf();
    sandbox.retire_and_cleanup_best_effort(true);
    assert!(dev_dir.is_dir());

    // 通过符号链接传入受保护路径（模拟 macOS `/var/folders/...` 与 `/private/var/folders/...` 差异）。
    let symlinked_open_file = link_storage
        .join(&session_name)
        .join("dev-worktree/src/lib.rs");
    assert_eq!(
        PairSandbox::sweep_retired_sandboxes(&repo, Some(&real_storage), &[symlinked_open_file],),
        0
    );
    assert!(dev_dir.is_dir());

    // 取消保护后正常清理。
    assert_eq!(
        PairSandbox::sweep_retired_sandboxes(&repo, Some(&real_storage), &[]),
        1
    );
    assert!(!dev_dir.exists());
}

#[test]
fn sweep_retired_protects_outgoing_symlink_inside_dev_worktree() {
    let tmp = TempDirGuard::new("sweep-outgoing-symlink");
    let repo = tmp.path().join("repo");
    let real_storage = tmp.path().join("real-storage");
    let link_storage = tmp.path().join("link-storage");
    let outside_dir = tmp.path().join("outside-target");
    fs::create_dir_all(&real_storage).unwrap();
    fs::create_dir_all(&outside_dir).unwrap();
    fs::write(outside_dir.join("shared.rs"), "pub fn shared() {}\n").unwrap();
    symlink(&real_storage, &link_storage).unwrap();
    init_temp_repo(&repo, &[("src/lib.rs", b"pub fn ok() {}\n")]);

    let sandbox =
        PairSandbox::create(&repo, None, "feature/sweep-outgoing", Some(&real_storage)).unwrap();
    let session_name = sandbox.storage_dir().file_name().unwrap().to_os_string();
    let dev_dir = sandbox.dev_worktree().to_path_buf();

    // 在 `dev-worktree/` 内创建指向外部目录的符号链接。
    let outgoing_link = dev_dir.join("ext-link");
    symlink(&outside_dir, &outgoing_link).unwrap();

    sandbox.retire_and_cleanup_best_effort(true);
    assert!(dev_dir.is_dir());

    // 1. 直接经由 `dev-worktree/ext-link/shared.rs` 打开时，词法包含必须阻止清扫删除 `dev-worktree/`。
    let direct_via_outgoing = outgoing_link.join("shared.rs");
    assert_eq!(
        PairSandbox::sweep_retired_sandboxes(&repo, Some(&real_storage), &[direct_via_outgoing]),
        0
    );
    assert!(outgoing_link.exists());

    // 2. 同时叠加外层符号链接根（模拟 macOS `/var` -> `/private/var`）与内部外指符号链接时，也必须保留。
    let aliased_via_outgoing = link_storage
        .join(&session_name)
        .join("dev-worktree/ext-link/shared.rs");
    assert_eq!(
        PairSandbox::sweep_retired_sandboxes(&repo, Some(&real_storage), &[aliased_via_outgoing]),
        0
    );
    assert!(outgoing_link.exists());

    // 3. 仅指向外部真实路径本身（未经过 `dev-worktree/`）不应误保护，退役沙盒应被正常清扫。
    assert_eq!(
        PairSandbox::sweep_retired_sandboxes(
            &repo,
            Some(&real_storage),
            &[outside_dir.join("shared.rs")],
        ),
        1
    );
    assert!(!dev_dir.exists());
    assert!(outside_dir.join("shared.rs").is_file());
}

#[allow(
    unsafe_code,
    reason = "测试中通过 kill(pid, 0) 验证超时后孙进程已彻底退出"
)]
fn unix_pid_alive(pid: i32) -> bool {
    let deadline = Instant::now() + Duration::from_millis(50);
    loop {
        // SAFETY: 信号 0 仅探测 PID 是否存活，不发送实际信号也不访问调用方内存。
        let rc = unsafe { libc::kill(pid, 0) };
        if rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            return false;
        }
        if Instant::now() >= deadline {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
}
