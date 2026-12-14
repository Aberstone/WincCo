//! `PairSession::request_finish` 状态回滚（含 `Active` / `ReadyForDelivery` 失败后清零预览与拒绝陈旧交付）
//! 与收尾同步路径追踪回归测试。
//!
//! 故障注入不依赖 `set_readonly(true)`（Linux `root` 下 `CAP_DAC_OVERRIDE` 会绕过 `0444`），
//! 而是使用跨平台且在任何权限级别下均确定性失败的目录/文件冲突与 `poll()` 错误路径。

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
        Self { path: dir }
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

/// 将 `dev_target` 替换为含子目录的目录，在 Linux(含 root)/macOS/Windows 下均确定性阻断收敛写回。
fn replace_file_with_dir(target: &Path) {
    fs::remove_file(target).expect("删除目标文件失败");
    fs::create_dir_all(target.join("keep")).expect("创建冲突目录失败");
}

fn restore_dir_to_file(target: &Path, content: &[u8]) {
    fs::remove_dir_all(target).expect("清理冲突目录失败");
    fs::write(target, content).expect("恢复目标文件失败");
}

#[test]
fn request_finish_errors_always_roll_back_to_active_clear_preview_and_block_stale_delivery() {
    let tmp = TempDirGuard::new("rollback");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("sandboxes");
    init_temp_repo(&repo, &[("note.txt", b"initial\n")]);

    let sandbox = PairSandbox::create(&repo, None, "feat/finish-rollback", Some(&storage))
        .expect("创建沙盒失败");
    let mut session = PairSession::start(
        sandbox,
        Box::new(StubAgent::new()),
        Box::new(StubAgent::new()),
        PairSessionConfig::new("Verify unconditional rollback to Active on request_finish error"),
    )
    .expect("启动会话失败");

    let dev_note = session.sandbox().dev_worktree().join("note.txt");
    let agent_a_note = session.sandbox().agent_a_dir().join("note.txt");

    // 1. 从 Active 触发收尾：用目录替换 dev-worktree/note.txt 并修改 agent-a/note.txt，
    //    在任意 OS / root 权限下均确定性失败，状态必须回滚为 Active 且预览为空。
    replace_file_with_dir(&dev_note);
    fs::write(&agent_a_note, b"updated from agent a\n").expect("写入 agent-a 失败");

    assert!(
        session.request_finish(None).is_err(),
        "文件/目录冲突必须导致 request_finish 返回错误"
    );
    assert_eq!(session.state(), PairSessionState::Active);
    assert!(session.delivery_preview().is_none());

    // 2. 解除冲突后再次收尾：成功收敛为 ReadyForDelivery，并记录实际同步到 dev-worktree 的路径。
    restore_dir_to_file(&dev_note, b"initial\n");
    let preview = session.request_finish(None).expect("解除冲突后收尾应成功");
    assert_eq!(session.state(), PairSessionState::ReadyForDelivery);
    assert!(session.delivery_preview().is_some());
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

    // 3. 从 ReadyForDelivery 再次收尾时引入未同步的 Agent 新改动与目录冲突：
    //    失败后必须无条件回退到 Active、清空陈旧 last_preview，并拒绝 try_deliver_branch 提交陈旧快照！
    replace_file_with_dir(&dev_note);
    fs::write(&agent_a_note, b"unsynced second edit from agent a\n").expect("写入 agent-a 失败");

    assert!(
        session.request_finish(None).is_err(),
        "ReadyForDelivery 重验证遇到冲突必须报错"
    );
    assert_eq!(session.state(), PairSessionState::Active);
    assert!(
        session.delivery_preview().is_none(),
        "失败的二次收尾必须清空陈旧预览，防止误交付旧版 dev-worktree"
    );
    let deliver_err = session
        .try_deliver_branch("feat: attempt stale delivery")
        .expect_err("回滚至 Active 后绝不能允许交付陈旧快照");
    assert!(
        matches!(deliver_err, PairError::InvalidSessionState { .. }),
        "预期 InvalidSessionState，实际：{deliver_err:?}"
    );

    let _ = session.cancel();
}
