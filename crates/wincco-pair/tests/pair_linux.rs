//! Linux 结对沙盒与 `inotify` 同步集成测试：深层新建目录竞态同步、整目录移入、
//! 严格大小写敏感文件并存收敛以及大小写敏感退役沙盒清扫保护。

#![cfg(target_os = "linux")]

use std::collections::VecDeque;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use wincco_pair::{
    PairAgent, PairAgentEvent, PairError, PairSandbox, PairSession, PairSessionConfig, ReplicaSite,
    SyncEngine, SyncOutcome, TimelineEventKind,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "wincco-pair-linux-{prefix}-{}-{seq}",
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

/// 在不调用 `flush_and_check_converged` 的前提下，仅靠 `inotify` 实时监视器轮询等待目标文件全部同步到位。
fn wait_until_synced(engine: &mut SyncEngine, check: impl Fn() -> bool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let _ = engine.poll_watcher().unwrap();
        if check() {
            return true;
        }
        thread::sleep(Duration::from_millis(30));
    }
    let _ = engine.poll_watcher().unwrap();
    check()
}

#[test]
fn inotify_syncs_rapid_nested_create_dir_all_and_moved_directory_trees_without_full_flush() {
    let tmp = TempDirGuard::new("inotify-nested-race");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(&repo, &[("src/lib.rs", b"pub fn root() {}\n")]);

    let sandbox =
        PairSandbox::create(&repo, None, "feature/linux-inotify", Some(&storage)).unwrap();
    let mut engine = SyncEngine::new(&sandbox).unwrap();
    engine.start_watcher().unwrap();

    // 1. 连续快速创建多层嵌套目录并立即写文件，覆盖 Linux `inotify` 动态挂载子目录 watch 的竞态窗口。
    for idx in 0..5 {
        let deep_dir = sandbox.agent_a_dir().join(format!("nested_{idx}/a/b/c/d"));
        fs::create_dir_all(&deep_dir).unwrap();
        fs::write(
            deep_dir.join("mod.rs"),
            format!("pub const IDX: usize = {idx};\n"),
        )
        .unwrap();
    }

    // 2. 在沙盒外部预先构造完整目录树并一次性 rename 移入 `agent-b/`（`inotify` 仅对顶层目录发事件）。
    let staged = tmp.path().join("staged-tree");
    fs::create_dir_all(staged.join("inner/leaf")).unwrap();
    fs::write(
        staged.join("inner/leaf/moved.rs"),
        "pub fn moved() -> bool { true }\n",
    )
    .unwrap();
    fs::rename(&staged, sandbox.agent_b_dir().join("moved_pkg")).unwrap();

    let synced = wait_until_synced(
        &mut engine,
        || {
            let nested_ok = (0..5).all(|idx| {
                let rel = format!("nested_{idx}/a/b/c/d/mod.rs");
                let expected = format!("pub const IDX: usize = {idx};\n");
                fs::read_to_string(sandbox.dev_worktree().join(&rel))
                    .ok()
                    .as_deref()
                    == Some(expected.as_str())
                    && fs::read_to_string(sandbox.agent_b_dir().join(&rel))
                        .ok()
                        .as_deref()
                        == Some(expected.as_str())
            });
            let moved_ok =
                fs::read_to_string(sandbox.dev_worktree().join("moved_pkg/inner/leaf/moved.rs"))
                    .ok()
                    .as_deref()
                    == Some("pub fn moved() -> bool { true }\n")
                    && fs::read_to_string(
                        sandbox.agent_a_dir().join("moved_pkg/inner/leaf/moved.rs"),
                    )
                    .ok()
                    .as_deref()
                        == Some("pub fn moved() -> bool { true }\n");
            nested_ok && moved_ok
        },
        Duration::from_secs(6),
    );
    engine.stop_watcher();

    assert!(
        synced,
        "Linux inotify 应在无需手动全量 flush 的情况下同步全部快速新建深层目录与移入目录树中的文件"
    );
    sandbox.cleanup().unwrap();
}

#[test]
fn case_sensitive_sibling_files_coexist_and_sync_independently_via_crdt() {
    let tmp = TempDirGuard::new("case-sensitive-crdt");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(
        &repo,
        &[
            (
                "src/Foo.rs",
                b"pub fn upper() -> &'static str { \"Foo\" }\n",
            ),
            (
                "src/foo.rs",
                b"pub fn lower() -> &'static str { \"foo\" }\n",
            ),
        ],
    );

    let sandbox =
        PairSandbox::create(&repo, None, "feature/case-sensitive", Some(&storage)).unwrap();
    let mut engine = SyncEngine::new(&sandbox).unwrap();

    // 两个智能体分别并发编辑 `src/Foo.rs` 与 `src/foo.rs`，在 Linux 大小写敏感文件系统上必须完全独立。
    fs::write(
        sandbox.agent_a_dir().join("src/Foo.rs"),
        "pub fn upper() -> &'static str { \"Foo-A\" }\n",
    )
    .unwrap();
    fs::write(
        sandbox.agent_b_dir().join("src/foo.rs"),
        "pub fn lower() -> &'static str { \"foo-B\" }\n",
    )
    .unwrap();

    let out_upper = engine
        .sync_file_from(ReplicaSite::AgentA, Path::new("src/Foo.rs"))
        .unwrap();
    let out_lower = engine
        .sync_file_from(ReplicaSite::AgentB, Path::new("src/foo.rs"))
        .unwrap();
    assert!(matches!(out_upper, SyncOutcome::Synced { .. }));
    assert!(matches!(out_lower, SyncOutcome::Synced { .. }));
    assert!(engine.flush_and_check_converged().unwrap());

    for root in [
        sandbox.dev_worktree(),
        sandbox.agent_a_dir(),
        sandbox.agent_b_dir(),
    ] {
        assert_eq!(
            fs::read_to_string(root.join("src/Foo.rs")).unwrap(),
            "pub fn upper() -> &'static str { \"Foo-A\" }\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("src/foo.rs")).unwrap(),
            "pub fn lower() -> &'static str { \"foo-B\" }\n"
        );
    }

    // 交付检查应独立追踪两个文件而无路径碰撞。
    let preview = sandbox.verify(None).unwrap();
    let changed: Vec<PathBuf> = preview
        .changed_files
        .iter()
        .map(|f| f.path.clone())
        .collect();
    assert!(changed.contains(&PathBuf::from("src/Foo.rs")));
    assert!(changed.contains(&PathBuf::from("src/foo.rs")));
    sandbox.cleanup().unwrap();
}

#[test]
fn sweep_retired_treats_different_case_worktree_paths_as_distinct_on_linux() {
    let tmp = TempDirGuard::new("case-sensitive-sweep");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(&repo, &[("src/lib.rs", b"pub fn ok() {}\n")]);

    let sandbox = PairSandbox::create(&repo, None, "feature/case-sweep", Some(&storage)).unwrap();
    let dev_dir = sandbox.dev_worktree().to_path_buf();
    let session_dir = sandbox.storage_dir().to_path_buf();
    sandbox.retire_and_cleanup_best_effort(true);
    assert!(dev_dir.is_dir());

    // 1. 仅改变路径大小写（`Dev-Worktree` 而非 `dev-worktree`）在 Linux 上属于不同目录，不得误判为受保护。
    let different_case_path = session_dir.join("Dev-Worktree/src/lib.rs");
    assert_eq!(
        PairSandbox::sweep_retired_sandboxes(&repo, Some(&storage), &[different_case_path]),
        1,
        "Linux 上大小写不同的路径不应阻止清扫退役沙盒"
    );
    assert!(!dev_dir.exists());

    // 2. 精确大小写匹配时必须保持保护。
    let sandbox2 =
        PairSandbox::create(&repo, None, "feature/case-sweep-exact", Some(&storage)).unwrap();
    let dev_dir2 = sandbox2.dev_worktree().to_path_buf();
    sandbox2.retire_and_cleanup_best_effort(true);
    assert!(dev_dir2.is_dir());

    let exact_case_path = dev_dir2.join("src/lib.rs");
    assert_eq!(
        PairSandbox::sweep_retired_sandboxes(&repo, Some(&storage), &[exact_case_path]),
        0,
        "精确大小写路径必须保护退役的 dev-worktree"
    );
    assert!(dev_dir2.is_dir());

    assert_eq!(
        PairSandbox::sweep_retired_sandboxes(&repo, Some(&storage), &[]),
        1
    );
    assert!(!dev_dir2.exists());
}

#[test]
fn inotify_and_sync_skip_directory_and_file_symlinks_pointing_outside_replica() {
    let tmp = TempDirGuard::new("inotify-symlink-escape");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    let outside = tmp.path().join("outside-secret");
    fs::create_dir_all(&outside).unwrap();
    let outside_secret = outside.join("secret.txt");
    fs::write(&outside_secret, "top-secret-original\n").unwrap();
    init_temp_repo(&repo, &[("src/lib.rs", b"pub fn ok() {}\n")]);

    let sandbox =
        PairSandbox::create(&repo, None, "feature/no-symlink-escape", Some(&storage)).unwrap();
    let mut engine = SyncEngine::new(&sandbox).unwrap();
    engine.start_watcher().unwrap();

    // 在 `agent-a/` 内创建指向副本外部目录与外部文件的符号链接，并写入一个合法文件作为轮询完成栅栏。
    symlink(&outside, sandbox.agent_a_dir().join("ext_dir")).unwrap();
    symlink(&outside_secret, sandbox.agent_a_dir().join("ext_file.txt")).unwrap();
    fs::write(
        sandbox.agent_a_dir().join("src/legit.rs"),
        "pub fn legit() -> bool { true }\n",
    )
    .unwrap();

    let legit_synced = wait_until_synced(
        &mut engine,
        || {
            fs::read_to_string(sandbox.dev_worktree().join("src/legit.rs"))
                .ok()
                .as_deref()
                == Some("pub fn legit() -> bool { true }\n")
                && fs::read_to_string(sandbox.agent_b_dir().join("src/legit.rs"))
                    .ok()
                    .as_deref()
                    == Some("pub fn legit() -> bool { true }\n")
        },
        Duration::from_secs(6),
    );
    engine.stop_watcher();

    assert!(legit_synced, "同批次合法源码文件应正常完成 inotify 同步");
    assert!(
        !sandbox.dev_worktree().join("ext_dir").exists(),
        "目录符号链接内的外部文件绝不可被复制到 dev-worktree"
    );
    assert!(
        !sandbox.agent_b_dir().join("ext_dir").exists(),
        "目录符号链接内的外部文件绝不可被复制到 agent-b"
    );
    assert!(!sandbox.dev_worktree().join("ext_file.txt").exists());
    assert!(!sandbox.agent_b_dir().join("ext_file.txt").exists());

    // 显式调用 `sync_file_from` 时，经由符号链接读取或从另一副本反向写回均必须被跳过，绝不改写外部原文件。
    assert_eq!(
        engine
            .sync_file_from(ReplicaSite::AgentA, Path::new("ext_dir/secret.txt"))
            .unwrap(),
        SyncOutcome::Skipped
    );
    assert_eq!(
        engine
            .sync_file_from(ReplicaSite::AgentA, Path::new("ext_file.txt"))
            .unwrap(),
        SyncOutcome::Skipped
    );

    fs::create_dir_all(sandbox.dev_worktree().join("ext_dir")).unwrap();
    fs::write(
        sandbox.dev_worktree().join("ext_dir/secret.txt"),
        "attempted-overwrite\n",
    )
    .unwrap();
    assert_eq!(
        engine
            .sync_file_from(ReplicaSite::Dev, Path::new("ext_dir/secret.txt"))
            .unwrap(),
        SyncOutcome::Skipped
    );
    assert_eq!(
        fs::read_to_string(&outside_secret).unwrap(),
        "top-secret-original\n",
        "后续同步写回绝不可穿透符号链接修改副本外部原文件"
    );

    sandbox.cleanup().unwrap();
}

#[test]
fn inotify_propagates_tracked_directory_rename_without_eisdir_or_dropping_batch() {
    let tmp = TempDirGuard::new("inotify-dir-rename");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(
        &repo,
        &[
            ("old_mod/a.rs", b"pub fn a() -> i32 { 1 }\n"),
            ("old_mod/sub/b.rs", b"pub fn b() -> i32 { 2 }\n"),
        ],
    );

    let sandbox = PairSandbox::create(&repo, None, "feature/dir-rename", Some(&storage)).unwrap();
    let mut engine = SyncEngine::new(&sandbox).unwrap();
    engine.start_watcher().unwrap();

    // 重命名已跟踪目录 `old_mod` -> `new_mod` 并写入同批兄弟文件：`old_mod` 在对端仍是目录，
    // `poll_watcher` 绝不可因读取对端目录触发 `EISDIR` 而中断批次。
    fs::rename(
        sandbox.agent_a_dir().join("old_mod"),
        sandbox.agent_a_dir().join("new_mod"),
    )
    .unwrap();
    fs::write(
        sandbox.agent_a_dir().join("after_rename.rs"),
        "pub const AFTER: bool = true;\n",
    )
    .unwrap();

    let converged = wait_until_synced(
        &mut engine,
        || {
            !sandbox.dev_worktree().join("old_mod/a.rs").exists()
                && !sandbox.dev_worktree().join("old_mod/sub/b.rs").exists()
                && !sandbox.agent_b_dir().join("old_mod/a.rs").exists()
                && !sandbox.agent_b_dir().join("old_mod/sub/b.rs").exists()
                && fs::read_to_string(sandbox.dev_worktree().join("new_mod/a.rs"))
                    .ok()
                    .as_deref()
                    == Some("pub fn a() -> i32 { 1 }\n")
                && fs::read_to_string(sandbox.agent_b_dir().join("new_mod/sub/b.rs"))
                    .ok()
                    .as_deref()
                    == Some("pub fn b() -> i32 { 2 }\n")
                && fs::read_to_string(sandbox.dev_worktree().join("after_rename.rs"))
                    .ok()
                    .as_deref()
                    == Some("pub const AFTER: bool = true;\n")
        },
        Duration::from_secs(6),
    );
    engine.stop_watcher();

    assert!(
        converged,
        "目录重命名应无 EISDIR 地传播旧后代删除、新目录文件与同批后续事件"
    );
    sandbox.cleanup().unwrap();
}

#[test]
fn inotify_applies_ancestor_gitignore_when_moving_populated_subtree() {
    let tmp = TempDirGuard::new("inotify-ancestor-gitignore");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(
        &repo,
        &[
            ("packages/.gitignore", b"*.local\n"),
            ("packages/index.rs", b"pub fn pkg() {}\n"),
        ],
    );

    let sandbox =
        PairSandbox::create(&repo, None, "feature/ancestor-ignore", Some(&storage)).unwrap();
    let mut engine = SyncEngine::new(&sandbox).unwrap();
    engine.start_watcher().unwrap();

    // 在沙盒外部准备包含正常源码与 `*.local` 忽略文件的目录树，整体移入 `packages/new_pkg/`。
    let staged = tmp.path().join("staged-pkg");
    fs::create_dir_all(staged.join("nested")).unwrap();
    fs::write(staged.join("keep.rs"), "pub fn keep() {}\n").unwrap();
    fs::write(staged.join("secret.local"), "ignored-by-parent\n").unwrap();
    fs::write(staged.join("nested/deep.local"), "also-ignored\n").unwrap();
    fs::rename(&staged, sandbox.agent_a_dir().join("packages/new_pkg")).unwrap();

    let synced = wait_until_synced(
        &mut engine,
        || {
            fs::read_to_string(sandbox.dev_worktree().join("packages/new_pkg/keep.rs"))
                .ok()
                .as_deref()
                == Some("pub fn keep() {}\n")
                && fs::read_to_string(sandbox.agent_b_dir().join("packages/new_pkg/keep.rs"))
                    .ok()
                    .as_deref()
                    == Some("pub fn keep() {}\n")
        },
        Duration::from_secs(6),
    );
    engine.stop_watcher();

    assert!(synced, "移入子树内的非忽略文件应正常同步");
    assert!(
        !sandbox
            .dev_worktree()
            .join("packages/new_pkg/secret.local")
            .exists(),
        "上层 packages/.gitignore 排除的 *.local 文件绝不可被同步到 dev-worktree"
    );
    assert!(
        !sandbox
            .agent_b_dir()
            .join("packages/new_pkg/secret.local")
            .exists(),
        "上层 packages/.gitignore 排除的 *.local 文件绝不可被同步到 agent-b"
    );
    assert!(
        !sandbox
            .dev_worktree()
            .join("packages/new_pkg/nested/deep.local")
            .exists()
    );
    assert!(
        !sandbox
            .agent_b_dir()
            .join("packages/new_pkg/nested/deep.local")
            .exists()
    );
    sandbox.cleanup().unwrap();
}

#[test]
fn inotify_poll_preserves_unrelated_files_and_retries_after_dir_scan_error() {
    let tmp = TempDirGuard::new("inotify-scan-err-retry");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(&repo, &[("src/lib.rs", b"pub fn ok() {}\n")]);

    let sandbox = PairSandbox::create(&repo, None, "feature/scan-retry", Some(&storage)).unwrap();
    let mut engine = SyncEngine::new(&sandbox).unwrap();
    engine.start_watcher().unwrap();

    // 在外部构造包含不可读子目录的目录树并整体移入 `agent-a/locked_tree`，同时修改无关文件 `src/lib.rs`。
    let staged = tmp.path().join("staged-locked");
    let locked_sub = staged.join("secret_sub");
    fs::create_dir_all(&locked_sub).unwrap();
    fs::write(locked_sub.join("recovered.rs"), "pub fn recovered() {}\n").unwrap();
    fs::set_permissions(&locked_sub, fs::Permissions::from_mode(0o000)).unwrap();

    // 以 root / CAP_DAC_OVERRIDE 运行的容器会绕过 chmod 000 权限位；确认当前进程确实无法读取后再断言扫描错误。
    if fs::read_dir(&locked_sub).is_ok() {
        fs::set_permissions(&locked_sub, fs::Permissions::from_mode(0o755)).unwrap();
        engine.stop_watcher();
        sandbox.cleanup().unwrap();
        return;
    }

    fs::rename(&staged, sandbox.agent_a_dir().join("locked_tree")).unwrap();
    fs::write(
        sandbox.agent_a_dir().join("src/lib.rs"),
        "pub fn ok() { /* unrelated */ }\n",
    )
    .unwrap();

    // 等待监视器同时捕获移入目录与无关文件；即使目录扫描返回权限错误，无关文件仍必须已同步到对端。
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut saw_scan_err = false;
    let mut unrelated_synced = false;
    while Instant::now() < deadline {
        if engine.poll_watcher().is_err() {
            saw_scan_err = true;
        }
        unrelated_synced = fs::read_to_string(sandbox.dev_worktree().join("src/lib.rs"))
            .ok()
            .as_deref()
            == Some("pub fn ok() { /* unrelated */ }\n")
            && fs::read_to_string(sandbox.agent_b_dir().join("src/lib.rs"))
                .ok()
                .as_deref()
                == Some("pub fn ok() { /* unrelated */ }\n");
        if saw_scan_err && unrelated_synced {
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }

    // 恢复目录读权限（确保无论断言成败都能正常清理临时目录）。
    let locked_in_replica = sandbox.agent_a_dir().join("locked_tree/secret_sub");
    fs::set_permissions(&locked_in_replica, fs::Permissions::from_mode(0o755)).unwrap();

    assert!(unrelated_synced, "目录扫描出错时同批无关文件绝不可被丢弃");
    assert!(
        saw_scan_err,
        "不可读子目录扫描应向上报告错误并将事件保留待重试"
    );

    // 恢复权限后不产生任何新的文件写入，仅再次调用 `poll_watcher()` 即应从重试队列补全同步。
    let recovered = wait_until_synced(
        &mut engine,
        || {
            fs::read_to_string(
                sandbox
                    .dev_worktree()
                    .join("locked_tree/secret_sub/recovered.rs"),
            )
            .ok()
            .as_deref()
                == Some("pub fn recovered() {}\n")
                && fs::read_to_string(
                    sandbox
                        .agent_b_dir()
                        .join("locked_tree/secret_sub/recovered.rs"),
                )
                .ok()
                .as_deref()
                    == Some("pub fn recovered() {}\n")
        },
        Duration::from_secs(3),
    );
    engine.stop_watcher();

    assert!(
        recovered,
        "保留的失败目录扫描信号应在后续 poll_watcher 中自动重试并同步"
    );
    sandbox.cleanup().unwrap();
}

#[test]
fn flush_surfaces_file_vs_directory_and_fifo_conflicts_without_blocking() {
    let tmp = TempDirGuard::new("type-conflicts");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(&repo, &[("src/lib.rs", b"pub fn ok() {}\n")]);

    let sandbox =
        PairSandbox::create(&repo, None, "feature/type-conflicts", Some(&storage)).unwrap();
    let mut engine = SyncEngine::new(&sandbox).unwrap();

    // 1. Agent A 创建普通文件 `src/pkg`，Agent B 创建目录 `src/pkg` 与文件 `src/pkg/mod.rs`。
    fs::write(sandbox.agent_a_dir().join("src/pkg"), "file content\n").unwrap();
    fs::create_dir_all(sandbox.agent_b_dir().join("src/pkg")).unwrap();
    fs::write(
        sandbox.agent_b_dir().join("src/pkg/mod.rs"),
        "pub fn m() {}\n",
    )
    .unwrap();

    // 同步时安全跳过写入，但最终收敛校验必须报告 `Ok(false)` 而绝不误判为可交付。
    assert_eq!(
        engine
            .sync_file_from(ReplicaSite::AgentA, Path::new("src/pkg"))
            .unwrap(),
        SyncOutcome::Skipped
    );
    assert_eq!(
        engine
            .sync_file_from(ReplicaSite::AgentB, Path::new("src/pkg/mod.rs"))
            .unwrap(),
        SyncOutcome::Skipped
    );
    assert!(
        !engine.flush_and_check_converged().unwrap(),
        "普通文件与目录/子文件路径冲突时绝不可宣告已收敛"
    );

    // 清理冲突后恢复一致。
    fs::remove_file(sandbox.agent_a_dir().join("src/pkg")).unwrap();
    fs::remove_dir_all(sandbox.agent_b_dir().join("src/pkg")).unwrap();
    assert!(engine.flush_and_check_converged().unwrap());

    // 2. 将已跟踪文件 `src/lib.rs` 在 Agent A 上替换为命名管道（FIFO），校验必须不阻塞且返回 `Ok(false)`。
    let fifo_path = sandbox.agent_a_dir().join("src/lib.rs");
    fs::remove_file(&fifo_path).unwrap();
    let status = Command::new("mkfifo")
        .arg(&fifo_path)
        .status()
        .expect("执行 mkfifo 失败");
    assert!(status.success(), "mkfifo 应成功创建命名管道");

    let started = Instant::now();
    let converged = engine.flush_and_check_converged().unwrap();
    assert!(!converged, "已跟踪文件变为 FIFO 时必须判为未收敛");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "检查 FIFO 不得打开阻塞，实际耗时 {:?}",
        started.elapsed()
    );

    sandbox.cleanup().unwrap();
}

#[test]
fn ancestor_dir_exclusion_prunes_nested_negation_and_retires_newly_ignored_tracked_files() {
    let tmp = TempDirGuard::new("ignore-prune-retire");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(
        &repo,
        &[
            ("packages/.gitignore", b"cache/\n"),
            ("packages/generated.txt", b"v1\n"),
        ],
    );

    let sandbox = PairSandbox::create(&repo, None, "feature/ignore-prune", Some(&storage)).unwrap();
    let mut engine = SyncEngine::new(&sandbox).unwrap();
    engine.start_watcher().unwrap();

    // 1. `packages/.gitignore` 排除了 `cache/`；即便 `packages/cache/.gitignore` 写了 `!keep.txt`，
    //    按 Git 目录剪枝语义也绝不可读取子目录内的反选规则并同步 `packages/cache/keep.txt`。
    fs::create_dir_all(sandbox.agent_a_dir().join("packages/cache")).unwrap();
    fs::write(
        sandbox.agent_a_dir().join("packages/cache/.gitignore"),
        "!keep.txt\n",
    )
    .unwrap();
    fs::write(
        sandbox.agent_a_dir().join("packages/cache/keep.txt"),
        "must-stay-ignored\n",
    )
    .unwrap();
    assert_eq!(
        engine
            .sync_file_from(ReplicaSite::AgentA, Path::new("packages/cache/keep.txt"))
            .unwrap(),
        SyncOutcome::Skipped
    );
    assert!(
        !sandbox
            .dev_worktree()
            .join("packages/cache/keep.txt")
            .exists()
    );
    assert!(
        !sandbox
            .agent_b_dir()
            .join("packages/cache/keep.txt")
            .exists()
    );

    // 2. 已跟踪的 `packages/generated.txt` 后续被加入 `packages/.gitignore` 并在 Agent A 上修改，
    //    应自动从跟踪集合退场，使 `flush_and_check_converged` 仍正常返回 `Ok(true)`。
    fs::write(
        sandbox.agent_a_dir().join("packages/.gitignore"),
        "cache/\ngenerated.txt\n",
    )
    .unwrap();
    fs::write(
        sandbox.agent_a_dir().join("packages/generated.txt"),
        "v2-agent-a-only\n",
    )
    .unwrap();
    assert!(
        engine.flush_and_check_converged().unwrap(),
        "新增忽略规则使已跟踪文件转为忽略后，收敛校验应保持一致并返回 Ok(true)"
    );
    engine.stop_watcher();
    sandbox.cleanup().unwrap();
}

#[test]
fn watcher_registration_does_not_follow_cross_replica_directory_symlink() {
    let tmp = TempDirGuard::new("watcher-no-follow-link");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(&repo, &[("src/lib.rs", b"pub fn v() -> i32 { 1 }\n")]);

    let sandbox =
        PairSandbox::create(&repo, None, "feature/no-follow-watch", Some(&storage)).unwrap();
    // 在启动 watcher 前，在 `agent-b` 内放一个指向 `agent-a/src` 的目录符号链接；
    // 若 watcher 跟随符号链接注册，后注册的 `agent-b` 会覆写该 inode 的监视路径，导致 `agent-a/src` 后续保存被丢弃。
    symlink(
        sandbox.agent_a_dir().join("src"),
        sandbox.agent_b_dir().join("link_to_a_src"),
    )
    .unwrap();

    let mut engine = SyncEngine::new(&sandbox).unwrap();
    engine.start_watcher().unwrap();

    fs::write(
        sandbox.agent_a_dir().join("src/lib.rs"),
        "pub fn v() -> i32 { 99 }\n",
    )
    .unwrap();
    let synced = wait_until_synced(
        &mut engine,
        || {
            fs::read_to_string(sandbox.dev_worktree().join("src/lib.rs"))
                .ok()
                .as_deref()
                == Some("pub fn v() -> i32 { 99 }\n")
                && fs::read_to_string(sandbox.agent_b_dir().join("src/lib.rs"))
                    .ok()
                    .as_deref()
                    == Some("pub fn v() -> i32 { 99 }\n")
        },
        Duration::from_secs(6),
    );
    engine.stop_watcher();

    assert!(
        synced,
        "禁用符号链接跟随后，跨副本目录符号链接不得劫持原目录的 inotify 监视事件"
    );
    sandbox.cleanup().unwrap();
}

#[test]
fn writeback_retry_does_not_duplicate_edits_when_peer_is_temporarily_readonly() {
    let tmp = TempDirGuard::new("writeback-retry-no-dup");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(&repo, &[("src/lib.rs", b"pub fn base() {}\n")]);

    let sandbox =
        PairSandbox::create(&repo, None, "feature/writeback-retry", Some(&storage)).unwrap();
    let mut engine = SyncEngine::new(&sandbox).unwrap();

    let dev_file = sandbox.dev_worktree().join("src/lib.rs");
    fs::set_permissions(&dev_file, fs::Permissions::from_mode(0o444)).unwrap();

    // 兼容以 root / CAP_DAC_OVERRIDE 运行的容器：仅当只读权限位实际生效时继续验证写回重试。
    if fs::OpenOptions::new().write(true).open(&dev_file).is_ok() {
        fs::set_permissions(&dev_file, fs::Permissions::from_mode(0o644)).unwrap();
        sandbox.cleanup().unwrap();
        return;
    }

    // Agent A 插入一行，并在 Dev 只读期间重复触发多次同步重试；CRDT 文档不得重复应用同一编辑。
    fs::write(
        sandbox.agent_a_dir().join("src/lib.rs"),
        "pub fn base() {}\npub fn inserted_once() {}\n",
    )
    .unwrap();
    for _ in 0..3 {
        assert!(
            engine
                .sync_file_from(ReplicaSite::AgentA, Path::new("src/lib.rs"))
                .is_err(),
            "Dev 副本只读时写回必须返回错误"
        );
    }

    // 在 Dev 依然只读期间 Agent A 继续追加第二行并再次失败重试，应只增量吸收第二行。
    fs::write(
        sandbox.agent_a_dir().join("src/lib.rs"),
        "pub fn base() {}\npub fn inserted_once() {}\npub fn inserted_second() {}\n",
    )
    .unwrap();
    assert!(
        engine
            .sync_file_from(ReplicaSite::AgentA, Path::new("src/lib.rs"))
            .is_err()
    );

    // 恢复 Dev 可写权限后重试同步，三份副本必须精确收敛且每行仅出现一次。
    fs::set_permissions(&dev_file, fs::Permissions::from_mode(0o644)).unwrap();
    let _ = engine
        .sync_file_from(ReplicaSite::AgentA, Path::new("src/lib.rs"))
        .unwrap();
    assert!(engine.flush_and_check_converged().unwrap());

    let expected = "pub fn base() {}\npub fn inserted_once() {}\npub fn inserted_second() {}\n";
    assert_eq!(fs::read_to_string(&dev_file).unwrap(), expected);
    assert_eq!(
        fs::read_to_string(sandbox.agent_a_dir().join("src/lib.rs")).unwrap(),
        expected
    );
    assert_eq!(
        fs::read_to_string(sandbox.agent_b_dir().join("src/lib.rs")).unwrap(),
        expected
    );
    sandbox.cleanup().unwrap();
}

#[test]
fn temporary_gitignore_preserves_baseline_and_nested_exception_overrides_root_pattern() {
    let tmp = TempDirGuard::new("gitignore-resume-and-override");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(
        &repo,
        &[
            ("packages/.gitignore", b""),
            ("packages/generated.txt", b"header\nshared-body\n"),
            ("fixtures/.gitignore", b"!sample.json\n"),
            ("fixtures/sample.json", b"{\"v\": 1}\n"),
        ],
    );

    let sandbox =
        PairSandbox::create(&repo, None, "feature/gitignore-resume", Some(&storage)).unwrap();
    let mut engine = SyncEngine::new(&sandbox).unwrap();

    // 1. 临时将已跟踪文件加入 `packages/.gitignore`，在 A 上修改后取消忽略；应复用原共享基线而不重复原文。
    fs::write(
        sandbox.dev_worktree().join("packages/.gitignore"),
        "generated.txt\n",
    )
    .unwrap();
    let _ = engine
        .sync_file_from(ReplicaSite::Dev, Path::new("packages/.gitignore"))
        .unwrap();

    fs::write(
        sandbox.agent_a_dir().join("packages/generated.txt"),
        "header\nshared-body\nfrom-a\n",
    )
    .unwrap();
    assert!(
        engine.flush_and_check_converged().unwrap(),
        "忽略期间仅修改 Agent A 的副本不得阻塞收敛校验"
    );

    // 取消忽略后重新同步，Dev 与 Agent B 应精确合并 `from-a` 且共享原文仅出现一次。
    fs::write(sandbox.dev_worktree().join("packages/.gitignore"), "").unwrap();
    assert!(engine.flush_and_check_converged().unwrap());
    let expected_gen = "header\nshared-body\nfrom-a\n";
    assert_eq!(
        fs::read_to_string(sandbox.dev_worktree().join("packages/generated.txt")).unwrap(),
        expected_gen
    );
    assert_eq!(
        fs::read_to_string(sandbox.agent_a_dir().join("packages/generated.txt")).unwrap(),
        expected_gen
    );
    assert_eq!(
        fs::read_to_string(sandbox.agent_b_dir().join("packages/generated.txt")).unwrap(),
        expected_gen
    );

    // 2. 根 `.gitignore` 新增 `*.json` 时，未被排除的 `fixtures/` 下 `!sample.json` 白名单仍须生效。
    fs::write(sandbox.dev_worktree().join(".gitignore"), "*.json\n").unwrap();
    let _ = engine
        .sync_file_from(ReplicaSite::Dev, Path::new(".gitignore"))
        .unwrap();

    fs::write(
        sandbox.agent_a_dir().join("fixtures/sample.json"),
        "{\"v\": 2}\n",
    )
    .unwrap();
    fs::write(
        sandbox.agent_a_dir().join("fixtures/ignored.json"),
        "{\"ignored\": true}\n",
    )
    .unwrap();
    let _ = engine
        .sync_file_from(ReplicaSite::AgentA, Path::new("fixtures/sample.json"))
        .unwrap();
    let ignored_outcome = engine
        .sync_file_from(ReplicaSite::AgentA, Path::new("fixtures/ignored.json"))
        .unwrap();
    assert_eq!(ignored_outcome, SyncOutcome::Skipped);
    assert!(engine.flush_and_check_converged().unwrap());

    assert_eq!(
        fs::read_to_string(sandbox.dev_worktree().join("fixtures/sample.json")).unwrap(),
        "{\"v\": 2}\n"
    );
    assert_eq!(
        fs::read_to_string(sandbox.agent_b_dir().join("fixtures/sample.json")).unwrap(),
        "{\"v\": 2}\n"
    );
    assert!(
        !sandbox
            .dev_worktree()
            .join("fixtures/ignored.json")
            .exists(),
        "未命中白名单的 fixtures/ignored.json 必须继续保持忽略"
    );
    assert!(
        !sandbox.agent_b_dir().join("fixtures/ignored.json").exists(),
        "未命中白名单的 fixtures/ignored.json 不得同步到 Agent B"
    );
    sandbox.cleanup().unwrap();
}

#[test]
fn live_gitignore_removal_reconciles_edited_file_without_flush_or_reedit() {
    let tmp = TempDirGuard::new("live-gitignore-reconcile");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(
        &repo,
        &[
            ("packages/.gitignore", b""),
            ("packages/generated.txt", b"header\nshared-body\n"),
        ],
    );

    let sandbox =
        PairSandbox::create(&repo, None, "feature/live-gitignore", Some(&storage)).unwrap();
    let mut engine = SyncEngine::new(&sandbox).unwrap();
    engine.start_watcher().unwrap();

    // 1. 通过实时监视器将 `generated.txt` 加入 `packages/.gitignore`。
    fs::write(
        sandbox.dev_worktree().join("packages/.gitignore"),
        "generated.txt\n",
    )
    .unwrap();
    assert!(
        wait_until_synced(
            &mut engine,
            || {
                fs::read_to_string(sandbox.agent_a_dir().join("packages/.gitignore"))
                    .ok()
                    .as_deref()
                    == Some("generated.txt\n")
            },
            Duration::from_secs(6),
        ),
        "packages/.gitignore 应通过实时监视器同步到 Agent A"
    );

    // 2. 忽略期间仅修改 Agent A 上的 `packages/generated.txt`，Dev 与 Agent B 保持原内容。
    fs::write(
        sandbox.agent_a_dir().join("packages/generated.txt"),
        "header\nshared-body\nfrom-a\n",
    )
    .unwrap();
    thread::sleep(Duration::from_millis(120));
    let _ = engine.poll_watcher().unwrap();
    assert_eq!(
        fs::read_to_string(sandbox.dev_worktree().join("packages/generated.txt")).unwrap(),
        "header\nshared-body\n"
    );

    // 3. 仅修改 `packages/.gitignore` 移除忽略规则，绝不再触碰 `packages/generated.txt` 也不调用全量 flush；
    // 实时监视器必须在 `.gitignore` 生效后立即自动扫描受影响子树并复用原共享基线完成同步。
    fs::write(sandbox.agent_a_dir().join("packages/.gitignore"), "").unwrap();
    let expected = "header\nshared-body\nfrom-a\n";
    let reconciled = wait_until_synced(
        &mut engine,
        || {
            fs::read_to_string(sandbox.dev_worktree().join("packages/generated.txt"))
                .ok()
                .as_deref()
                == Some(expected)
                && fs::read_to_string(sandbox.agent_b_dir().join("packages/generated.txt"))
                    .ok()
                    .as_deref()
                    == Some(expected)
        },
        Duration::from_secs(6),
    );
    engine.stop_watcher();

    assert!(
        reconciled,
        "移除 .gitignore 规则后，实时监视器应自动对账受影响子树并将修改无重复地同步到 Dev 与 Agent B"
    );
    assert_eq!(
        fs::read_to_string(sandbox.agent_a_dir().join("packages/generated.txt")).unwrap(),
        expected
    );

    // 4. 模拟编辑器显式保存路径（NotifyDevSaved 在 watcher 轮询前先行调用 `sync_file_from(Dev, ...)`）：
    // 先重新忽略并在 A 上再次修改，再由 Dev 显式同步清空 `.gitignore`，随后仅调用 `poll_watcher()` 即应完成对账。
    fs::write(
        sandbox.dev_worktree().join("packages/.gitignore"),
        "generated.txt\n",
    )
    .unwrap();
    let _ = engine
        .sync_file_from(ReplicaSite::Dev, Path::new("packages/.gitignore"))
        .unwrap();
    fs::write(
        sandbox.agent_a_dir().join("packages/generated.txt"),
        "header\nshared-body\nfrom-a\nfrom-a-after-editor-save\n",
    )
    .unwrap();
    fs::write(sandbox.dev_worktree().join("packages/.gitignore"), "").unwrap();
    let _ = engine
        .sync_file_from(ReplicaSite::Dev, Path::new("packages/.gitignore"))
        .unwrap();

    let expected_after_save = "header\nshared-body\nfrom-a\nfrom-a-after-editor-save\n";
    let _ = engine.poll_watcher().unwrap();
    assert_eq!(
        fs::read_to_string(sandbox.dev_worktree().join("packages/generated.txt")).unwrap(),
        expected_after_save,
        "即使编辑器先通过 sync_file_from 同步了 .gitignore，下一次 poll_watcher 仍须对账受影响子树"
    );
    assert_eq!(
        fs::read_to_string(sandbox.agent_b_dir().join("packages/generated.txt")).unwrap(),
        expected_after_save,
        "Agent B 也必须在显式保存 .gitignore 后的下次 poll_watcher 中收到最新内容且无重复原文"
    );
    sandbox.cleanup().unwrap();
}

#[derive(Default)]
struct StubAgentState {
    turn_active: bool,
    events: VecDeque<PairAgentEvent>,
}

struct StubPairAgent(Arc<Mutex<StubAgentState>>);

impl PairAgent for StubPairAgent {
    fn prompt(&mut self, _text: &str) -> Result<(), PairError> {
        self.0.lock().unwrap().turn_active = true;
        Ok(())
    }

    fn steer(&mut self, _text: &str, _interrupt: bool) -> Result<(), PairError> {
        Ok(())
    }

    fn cancel(&mut self) -> Result<(), PairError> {
        self.0.lock().unwrap().turn_active = false;
        Ok(())
    }

    fn try_recv(&mut self) -> Option<PairAgentEvent> {
        self.0.lock().unwrap().events.pop_front()
    }

    fn is_turn_active(&self) -> bool {
        self.0.lock().unwrap().turn_active
    }

    fn shutdown(&mut self) {
        self.0.lock().unwrap().turn_active = false;
    }
}

#[test]
fn readonly_file_writeback_error_does_not_stall_unrelated_saves_or_agent_polling() {
    let tmp = TempDirGuard::new("readonly-no-stall-session");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(
        &repo,
        &[
            ("src/locked.rs", b"pub fn locked() {}\n"),
            ("src/unrelated.rs", b"pub fn ok() {}\n"),
        ],
    );

    let sandbox = PairSandbox::create(&repo, None, "feature/no-stall", Some(&storage)).unwrap();
    let locked_dev = sandbox.dev_worktree().join("src/locked.rs");
    fs::set_permissions(&locked_dev, fs::Permissions::from_mode(0o444)).unwrap();

    // 兼容以 root / CAP_DAC_OVERRIDE 运行的容器：确认只读权限位生效后再运行此测试。
    if fs::OpenOptions::new().write(true).open(&locked_dev).is_ok() {
        fs::set_permissions(&locked_dev, fs::Permissions::from_mode(0o644)).unwrap();
        sandbox.cleanup().unwrap();
        return;
    }

    let state_a = Arc::new(Mutex::new(StubAgentState::default()));
    let state_b = Arc::new(Mutex::new(StubAgentState::default()));
    let mut session = PairSession::start(
        sandbox,
        Box::new(StubPairAgent(Arc::clone(&state_a))),
        Box::new(StubPairAgent(Arc::clone(&state_b))),
        PairSessionConfig::new("验证单个只读文件写回失败不阻塞其余文件与智能体事件轮询"),
    )
    .unwrap();
    session.sync_engine_mut().start_watcher().unwrap();

    // Agent A 同时修改只读目标 `src/locked.rs` 与无关文件 `src/unrelated.rs`，并上报消息与回合结束事件。
    fs::write(
        session.sandbox().agent_a_dir().join("src/locked.rs"),
        "pub fn locked() {}\npub fn added_once() {}\n",
    )
    .unwrap();
    fs::write(
        session.sandbox().agent_a_dir().join("src/unrelated.rs"),
        "pub fn ok() { /* saved */ }\n",
    )
    .unwrap();
    {
        let mut guard = state_a.lock().unwrap();
        guard
            .events
            .push_back(PairAgentEvent::MessageChunk("done with batch\n".into()));
        guard.events.push_back(PairAgentEvent::TurnFinished {
            stop_reason: "end_turn".into(),
        });
    }

    let deadline = Instant::now() + Duration::from_secs(6);
    let mut saw_watcher_error = false;
    let mut unrelated_synced = false;
    let mut events_drained = 0usize;
    while Instant::now() < deadline {
        let report = session.poll().unwrap();
        if !report.watcher_errors.is_empty() {
            saw_watcher_error = true;
        }
        events_drained += report.events_processed;
        unrelated_synced =
            fs::read_to_string(session.sandbox().dev_worktree().join("src/unrelated.rs"))
                .ok()
                .as_deref()
                == Some("pub fn ok() { /* saved */ }\n")
                && fs::read_to_string(session.sandbox().agent_b_dir().join("src/unrelated.rs"))
                    .ok()
                    .as_deref()
                    == Some("pub fn ok() { /* saved */ }\n");
        if saw_watcher_error && unrelated_synced && events_drained >= 2 {
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }

    assert!(
        saw_watcher_error,
        "只读文件写回失败应通过 watcher_errors 上报"
    );
    assert!(
        unrelated_synced,
        "单个只读文件失败绝不可阻断同批或后续无关文件同步"
    );
    assert!(
        events_drained >= 2
            && session
                .timeline()
                .iter()
                .any(|entry| matches!(entry.kind, TimelineEventKind::TurnFinished { .. })),
        "单个只读文件失败绝不可阻断智能体消息与回合结束事件消费"
    );

    // 在 `src/locked.rs` 仍处于重试队列头部且依旧只读期间，新的无关保存也必须立即同步。
    fs::write(
        session.sandbox().agent_a_dir().join("src/unrelated.rs"),
        "pub fn ok() { /* saved-2 */ }\n",
    )
    .unwrap();
    let second_deadline = Instant::now() + Duration::from_secs(6);
    let mut second_synced = false;
    while Instant::now() < second_deadline {
        let _ = session.poll().unwrap();
        if fs::read_to_string(session.sandbox().dev_worktree().join("src/unrelated.rs"))
            .ok()
            .as_deref()
            == Some("pub fn ok() { /* saved-2 */ }\n")
        {
            second_synced = true;
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }
    assert!(
        second_synced,
        "重试队列中的失败路径不得卡死后续轮询中的新保存"
    );

    // 恢复 Dev 写权限后无需再次编辑 `src/locked.rs`，下一次 `poll()` 即应完成写回且不重复插入。
    fs::set_permissions(&locked_dev, fs::Permissions::from_mode(0o644)).unwrap();
    let final_report = session.poll().unwrap();
    assert!(
        final_report.watcher_errors.is_empty(),
        "恢复写权限后重试应成功且不再产生监视器错误"
    );
    let expected_locked = "pub fn locked() {}\npub fn added_once() {}\n";
    assert_eq!(fs::read_to_string(&locked_dev).unwrap(), expected_locked);
    assert_eq!(
        fs::read_to_string(session.sandbox().agent_a_dir().join("src/locked.rs")).unwrap(),
        expected_locked
    );
    assert_eq!(
        fs::read_to_string(session.sandbox().agent_b_dir().join("src/locked.rs")).unwrap(),
        expected_locked
    );

    session.sync_engine_mut().stop_watcher();
    session.cancel().unwrap();
}
