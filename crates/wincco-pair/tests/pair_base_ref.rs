//! 跨平台集成测试：验证 `PairSandbox::create_with_env` 使用非 `HEAD` 的本地与远程 `base_ref` 创建工作树。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use wincco_pair::PairSandbox;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wincco-pair-base-ref-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_git(cwd: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Pair Tester")
        .env("GIT_AUTHOR_EMAIL", "tester@wincco.local")
        .env("GIT_COMMITTER_NAME", "Pair Tester")
        .env("GIT_COMMITTER_EMAIL", "tester@wincco.local");
    for var in [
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
    ] {
        cmd.env_remove(var);
    }
    let out = cmd.output().expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn sandbox_creates_worktree_from_explicit_non_head_local_and_remote_base_ref() {
    let tmp = TempDirGuard::new("non-head");
    let bare = tmp.path().join("origin.git");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    fs::create_dir_all(&bare).unwrap();
    fs::create_dir_all(&repo).unwrap();

    run_git(&bare, &["init", "--bare", "-b", "main"]);
    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "core.autocrlf", "false"]);
    fs::write(repo.join("version.txt"), "main-v1\n").unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "main v1"]);
    run_git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
    run_git(&repo, &["push", "-u", "origin", "main"]);

    // 创建非 HEAD 的 `release/v1` 分支并推送至 `origin/release/v1`。
    run_git(&repo, &["checkout", "-b", "release/v1"]);
    fs::write(repo.join("version.txt"), "release-v1\n").unwrap();
    run_git(&repo, &["commit", "-am", "release v1"]);
    let release_oid = run_git(&repo, &["rev-parse", "HEAD"]);
    run_git(&repo, &["push", "-u", "origin", "release/v1"]);

    // 切回 `main` 并推进新提交，使 `HEAD != release/v1`。
    run_git(&repo, &["checkout", "main"]);
    fs::write(repo.join("version.txt"), "main-v2\n").unwrap();
    run_git(&repo, &["commit", "-am", "main v2"]);
    let head_oid = run_git(&repo, &["rev-parse", "HEAD"]);
    assert_ne!(head_oid, release_oid);

    // 1. 从本地非 HEAD 分支 `release/v1` 创建沙盒。
    let sandbox_local = PairSandbox::create_with_env(
        &repo,
        Some("release/v1"),
        "feat/from-local-release",
        Some(&storage),
        &[],
    )
    .expect("create sandbox from local release/v1");
    assert_eq!(sandbox_local.base_oid(), release_oid);
    assert_eq!(
        fs::read_to_string(sandbox_local.dev_worktree().join("version.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "release-v1\n"
    );
    assert_eq!(
        fs::read_to_string(sandbox_local.agent_a_dir().join("version.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "release-v1\n"
    );
    // 主仓库 HEAD 与工作区全程不受影响。
    assert_eq!(run_git(&repo, &["rev-parse", "HEAD"]), head_oid);
    sandbox_local.cleanup().unwrap();

    // 2. 删除本地 `release/v1` 后，从远程跟踪分支 `origin/release/v1` 创建沙盒。
    run_git(&repo, &["branch", "-D", "release/v1"]);
    let sandbox_remote = PairSandbox::create_with_env(
        &repo,
        Some("origin/release/v1"),
        "feat/from-remote-release",
        Some(&storage),
        &[],
    )
    .expect("create sandbox from origin/release/v1");
    assert_eq!(sandbox_remote.base_oid(), release_oid);
    assert_eq!(
        fs::read_to_string(sandbox_remote.dev_worktree().join("version.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "release-v1\n"
    );
    sandbox_remote.cleanup().unwrap();
}
