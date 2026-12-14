//! `PairSession::request_finish` 状态回滚与收尾同步路径追踪回归测试。

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use wincco_pair::{
    PairAgent, PairAgentEvent, PairError, PairSandbox, PairSession, PairSessionConfig,
    PairSessionState,
};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    path: PathBuf,
    restore_writable: Vec<PathBuf>,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wincco-pair-finish-{prefix}-{millis}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("创建临时测试目录失败");
        Self {
            path: dir,
            restore_writable: Vec::new(),
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn set_readonly(&mut self, file: &Path, readonly: bool) {
        let mut perms = fs::metadata(file).expect("读取文件权限失败").permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(readonly);
        fs::set_permissions(file, perms).expect("设置文件只读权限失败");
        if readonly {
            self.restore_writable.push(file.to_path_buf());
        }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        for file in &self.restore_writable {
            if let Ok(meta) = fs::metadata(file) {
                let mut perms = meta.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = fs::set_permissions(file, perms);
            }
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_git(cwd: &Path, args: &[&str]) {
    let mut cmd = Command::new("git");
    cmd.current_dir(cwd).args(args);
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
    let output = cmd.output().expect("执行 git 失败");
    assert!(
        output.status.success(),
        "git {:?} 失败：{}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn init_temp_repo(dir: &Path, files: &[(&str, &[u8])]) {
    fs::create_dir_all(dir).expect("创建仓库目录失败");
    run_git(dir, &["init", "-b", "main"]);
    run_git(dir, &["config", "user.name", "WincCo Test"]);
    run_git(dir, &["config", "user.email", "test@wincco.local"]);
    run_git(dir, &["config", "core.autocrlf", "false"]);
    for (rel, content) in files {
        let abs = dir.join(rel);
        if let Some(parent) = abs.parent() {
            fs::create_dir_all(parent).expect("创建父目录失败");
        }
        fs::write(&abs, content).expect("写入初始文件失败");
    }
    run_git(dir, &["add", "-A"]);
    run_git(dir, &["commit", "-m", "chore: initial commit"]);
}

struct StubAgent {
    events: VecDeque<PairAgentEvent>,
    active: bool,
}

impl StubAgent {
    fn new() -> Self {
        Self {
            events: VecDeque::new(),
            active: false,
        }
    }
}

impl PairAgent for StubAgent {
    fn prompt(&mut self, _text: &str) -> Result<(), PairError> {
        Ok(())
    }

    fn steer(&mut self, _text: &str, _interrupt: bool) -> Result<(), PairError> {
        Ok(())
    }

    fn cancel(&mut self) -> Result<(), PairError> {
        self.active = false;
        Ok(())
    }

    fn try_recv(&mut self) -> Option<PairAgentEvent> {
        self.events.pop_front()
    }

    fn is_turn_active(&self) -> bool {
        self.active
    }

    fn shutdown(&mut self) {}
}

#[test]
fn request_finish_rolls_back_state_on_writeback_error_and_tracks_finish_synced_dev_files() {
    let mut tmp = TempDirGuard::new("rollback");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("sandboxes");
    init_temp_repo(&repo, &[("note.txt", b"initial\n")]);

    let sandbox = PairSandbox::create(&repo, None, "feat/finish-rollback", Some(&storage))
        .expect("创建沙盒失败");
    let mut session = PairSession::start(
        sandbox,
        Box::new(StubAgent::new()),
        Box::new(StubAgent::new()),
        PairSessionConfig::new("Verify rollback on request_finish error"),
    )
    .expect("启动会话失败");

    let dev_note = session.sandbox().dev_worktree().join("note.txt");
    let agent_a_note = session.sandbox().agent_a_dir().join("note.txt");

    // 1. 从 Active 触发收尾：把 dev-worktree/note.txt 设为只读并改写 agent-a/note.txt，
    //    flush_and_check_converged 写回失败时状态必须回滚为 Active，绝不能停留在 Finishing。
    tmp.set_readonly(&dev_note, true);
    fs::write(&agent_a_note, b"updated from agent a\n").expect("写入 agent-a 失败");

    let err = session
        .request_finish(None)
        .expect_err("只读目标文件写回失败应返回错误");
    assert!(
        matches!(err, PairError::Io { .. }),
        "预期 IO 写回错误，实际：{err:?}"
    );
    assert_eq!(session.state(), PairSessionState::Active);

    // 2. 恢复写权限后再次收尾：成功收敛为 ReadyForDelivery，并记录实际同步到 dev-worktree 的路径。
    tmp.set_readonly(&dev_note, false);
    let preview = session
        .request_finish(None)
        .expect("恢复写权限后收尾应成功");
    assert_eq!(session.state(), PairSessionState::ReadyForDelivery);
    assert_eq!(
        fs::read_to_string(&dev_note).expect("读取 dev note 失败"),
        "updated from agent a\n"
    );
    assert!(
        preview
            .changed_files
            .iter()
            .any(|f| f.path == Path::new("note.txt"))
    );
    let synced = session.take_finish_synced_dev_files();
    assert!(
        synced.contains(&PathBuf::from("note.txt")),
        "request_finish 应记录收敛写入 dev-worktree 的相对路径，实际：{synced:?}"
    );

    // 3. 在 ReadyForDelivery（已有 last_preview）状态下再次收尾遇到写回错误：
    //    必须回滚回 ReadyForDelivery，绝不能卡死在 Finishing。
    tmp.set_readonly(&dev_note, true);
    fs::write(&agent_a_note, b"second edit from agent a\n").expect("写入 agent-a 失败");
    assert!(session.request_finish(None).is_err());
    assert_eq!(session.state(), PairSessionState::ReadyForDelivery);

    tmp.set_readonly(&dev_note, false);
    let _ = session.cancel();
}
