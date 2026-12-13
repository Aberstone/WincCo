//! `wincco-pair` 单元测试与端到端集成测试套件。
//!
//! 覆盖：
//! 1. 单工作树三目录沙盒隔离、忽略目录排除、主仓库分支与未提交改动保护；
//! 2. 纯 Rust RGA 序列 CRDT 任意乱序排列收敛与合并坐标系行号映射；
//! 3. `SearchBox.tsx` 三方并发编辑收敛、Windows `\r\n` 换行保留与零回声循环；
//! 4. 新建文件、删除传播、二进制跳过与 `notify` 实时监视器同步；
//! 5. 同行/重叠/整文件并发修改、并发新建文件与 Modify-Wins 并发删改的纯 RGA CRDT 自动无冲突收敛；
//! 6. 平等结对伙伴交互协议、防乒乓循环保护与实时 `PeerPresence` 更新；
//! 7. 完整模拟 `SearchBox` `a` vs `ab` 异步高亮竞态结对会话、验证、恢复开发与本地单提交分支交付。

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use wincco_pair::{
    ChangedFileKind, CrdtDoc, CrdtOp, JumpLocation, OpId, PairAgent, PairAgentEvent, PairError,
    PairPeer, PairSandbox, PairSession, PairSessionConfig, PairSessionState, PeerActivityKind,
    PeerIntentKind, RETIRED_MARKER_FILE, RelayPolicy, ReplicaSite, SelectionContext, SyncEngine,
    SyncOutcome, TargetPeer, TimelineEventKind, build_initial_framing_prompt, diff_to_ops,
    extract_peer_intents,
};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

/// 临时测试根目录句柄，离开作用域时尽量自动清理。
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
            "wincco-pair-test-{prefix}-{millis}-{}-{seq}",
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

/// 清理父进程继承的 `GIT_*` 变量并执行 `git`，返回标准输出字符串。
fn run_git(cwd: &Path, args: &[&str]) -> String {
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
        "git {:?} 失败：stdout={}, stderr={}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// 在 `dir` 中初始化一个位于 `main` 分支的临时 Git 测试仓库并写入初始文件。
fn init_temp_repo(dir: &Path, files: &[(&str, &[u8])]) -> String {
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
    run_git(dir, &["rev-parse", "HEAD"])
}

/// 测试用可脚本化模拟智能体，记录收到的 `prompt`、`steer`、`cancel` 与 `shutdown` 调用。
#[derive(Debug, Default)]
struct MockAgentState {
    prompts: Vec<String>,
    steers: Vec<(String, bool)>,
    cancelled: usize,
    shutdown_count: usize,
    turn_active: bool,
    events: VecDeque<PairAgentEvent>,
}

#[derive(Clone, Default)]
struct MockAgentHandle(Arc<Mutex<MockAgentState>>);

impl MockAgentHandle {
    fn push_event(&self, event: PairAgentEvent) {
        self.0.lock().unwrap().events.push_back(event);
    }

    fn set_turn_active(&self, active: bool) {
        self.0.lock().unwrap().turn_active = active;
    }

    fn prompts(&self) -> Vec<String> {
        self.0.lock().unwrap().prompts.clone()
    }

    fn steers(&self) -> Vec<(String, bool)> {
        self.0.lock().unwrap().steers.clone()
    }

    fn cancelled_count(&self) -> usize {
        self.0.lock().unwrap().cancelled
    }

    fn shutdown_count(&self) -> usize {
        self.0.lock().unwrap().shutdown_count
    }
}

struct MockPairAgent {
    state: MockAgentHandle,
}

impl MockPairAgent {
    fn new() -> (Self, MockAgentHandle) {
        let handle = MockAgentHandle::default();
        (
            Self {
                state: handle.clone(),
            },
            handle,
        )
    }
}

impl PairAgent for MockPairAgent {
    fn prompt(&mut self, text: &str) -> Result<(), PairError> {
        let mut guard = self.state.0.lock().unwrap();
        guard.prompts.push(text.to_owned());
        guard.turn_active = true;
        Ok(())
    }

    fn steer(&mut self, text: &str, interrupt: bool) -> Result<(), PairError> {
        let mut guard = self.state.0.lock().unwrap();
        guard.steers.push((text.to_owned(), interrupt));
        Ok(())
    }

    fn cancel(&mut self) -> Result<(), PairError> {
        let mut guard = self.state.0.lock().unwrap();
        guard.cancelled += 1;
        guard.turn_active = false;
        Ok(())
    }

    fn try_recv(&mut self) -> Option<PairAgentEvent> {
        self.state.0.lock().unwrap().events.pop_front()
    }

    fn is_turn_active(&self) -> bool {
        self.state.0.lock().unwrap().turn_active
    }

    fn shutdown(&mut self) {
        let mut guard = self.state.0.lock().unwrap();
        guard.shutdown_count += 1;
        guard.turn_active = false;
    }
}

#[test]
fn sandbox_creates_single_worktree_and_isolates_repo_and_ignored_dirs() {
    let tmp = TempDirGuard::new("sandbox");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");

    let base_oid = init_temp_repo(
        &repo,
        &[
            (".gitignore", b"*.log\nsecret_cache/\n"),
            (".cargo/config.toml", b"[build]\njobs = 4\n"),
            ("src/SearchBox.tsx", b"export function search() {}\n"),
        ],
    );

    // 在主仓库制造未提交改动和被忽略目录，验证沙盒不会污染或复制它们。
    fs::write(repo.join("dirty-local.txt"), b"keep me untouched").unwrap();
    fs::write(
        repo.join("src/SearchBox.tsx"),
        b"export function search() { /* local dirty edit */ }\n",
    )
    .unwrap();
    fs::create_dir_all(repo.join("target/debug")).unwrap();
    fs::write(repo.join("target/debug/out.bin"), b"binary").unwrap();
    fs::create_dir_all(repo.join("node_modules/pkg")).unwrap();
    fs::write(
        repo.join("node_modules/pkg/index.js"),
        b"module.exports = 1;",
    )
    .unwrap();
    fs::create_dir_all(repo.join(".venv/bin")).unwrap();
    fs::write(repo.join(".venv/bin/python"), b"py").unwrap();
    fs::write(repo.join("debug.log"), b"ignored log").unwrap();

    // 非法分支名与已存在分支名必须被拒绝。
    assert!(matches!(
        PairSandbox::create(&repo, None, "main", Some(&storage)),
        Err(PairError::BranchAlreadyExists(_))
    ));
    assert!(matches!(
        PairSandbox::create(&repo, None, "bad..branch", Some(&storage)),
        Err(PairError::InvalidBranchName(_))
    ));

    let sandbox =
        PairSandbox::create(&repo, None, "feature/sandbox-check", Some(&storage)).unwrap();
    assert_eq!(sandbox.base_oid(), base_oid);

    // 在 dev-worktree 中放入构建产物和被忽略目录，再二次验证初始副本规则。
    assert!(sandbox.dev_worktree().join(".git").exists());
    assert!(!sandbox.agent_a_dir().join(".git").exists());
    assert!(!sandbox.agent_b_dir().join(".git").exists());

    // 非忽略点文件（`.cargo/config.toml`）必须完整保留在两个纯副本中。
    assert_eq!(
        fs::read_to_string(sandbox.agent_a_dir().join(".cargo/config.toml")).unwrap(),
        "[build]\njobs = 4\n"
    );
    assert_eq!(
        fs::read_to_string(sandbox.agent_b_dir().join(".cargo/config.toml")).unwrap(),
        "[build]\njobs = 4\n"
    );

    // 排除目录与忽略文件绝不出现在纯副本中。
    for dir in [sandbox.agent_a_dir(), sandbox.agent_b_dir()] {
        assert!(!dir.join("target").exists());
        assert!(!dir.join("node_modules").exists());
        assert!(!dir.join(".venv").exists());
        assert!(!dir.join("debug.log").exists());
        assert!(!dir.join("dirty-local.txt").exists());
        // 副本来自基线提交 `base_oid`，不含主仓库工作区未提交修改。
        assert_eq!(
            fs::read_to_string(dir.join("src/SearchBox.tsx")).unwrap(),
            "export function search() {}\n"
        );
    }

    // 主仓库仍然停留在 `main` 分支，未提交文件原封不动。
    assert_eq!(run_git(&repo, &["branch", "--show-current"]), "main");
    assert_eq!(
        fs::read_to_string(repo.join("dirty-local.txt")).unwrap(),
        "keep me untouched"
    );
    assert!(
        fs::read_to_string(repo.join("src/SearchBox.tsx"))
            .unwrap()
            .contains("local dirty edit")
    );

    // 主仓库仅多出唯一一个 worktree（`dev-worktree/`）。
    let wt_list = run_git(&repo, &["worktree", "list", "--porcelain"]);
    let wt_count = wt_list
        .lines()
        .filter(|line| line.starts_with("worktree "))
        .count();
    assert_eq!(wt_count, 2, "只能创建 1 个附加工作树，实际：\n{wt_list}");

    let storage_dir = sandbox.storage_dir().to_path_buf();
    sandbox.cleanup().unwrap();
    assert!(!storage_dir.exists());

    let wt_after = run_git(&repo, &["worktree", "list", "--porcelain"]);
    let wt_after_count = wt_after
        .lines()
        .filter(|line| line.starts_with("worktree "))
        .count();
    assert_eq!(wt_after_count, 1);
}

#[test]
fn crdt_converges_under_arbitrary_out_of_order_permutations() {
    let mut base = CrdtDoc::from_text("ab", ReplicaSite::Dev);
    let ids = base.visible_ids();
    assert_eq!(ids.len(), 2);

    // 构造多站点并发插入（含同位置并发插入、链式插入与删除）。
    let id_a1 = OpId {
        clock: 10,
        site: ReplicaSite::AgentA,
    };
    let id_a2 = OpId {
        clock: 11,
        site: ReplicaSite::AgentA,
    };
    let id_b1 = OpId {
        clock: 10,
        site: ReplicaSite::AgentB,
    };
    let id_b2 = OpId {
        clock: 12,
        site: ReplicaSite::AgentB,
    };
    let id_d1 = OpId {
        clock: 10,
        site: ReplicaSite::Dev,
    };

    let ops = vec![
        CrdtOp::Insert {
            id: id_a1,
            origin_left: Some(ids[0]),
            ch: 'X',
        },
        CrdtOp::Insert {
            id: id_a2,
            origin_left: Some(id_a1),
            ch: 'Y',
        },
        CrdtOp::Insert {
            id: id_b1,
            origin_left: Some(ids[0]),
            ch: '1',
        },
        CrdtOp::Insert {
            id: id_b2,
            origin_left: Some(id_b1),
            ch: '2',
        },
        CrdtOp::Insert {
            id: id_d1,
            origin_left: None,
            ch: '>',
        },
        CrdtOp::Delete { target: ids[1] },
        CrdtOp::Delete { target: id_a2 },
    ];

    // 准备多种极端排列：正序、完全逆序（删除早于插入、子插入早于父插入）、奇偶交错、旋转、含重复投递。
    let mut reversed = ops.clone();
    reversed.reverse();

    let interleaved = vec![
        ops[6], ops[1], ops[3], ops[5], ops[2], ops[0], ops[4], ops[0], ops[6],
    ];
    let mut rotated = ops.clone();
    rotated.rotate_left(3);

    let shuffled = vec![ops[3], ops[5], ops[4], ops[1], ops[6], ops[2], ops[0]];

    let permutations = [ops.clone(), reversed, interleaved, rotated, shuffled];
    let mut expected: Option<String> = None;

    for perm in permutations {
        let mut doc = base.clone();
        doc.apply_batch(perm);
        assert_eq!(doc.pending_count(), 0, "所有依赖满足后不应残留挂起操作");
        let text = doc.to_text();
        if let Some(ref exp) = expected {
            assert_eq!(&text, exp, "不同操作排列必须收敛到完全一致的字符串");
        } else {
            expected = Some(text);
        }
    }

    // 验证合并结果包含预期并发文本且已移除墓碑字符。
    let final_text = expected.unwrap();
    assert!(final_text.starts_with(">a"));
    assert!(final_text.contains("12"));
    assert!(final_text.contains('X'));
    assert!(!final_text.contains('Y'));
    assert!(!final_text.contains('b'));

    // 确认 `base` 本地编辑 API 正常工作。
    let _ = base.local_insert_str(ReplicaSite::AgentA, 1, "++");
    assert_eq!(base.to_text(), "a++b");
    let _ = base.local_delete(0);
    assert_eq!(base.to_text(), "++b");
}

#[test]
fn crdt_merged_span_shifts_accurately_under_concurrent_top_insert() {
    let base_text = "line1\nline2\nline3\nline4\nline5\nline6\n";
    let mut doc = CrdtDoc::from_text(base_text, ReplicaSite::Dev);
    let base_ids = doc.visible_ids();
    let mut clock = doc.clock();

    // Dev 在文件最上方插入 3 行，同时 AgentA 修改原来的第 5 行（合并后应落到第 8 行）。
    let dev_new = "top1\ntop2\ntop3\nline1\nline2\nline3\nline4\nline5\nline6\n";
    let a_new = "line1\nline2\nline3\nline4\nline5_updated\nline6\n";

    let ops_dev = diff_to_ops(base_text, &base_ids, dev_new, ReplicaSite::Dev, &mut clock);
    let ops_a = diff_to_ops(base_text, &base_ids, a_new, ReplicaSite::AgentA, &mut clock);

    doc.apply_batch(ops_dev);
    doc.apply_batch(ops_a.iter().copied());

    let merged = doc.to_text();
    assert!(merged.contains("top1\ntop2\ntop3\n"));
    assert!(merged.contains("line5_updated\n"));

    let (caret, active_lines) = doc.merged_span_for_ops(&ops_a).unwrap();
    // 原第 5 行在上方插入 3 行后，合并坐标系中应精确落在第 8 行。
    assert_eq!(active_lines, (8, 8));
    assert_eq!(caret.0, 8);
    assert!(caret.1 > 6);
}

#[test]
fn concurrent_three_way_sync_searchbox_crlf_zero_echo() {
    let tmp = TempDirGuard::new("sync-crlf");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");

    let initial_searchbox = concat!(
        "export interface SearchBoxProps {\r\n",
        "  placeholder: string;\r\n",
        "}\r\n",
        "\r\n",
        "export function search(query: string): string[] {\r\n",
        "  return [query];\r\n",
        "}\r\n",
        "\r\n",
        "export function render(items: string[]): string {\r\n",
        "  return items.join(\",\");\r\n",
        "}\r\n",
    );

    init_temp_repo(
        &repo,
        &[("src/SearchBox.tsx", initial_searchbox.as_bytes())],
    );
    let sandbox = PairSandbox::create(&repo, None, "feature/crdt-sync", Some(&storage)).unwrap();
    let mut engine = SyncEngine::new(&sandbox).unwrap();

    // 三方同时在各自目录修改互不重叠的区域：
    // 1. Dev 修改 `SearchBoxProps`（新增 `debounceMs` 字段）；
    // 2. AgentA 修改 `search()`（加入版本追踪）；
    // 3. AgentB 修改 `render()`（加入高亮渲染）。
    let dev_edit = initial_searchbox.replace(
        "  placeholder: string;\r\n",
        "  placeholder: string;\r\n  debounceMs?: number;\r\n",
    );
    let agent_a_edit = initial_searchbox.replace(
        "  return [query];\r\n",
        "  const version = nextVersion();\r\n  return [query, String(version)];\r\n",
    );
    let agent_b_edit = initial_searchbox.replace(
        "  return items.join(\",\");\r\n",
        "  return items.map((item) => `<mark>${item}</mark>`).join(\",\");\r\n",
    );

    fs::write(sandbox.dev_worktree().join("src/SearchBox.tsx"), &dev_edit).unwrap();
    fs::write(
        sandbox.agent_a_dir().join("src/SearchBox.tsx"),
        &agent_a_edit,
    )
    .unwrap();
    fs::write(
        sandbox.agent_b_dir().join("src/SearchBox.tsx"),
        &agent_b_edit,
    )
    .unwrap();

    let rel = Path::new("src/SearchBox.tsx");
    let outcome = engine.sync_file_from(ReplicaSite::AgentA, rel).unwrap();
    let edit_spans = match outcome {
        SyncOutcome::Synced { edit_spans, .. } => edit_spans,
        other => panic!("期望三方并发无冲突合并，实际：{other:?}"),
    };
    assert_eq!(
        edit_spans.len(),
        3,
        "应返回 Dev、AgentA、AgentB 各自的合并坐标系跨度"
    );

    // 三个目录必须立即收敛为完全一致的字节序列，且同时包含三方改动并保留 CRLF。
    let raw_dev = fs::read(sandbox.dev_worktree().join(rel)).unwrap();
    let raw_a = fs::read(sandbox.agent_a_dir().join(rel)).unwrap();
    let raw_b = fs::read(sandbox.agent_b_dir().join(rel)).unwrap();
    assert_eq!(raw_dev, raw_a);
    assert_eq!(raw_a, raw_b);

    let merged = String::from_utf8(raw_dev).unwrap();
    assert!(merged.contains("debounceMs?: number;\r\n"));
    assert!(merged.contains("const version = nextVersion();\r\n"));
    assert!(merged.contains("<mark>${item}</mark>"));
    // 严格保留 Windows CRLF：没有任何裸 `\n`。
    assert!(
        !merged.replace("\r\n", "").contains('\n'),
        "合并写回后必须严格保留 CRLF 换行风格"
    );

    // 验证零回声循环：写回触发的回调事件必须被静默抑制，不产生额外写盘。
    let writes_before = engine.metrics().writeback_count;
    for site in ReplicaSite::all() {
        let echo_outcome = engine.sync_file_from(site, rel).unwrap();
        assert!(
            matches!(
                echo_outcome,
                SyncOutcome::EchoSuppressed | SyncOutcome::NoChange
            ),
            "自身写回绝不能触发二次同步：{echo_outcome:?}"
        );
    }
    assert_eq!(engine.metrics().writeback_count, writes_before);
    assert!(engine.metrics().echo_suppressed_count >= 1);
    assert!(engine.flush_and_check_converged().unwrap());

    sandbox.cleanup().unwrap();
}

#[test]
fn sync_engine_handles_new_file_deletion_binary_skip_and_live_watcher() {
    let tmp = TempDirGuard::new("sync-ops");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");

    init_temp_repo(&repo, &[("src/index.ts", b"export const v = 1;\n")]);
    let sandbox = PairSandbox::create(&repo, None, "feature/sync-ops", Some(&storage)).unwrap();
    let mut engine = SyncEngine::new(&sandbox).unwrap();

    // 1. 新建文件同步。
    let new_rel = Path::new("src/utils.ts");
    fs::write(
        sandbox.agent_a_dir().join(new_rel),
        "export const ok = true;\n",
    )
    .unwrap();
    assert!(matches!(
        engine.sync_file_from(ReplicaSite::AgentA, new_rel).unwrap(),
        SyncOutcome::Synced { .. }
    ));
    assert_eq!(
        fs::read_to_string(sandbox.dev_worktree().join(new_rel)).unwrap(),
        "export const ok = true;\n"
    );
    assert_eq!(
        fs::read_to_string(sandbox.agent_b_dir().join(new_rel)).unwrap(),
        "export const ok = true;\n"
    );

    // 2. 二进制文件自动跳过。
    let bin_rel = Path::new("assets/logo.bin");
    fs::create_dir_all(sandbox.agent_a_dir().join("assets")).unwrap();
    fs::write(sandbox.agent_a_dir().join(bin_rel), [0u8, 159, 146, 150]).unwrap();
    assert_eq!(
        engine.sync_file_from(ReplicaSite::AgentA, bin_rel).unwrap(),
        SyncOutcome::Skipped
    );

    // 3. 文件删除传播及回声抑制。
    fs::remove_file(sandbox.agent_b_dir().join(new_rel)).unwrap();
    assert!(matches!(
        engine.sync_file_from(ReplicaSite::AgentB, new_rel).unwrap(),
        SyncOutcome::Deleted { .. }
    ));
    assert!(!sandbox.dev_worktree().join(new_rel).exists());
    assert!(!sandbox.agent_a_dir().join(new_rel).exists());
    assert_eq!(
        engine.sync_file_from(ReplicaSite::Dev, new_rel).unwrap(),
        SyncOutcome::EchoSuppressed
    );

    // 4. `notify` 实时文件监视器自动捕捉改动并收敛。
    engine.start_watcher().unwrap();
    fs::write(
        sandbox.agent_a_dir().join("src/index.ts"),
        "export const v = 42;\n",
    )
    .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut synced_via_watcher = false;
    while Instant::now() < deadline {
        let events = engine.poll_watcher().unwrap();
        if events
            .iter()
            .any(|(_, outcome)| matches!(outcome, SyncOutcome::Synced { .. }))
        {
            synced_via_watcher = true;
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }
    assert!(synced_via_watcher, "实时文件监视器应自动触发三向同步");
    assert_eq!(
        fs::read_to_string(sandbox.dev_worktree().join("src/index.ts")).unwrap(),
        "export const v = 42;\n"
    );
    assert_eq!(
        fs::read_to_string(sandbox.agent_b_dir().join("src/index.ts")).unwrap(),
        "export const v = 42;\n"
    );
    assert!(engine.flush_and_check_converged().unwrap());

    // Windows 清理沙盒前停止监视器释放目录句柄。
    engine.stop_watcher();
    sandbox.cleanup().unwrap();
}

#[test]
fn concurrent_overlapping_same_line_and_whole_file_edits_converge_via_crdt() {
    let tmp = TempDirGuard::new("crdt-overlap-whole");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");

    let base_line = "const greeting = \"hello world\";\n";
    let base_calc = "export function calc(x: number) {\n  return x + 1;\n}\n";
    init_temp_repo(
        &repo,
        &[
            ("src/line.ts", base_line.as_bytes()),
            ("src/calc.ts", base_calc.as_bytes()),
        ],
    );

    // 1. 同一行并发编辑 + 整文件并发覆写：全部通过 RGA CRDT 自动收敛，零冲突且零回声循环。
    let sandbox = PairSandbox::create(&repo, None, "feature/crdt-overlap", Some(&storage)).unwrap();
    let mut engine = SyncEngine::new(&sandbox).unwrap();

    // 同一行并发编辑：AgentA 改前缀，AgentB 改后缀。
    fs::write(
        sandbox.agent_a_dir().join("src/line.ts"),
        "export const greeting = \"hello world\";\n",
    )
    .unwrap();
    fs::write(
        sandbox.agent_b_dir().join("src/line.ts"),
        "const greeting = \"hello CRDT!\";\n",
    )
    .unwrap();

    let rel_line = Path::new("src/line.ts");
    let outcome_line = engine
        .sync_file_from(ReplicaSite::AgentA, rel_line)
        .unwrap();
    let spans_line = match outcome_line {
        SyncOutcome::Synced { edit_spans, .. } => edit_spans,
        other => panic!("同行并发修改应自动 CRDT 收敛，实际：{other:?}"),
    };
    assert_eq!(spans_line.len(), 2);

    let line_dev = fs::read(sandbox.dev_worktree().join(rel_line)).unwrap();
    let line_a = fs::read(sandbox.agent_a_dir().join(rel_line)).unwrap();
    let line_b = fs::read(sandbox.agent_b_dir().join(rel_line)).unwrap();
    assert_eq!(line_dev, line_a);
    assert_eq!(line_a, line_b);
    let merged_line = String::from_utf8(line_dev).unwrap();
    assert!(merged_line.contains("export "));
    assert!(merged_line.contains("CRDT!"));

    // 整文件并发覆写：AgentA 与 AgentB 彻底重写 `src/calc.ts`。
    let side_a = "export class CalculatorA {\n  run(n: number) { return n * 2; }\n}\n";
    let side_b = "export const calcB = (value: number) => value - 10;\n// complete rewrite\n";
    fs::write(sandbox.agent_a_dir().join("src/calc.ts"), side_a).unwrap();
    fs::write(sandbox.agent_b_dir().join("src/calc.ts"), side_b).unwrap();

    let rel_calc = Path::new("src/calc.ts");
    let outcome_calc = engine
        .sync_file_from(ReplicaSite::AgentA, rel_calc)
        .unwrap();
    let spans_calc = match outcome_calc {
        SyncOutcome::Synced { edit_spans, .. } => edit_spans,
        other => panic!("整文件并发覆写应自动 CRDT 收敛，实际：{other:?}"),
    };
    assert_eq!(spans_calc.len(), 2);

    let calc_dev = fs::read(sandbox.dev_worktree().join(rel_calc)).unwrap();
    let calc_a = fs::read(sandbox.agent_a_dir().join(rel_calc)).unwrap();
    let calc_b = fs::read(sandbox.agent_b_dir().join(rel_calc)).unwrap();
    assert_eq!(calc_dev, calc_a);
    assert_eq!(calc_a, calc_b);
    assert!(!calc_dev.is_empty());

    // 回声检查：再次触发所有站点同步不得产生额外磁盘写回。
    let writes_before = engine.metrics().writeback_count;
    for site in ReplicaSite::all() {
        for rel in [rel_line, rel_calc] {
            let echo = engine.sync_file_from(site, rel).unwrap();
            assert!(
                matches!(echo, SyncOutcome::EchoSuppressed | SyncOutcome::NoChange),
                "写回回声应被静默抑制，实际：{echo:?}"
            );
        }
    }
    assert_eq!(engine.metrics().writeback_count, writes_before);
    assert!(engine.flush_and_check_converged().unwrap());

    // 2. 确定性验证：在独立镜像沙盒中从 `AgentB` 先触发同步，必须收敛到逐字节完全一致的结果。
    let sandbox2 =
        PairSandbox::create(&repo, None, "feature/crdt-overlap-mirror", Some(&storage)).unwrap();
    let mut engine2 = SyncEngine::new(&sandbox2).unwrap();
    fs::write(sandbox2.agent_a_dir().join(rel_calc), side_a).unwrap();
    fs::write(sandbox2.agent_b_dir().join(rel_calc), side_b).unwrap();
    assert!(matches!(
        engine2
            .sync_file_from(ReplicaSite::AgentB, rel_calc)
            .unwrap(),
        SyncOutcome::Synced { .. }
    ));
    let mirror_dev = fs::read(sandbox2.dev_worktree().join(rel_calc)).unwrap();
    assert_eq!(
        mirror_dev, calc_dev,
        "不同触发顺序必须收敛到完全一致的字节序列"
    );
    assert!(engine2.flush_and_check_converged().unwrap());

    sandbox.cleanup().unwrap();
    sandbox2.cleanup().unwrap();
}

#[test]
fn concurrent_brand_new_file_creation_converges_deterministically_across_replicas() {
    let tmp = TempDirGuard::new("crdt-new-file");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(&repo, &[("src/index.ts", b"export const ok = true;\n")]);

    let rel = Path::new("src/concurrent_new.ts");
    let content_a = "export function fromA(): number { return 1; }\n";
    let content_b = "export function fromB(): number { return 2; }\n";

    // 沙盒 1：从 AgentA 触发同步。
    let sandbox1 = PairSandbox::create(&repo, None, "feature/new-file-1", Some(&storage)).unwrap();
    let mut engine1 = SyncEngine::new(&sandbox1).unwrap();
    fs::write(sandbox1.agent_a_dir().join(rel), content_a).unwrap();
    fs::write(sandbox1.agent_b_dir().join(rel), content_b).unwrap();

    let outcome1 = engine1.sync_file_from(ReplicaSite::AgentA, rel).unwrap();
    let spans1 = match outcome1 {
        SyncOutcome::Synced { edit_spans, .. } => edit_spans,
        other => panic!("并发新建文件应通过 CRDT 自动合并收敛，实际：{other:?}"),
    };
    assert_eq!(spans1.len(), 2);

    let bytes_dev1 = fs::read(sandbox1.dev_worktree().join(rel)).unwrap();
    let bytes_a1 = fs::read(sandbox1.agent_a_dir().join(rel)).unwrap();
    let bytes_b1 = fs::read(sandbox1.agent_b_dir().join(rel)).unwrap();
    assert_eq!(bytes_dev1, bytes_a1);
    assert_eq!(bytes_a1, bytes_b1);
    let merged = String::from_utf8(bytes_dev1.clone()).unwrap();
    assert!(merged.contains("fromA"));
    assert!(merged.contains("fromB"));

    // 零回声循环校验。
    let writes_before = engine1.metrics().writeback_count;
    for site in ReplicaSite::all() {
        assert!(matches!(
            engine1.sync_file_from(site, rel).unwrap(),
            SyncOutcome::EchoSuppressed | SyncOutcome::NoChange
        ));
    }
    assert_eq!(engine1.metrics().writeback_count, writes_before);
    assert!(engine1.flush_and_check_converged().unwrap());

    // 沙盒 2：从 AgentB 触发同步，验证确定性收敛结果逐字节一致。
    let sandbox2 = PairSandbox::create(&repo, None, "feature/new-file-2", Some(&storage)).unwrap();
    let mut engine2 = SyncEngine::new(&sandbox2).unwrap();
    fs::write(sandbox2.agent_a_dir().join(rel), content_a).unwrap();
    fs::write(sandbox2.agent_b_dir().join(rel), content_b).unwrap();
    assert!(matches!(
        engine2.sync_file_from(ReplicaSite::AgentB, rel).unwrap(),
        SyncOutcome::Synced { .. }
    ));
    assert_eq!(
        fs::read(sandbox2.dev_worktree().join(rel)).unwrap(),
        bytes_dev1
    );
    assert!(engine2.flush_and_check_converged().unwrap());

    sandbox1.cleanup().unwrap();
    sandbox2.cleanup().unwrap();
}

#[test]
fn concurrent_modify_vs_delete_converges_via_modify_wins() {
    let tmp = TempDirGuard::new("crdt-modify-wins");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(&repo, &[("src/keep.ts", b"export const value = 1;\n")]);

    let sandbox = PairSandbox::create(&repo, None, "feature/modify-wins", Some(&storage)).unwrap();
    let mut engine = SyncEngine::new(&sandbox).unwrap();

    let rel = Path::new("src/keep.ts");
    let updated = "export const value = 99;\n";
    // AgentA 修改文件，同时 AgentB 删除同一文件 -> Modify-Wins 自动保留修改并重建 AgentB 副本。
    fs::write(sandbox.agent_a_dir().join(rel), updated).unwrap();
    fs::remove_file(sandbox.agent_b_dir().join(rel)).unwrap();

    let outcome = engine.sync_file_from(ReplicaSite::AgentB, rel).unwrap();
    match outcome {
        SyncOutcome::Synced {
            written_sites,
            edit_spans,
        } => {
            assert!(written_sites.contains(&ReplicaSite::Dev));
            assert!(written_sites.contains(&ReplicaSite::AgentB));
            assert_eq!(edit_spans.len(), 1);
            assert_eq!(edit_spans[0].site, ReplicaSite::AgentA);
        }
        other => panic!("并发修改与删除应按 Modify-Wins 收敛为 Synced，实际：{other:?}"),
    }

    for site in ReplicaSite::all() {
        assert_eq!(
            fs::read_to_string(sandbox.replica_dir(site).join(rel)).unwrap(),
            updated
        );
    }

    // 写回重建的副本触发回声时必须被静默抑制。
    let writes_before = engine.metrics().writeback_count;
    for site in ReplicaSite::all() {
        assert!(matches!(
            engine.sync_file_from(site, rel).unwrap(),
            SyncOutcome::EchoSuppressed | SyncOutcome::NoChange
        ));
    }
    assert_eq!(engine.metrics().writeback_count, writes_before);
    assert!(engine.flush_and_check_converged().unwrap());

    // 当无人并发修改时，纯删除仍正常传播到全部副本。
    fs::remove_file(sandbox.agent_b_dir().join(rel)).unwrap();
    assert!(matches!(
        engine.sync_file_from(ReplicaSite::AgentB, rel).unwrap(),
        SyncOutcome::Deleted { .. }
    ));
    for site in ReplicaSite::all() {
        assert!(!sandbox.replica_dir(site).join(rel).exists());
    }
    assert!(engine.flush_and_check_converged().unwrap());

    sandbox.cleanup().unwrap();
}

#[test]
fn anti_ping_pong_and_peer_interaction_protocol() {
    // 1. 引导提示词包含平等协作、实时 CRDT 与结构化标记，且不含任何 Reviewer 相关概念。
    let framing = build_initial_framing_prompt(
        PairPeer::AgentA,
        "Agent A",
        "Agent B",
        "修复 SearchBox 异步高亮竞态",
        Path::new("/tmp/agent-a"),
    );
    assert!(framing.contains("[方案]"));
    assert!(framing.contains("[PROPOSAL]"));
    assert!(framing.contains("[反例]"));
    assert!(framing.contains("[COUNTEREXAMPLE]"));
    assert!(framing.contains("[约定]"));
    assert!(framing.contains("[CONTRACT]"));
    assert!(framing.contains("@peer"));
    assert!(!framing.to_ascii_lowercase().contains("reviewer"));

    // 2. 结构化意图提取支持中英文前缀、`@peer` 与内联 `file:line` 跳转位置。
    let extracted = extract_peer_intents(
        "[方案] 采用单调递增版本号\n[COUNTEREXAMPLE] src/SearchBox.tsx:18 过期回调会覆盖高亮\n@peer 请确认 renderResults 签名\n普通思考行不应触发转发",
        "Agent B",
    );
    assert_eq!(extracted.len(), 3);
    assert_eq!(extracted[0].kind, PeerIntentKind::Proposal);
    assert_eq!(extracted[1].kind, PeerIntentKind::Counterexample);
    assert_eq!(
        extracted[1].jump_target,
        Some(JumpLocation {
            rel_path: PathBuf::from("src/SearchBox.tsx"),
            line: 18,
        })
    );
    assert_eq!(extracted[2].kind, PeerIntentKind::DirectMention);

    // 3. 验证防乒乓保护：空客套过滤、重复去重、回声拦截、无编辑连续转发上限以及代码编辑重置预算。
    let tmp = TempDirGuard::new("anti-pingpong");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(&repo, &[("src/app.ts", b"export const a = 1;\n")]);

    let sandbox =
        PairSandbox::create(&repo, None, "feature/anti-pingpong", Some(&storage)).unwrap();
    let (agent_a, handle_a) = MockPairAgent::new();
    let (agent_b, handle_b) = MockPairAgent::new();

    let mut cfg = PairSessionConfig::new("测试防乒乓保护");
    cfg.relay_policy = RelayPolicy {
        max_consecutive_relays_without_edit: 2,
        max_relays_per_turn: 3,
        deduplicate_intents: true,
        suppress_empty_acks: true,
    };

    let mut session =
        PairSession::start(sandbox, Box::new(agent_a), Box::new(agent_b), cfg).unwrap();

    // 空客套发言被抑制，不打扰对端。
    handle_a.push_event(PairAgentEvent::MessageChunk(
        "@peer 收到！\n@peer OK\n".into(),
    ));
    let r1 = session.poll().unwrap();
    assert_eq!(r1.steers_relayed, 0);
    assert_eq!(r1.suppressed_relays, 2);
    assert!(handle_b.steers().is_empty());

    // 两条有实质内容的往复转发消耗完 2 次无编辑预算；第 3 条无编辑往复与重复提案均被抑制。
    handle_a.push_event(PairAgentEvent::MessageChunk(
        "[方案] 第一版状态结构\n".into(),
    ));
    handle_a.push_event(PairAgentEvent::MessageChunk(
        "[方案] 第一版状态结构\n".into(),
    )); // 重复
    let r2 = session.poll().unwrap();
    assert_eq!(r2.steers_relayed, 1);
    assert_eq!(r2.suppressed_relays, 1);

    // B 原样复述 A 的同一提案 -> 被回声去重拦截。
    handle_b.push_event(PairAgentEvent::MessageChunk(
        "[方案] 第一版状态结构\n".into(),
    ));
    let r3 = session.poll().unwrap();
    assert_eq!(r3.steers_relayed, 0);
    assert_eq!(r3.suppressed_relays, 1);

    // B 发出一条新反例（第 2 次无编辑转发成功）；随后 A 再发新提案（第 3 次）命中无编辑防乒乓上限被抑制。
    handle_b.push_event(PairAgentEvent::MessageChunk(
        "[反例] 并发取消时状态会泄漏\n".into(),
    ));
    let r4 = session.poll().unwrap();
    assert_eq!(r4.steers_relayed, 1);

    handle_a.push_event(PairAgentEvent::MessageChunk("[方案] 补充清理回调\n".into()));
    let r5 = session.poll().unwrap();
    assert_eq!(r5.steers_relayed, 0);
    assert_eq!(r5.suppressed_relays, 1);

    // 一旦发生实质代码编辑，无编辑防乒乓预算立即重置，后续新契约可以继续正常转发。
    fs::write(
        session.sandbox().agent_a_dir().join("src/app.ts"),
        "export const a = 2;\n",
    )
    .unwrap();
    handle_a.push_event(PairAgentEvent::FileWritten(PathBuf::from("src/app.ts")));
    handle_a.push_event(PairAgentEvent::MessageChunk(
        "[约定] export const a: number\n".into(),
    ));
    let r6 = session.poll().unwrap();
    assert_eq!(r6.files_synced, 1);
    assert_eq!(r6.steers_relayed, 1);
    assert!(session.suppressed_relay_count() >= 5);

    session.cancel().unwrap();
}

#[test]
fn e2e_searchbox_async_highlight_race_pair_session_and_local_branch_delivery() {
    let tmp = TempDirGuard::new("e2e-searchbox");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");

    let initial_searchbox = concat!(
        "export interface SearchResult {\n",
        "  text: string;\n",
        "  highlighted?: string;\n",
        "}\n",
        "\n",
        "let latestQuery = \"\";\n",
        "\n",
        "export async function search(query: string, fetchItems: (q: string) => Promise<string[]>) {\n",
        "  latestQuery = query;\n",
        "  const items = await fetchItems(query);\n",
        "  return renderResults(items, query);\n",
        "}\n",
        "\n",
        "export async function renderResults(items: string[], query: string): Promise<SearchResult[]> {\n",
        "  return items.map((text) => ({\n",
        "    text,\n",
        "    highlighted: text.replace(query, `[${query}]`),\n",
        "  }));\n",
        "}\n",
    );

    let base_oid = init_temp_repo(
        &repo,
        &[("src/SearchBox.tsx", initial_searchbox.as_bytes())],
    );
    // 在主仓库放置未提交草稿文件，验证整个结对与交付过程完全不碰主仓库工作区。
    fs::write(repo.join("local-scratch.txt"), "user uncommitted note").unwrap();

    let sandbox = PairSandbox::create(&repo, None, "feature/search-box", Some(&storage)).unwrap();
    let storage_dir = sandbox.storage_dir().to_path_buf();

    let (agent_a, handle_a) = MockPairAgent::new();
    let (agent_b, handle_b) = MockPairAgent::new();

    let mut config =
        PairSessionConfig::new("解决 SearchBox 快速输入 `a` 后输入 `ab` 时的异步高亮竞态");
    config.agent_a_label = "Agent A".to_owned();
    config.agent_b_label = "Agent B".to_owned();

    let mut session =
        PairSession::start(sandbox, Box::new(agent_a), Box::new(agent_b), config).unwrap();
    assert_eq!(session.state(), PairSessionState::Active);
    assert_eq!(handle_a.prompts().len(), 1);
    assert_eq!(handle_b.prompts().len(), 1);

    // 1. 用户框选 `SearchBox.tsx` 第 8-18 行下发补充指令。
    session
        .send_selection_supplement(
            SelectionContext {
                rel_path: PathBuf::from("src/SearchBox.tsx"),
                start_line: 8,
                end_line: 18,
                selected_text: "export async function search(...)".to_owned(),
            },
            "重点排查 `a` 与 `ab` 并发返回时的高亮覆盖问题",
            TargetPeer::Both,
        )
        .unwrap();
    // 双方回合均活跃，因此通过非打断式 Steering 注入，复用同一会话。
    assert_eq!(handle_a.steers().len(), 1);
    assert_eq!(handle_b.steers().len(), 1);
    assert!(!handle_a.steers()[0].1);

    // 2. Agent A 先读文件（触发 Reading 在场状态），再提出版本校验方案 -> 自动 Steering 转发给 B。
    handle_a.push_event(PairAgentEvent::ToolActivity {
        id: "read-1".into(),
        title: "Read src/SearchBox.tsx".into(),
        finished: true,
        file_locations: vec![(PathBuf::from("src/SearchBox.tsx"), Some(8))],
    });
    session.poll().unwrap();
    let pres_a = session.peer_presence(PairPeer::AgentA);
    assert_eq!(pres_a.activity_kind, PeerActivityKind::Reading);
    assert_eq!(pres_a.active_file, Some(PathBuf::from("src/SearchBox.tsx")));
    assert_eq!(pres_a.active_lines, Some((8, 8)));

    handle_a.push_event(PairAgentEvent::ThoughtChunk(
        "[方案] 在 search() 中维护自增 requestVersion，只接受与当前版本一致的查询结果\n".into(),
    ));
    let p1 = session.poll().unwrap();
    assert_eq!(p1.steers_relayed, 1);
    assert!(
        handle_b
            .steers()
            .last()
            .unwrap()
            .0
            .contains("requestVersion")
    );

    // 3. Agent B 提出异步高亮方案 -> 自动 Steering 转发给 A。
    handle_b.push_event(PairAgentEvent::ThoughtChunk(
        "[方案] 在 renderResults() 中通过 highlightMatchesAsync 异步计算关键词高亮\n".into(),
    ));
    let p2 = session.poll().unwrap();
    assert_eq!(p2.steers_relayed, 1);
    assert!(
        handle_a
            .steers()
            .last()
            .unwrap()
            .0
            .contains("highlightMatchesAsync")
    );

    // 4. Agent A 敏锐捕获 `a` vs `ab` 异步高亮竞态，提出 `[反例]` 并附带行号 -> 转发给 B。
    handle_a.push_event(PairAgentEvent::MessageChunk(
        "[反例] src/SearchBox.tsx:16 当输入 a 后紧接输入 ab，若 a 的异步高亮晚于 ab 返回，仍会覆盖最新高亮\n"
            .into(),
    ));
    let p3 = session.poll().unwrap();
    assert_eq!(p3.steers_relayed, 1);
    assert!(
        handle_b
            .steers()
            .last()
            .unwrap()
            .0
            .contains("src/SearchBox.tsx:16")
    );

    // 5. Agent B 修订渲染签名并敲定 `[约定]` -> 转发给 A。
    handle_b.push_event(PairAgentEvent::MessageChunk(
        "[约定] renderResults(items, query, version, highlightSeq) 必须同时校验 version 与 highlightSeq\n"
            .into(),
    ));
    let p4 = session.poll().unwrap();
    assert_eq!(p4.steers_relayed, 1);
    assert!(handle_a.steers().last().unwrap().0.contains("highlightSeq"));

    // 验证双轨状态同时呈现两位伙伴的并行思考主导活动。
    assert_eq!(session.dual_track().active_thinkers().len(), 2);

    // 6. 两位伙伴在各自副本并发修改 `src/SearchBox.tsx` 的不同函数区段；
    //    常规代码编辑经 CRDT 静默同步，绝不再触发多余 Steering 消息！
    let steers_a_before_edit = handle_a.steers().len();
    let steers_b_before_edit = handle_b.steers().len();

    let agent_a_code = initial_searchbox.replace(
        "let latestQuery = \"\";\n\nexport async function search(query: string, fetchItems: (q: string) => Promise<string[]>) {\n  latestQuery = query;\n  const items = await fetchItems(query);\n  return renderResults(items, query);\n}",
        "let latestVersion = 0;\n\nexport async function search(query: string, fetchItems: (q: string) => Promise<string[]>) {\n  const requestVersion = ++latestVersion;\n  const items = await fetchItems(query);\n  if (requestVersion !== latestVersion) return [];\n  return renderResults(items, query, requestVersion, requestVersion);\n}",
    );
    let agent_b_code = initial_searchbox.replace(
        "export async function renderResults(items: string[], query: string): Promise<SearchResult[]> {\n  return items.map((text) => ({\n    text,\n    highlighted: text.replace(query, `[${query}]`),\n  }));\n}",
        "let latestHighlightSeq = 0;\n\nexport async function renderResults(\n  items: string[],\n  query: string,\n  version: number,\n  highlightSeq: number,\n): Promise<SearchResult[]> {\n  latestHighlightSeq = Math.max(latestHighlightSeq, highlightSeq);\n  const highlighted = await Promise.all(items.map(async (text) => ({ text, highlighted: text.replace(query, `[${query}]`) })));\n  if (highlightSeq !== latestHighlightSeq || version < 1) return [];\n  return highlighted;\n}",
    );

    fs::write(
        session.sandbox().agent_a_dir().join("src/SearchBox.tsx"),
        &agent_a_code,
    )
    .unwrap();
    fs::write(
        session.sandbox().agent_b_dir().join("src/SearchBox.tsx"),
        &agent_b_code,
    )
    .unwrap();

    handle_a.push_event(PairAgentEvent::FileWritten(PathBuf::from(
        "src/SearchBox.tsx",
    )));
    handle_b.push_event(PairAgentEvent::FileWritten(PathBuf::from(
        "src/SearchBox.tsx",
    )));

    let p5 = session.poll().unwrap();
    assert!(p5.files_synced >= 1);
    // 常规代码编辑静默同步，不发多余 Steering。
    assert_eq!(handle_a.steers().len(), steers_a_before_edit);
    assert_eq!(handle_b.steers().len(), steers_b_before_edit);

    // 验证合并坐标系下的实时 `PeerPresence`：两位伙伴都在 Editing，且坐标精确落在合并后的不同行段。
    let [pa, pb] = session.all_peer_presences();
    assert_eq!(pa.activity_kind, PeerActivityKind::Editing);
    assert_eq!(pb.activity_kind, PeerActivityKind::Editing);
    assert_eq!(pa.active_file, Some(PathBuf::from("src/SearchBox.tsx")));
    assert_eq!(pb.active_file, Some(PathBuf::from("src/SearchBox.tsx")));
    assert!(pa.caret.is_some());
    assert!(pb.caret.is_some());
    let lines_a = pa.active_lines.unwrap();
    let lines_b = pb.active_lines.unwrap();
    assert!(
        lines_a.1 < lines_b.0,
        "Agent A 的 search() 编辑行范围 {lines_a:?} 应位于 Agent B 的 renderResults() 编辑行范围 {lines_b:?} 上方"
    );

    // 验证时间线条目携带可直跳 `dev-worktree/` 的 `JumpLocation`。
    let jump_entry = session
        .timeline()
        .iter()
        .find(|e| {
            matches!(
                e.kind,
                TimelineEventKind::PeerSteerRelayed {
                    intent: PeerIntentKind::Counterexample,
                    ..
                }
            )
        })
        .expect("时间线应包含反例 Steering 转发记录");
    let jump = jump_entry.jump_target.as_ref().unwrap();
    assert_eq!(
        session.resolve_jump_path(jump),
        session.sandbox().dev_worktree().join("src/SearchBox.tsx")
    );

    // 验证三目录均已实时收敛且同时包含 `requestVersion` 与 `latestHighlightSeq`。
    for site in ReplicaSite::all() {
        let content = fs::read_to_string(
            session
                .sandbox()
                .replica_dir(site)
                .join("src/SearchBox.tsx"),
        )
        .unwrap();
        assert!(content.contains("requestVersion"));
        assert!(content.contains("latestHighlightSeq"));
    }

    // 7. 结束结对并执行验证命令（在 `dev-worktree/` 中校验两个关键符号均已落地）。
    let verify_cmd = if cfg!(windows) {
        r#"findstr /C:"requestVersion" src\SearchBox.tsx >nul && findstr /C:"latestHighlightSeq" src\SearchBox.tsx >nul"#
    } else {
        r#"grep -q "requestVersion" src/SearchBox.tsx && grep -q "latestHighlightSeq" src/SearchBox.tsx"#
    };

    let preview = session.request_finish(Some(verify_cmd)).unwrap();
    assert_eq!(session.state(), PairSessionState::ReadyForDelivery);
    assert!(handle_a.cancelled_count() >= 1);
    assert!(handle_b.cancelled_count() >= 1);
    assert!(preview.test_result.as_ref().unwrap().passed);
    assert_eq!(preview.changed_files.len(), 1);
    assert_eq!(preview.changed_files[0].kind, ChangedFileKind::Modified);
    assert!(preview.unified_diff.contains("requestVersion"));
    assert!(preview.unified_diff.contains("latestHighlightSeq"));

    // 8. 演示 `resume_development` 返回继续补充开发，随后再次收尾验证并交付单提交本地分支。
    session
        .resume_development(Some("在 SearchBox.tsx 顶部补充一行竞态防护说明注释"))
        .unwrap();
    assert_eq!(session.state(), PairSessionState::Active);
    handle_a.set_turn_active(false);
    handle_b.set_turn_active(false);

    let current_a =
        fs::read_to_string(session.sandbox().agent_a_dir().join("src/SearchBox.tsx")).unwrap();
    fs::write(
        session.sandbox().agent_a_dir().join("src/SearchBox.tsx"),
        format!("// Guarded against a vs ab async highlight race\n{current_a}"),
    )
    .unwrap();
    handle_a.push_event(PairAgentEvent::FileWritten(PathBuf::from(
        "src/SearchBox.tsx",
    )));
    handle_a.push_event(PairAgentEvent::TurnFinished {
        stop_reason: "end_turn".into(),
    });
    session.poll().unwrap();
    assert_eq!(
        session.peer_presence(PairPeer::AgentA).activity_kind,
        PeerActivityKind::Idle
    );

    let preview2 = session.request_finish(Some(verify_cmd)).unwrap();
    assert!(preview2.test_result.as_ref().unwrap().passed);
    assert!(
        preview2
            .unified_diff
            .contains("Guarded against a vs ab async highlight race")
    );

    let delivered = session
        .deliver_branch("feat: fix SearchBox async highlight race")
        .unwrap();
    assert_eq!(delivered.target_branch, "feature/search-box");
    assert_eq!(delivered.base_oid, base_oid);

    // 验证主仓库新分支存在且恰好比 `base_oid` 多 1 个提交。
    assert_eq!(
        run_git(&repo, &["rev-parse", "feature/search-box^"]),
        base_oid
    );
    assert_eq!(
        run_git(&repo, &["rev-parse", "feature/search-box"]),
        delivered.commit_oid
    );
    let committed_file = run_git(&repo, &["show", "feature/search-box:src/SearchBox.tsx"]);
    assert!(committed_file.contains("Guarded against a vs ab async highlight race"));
    assert!(committed_file.contains("requestVersion"));
    assert!(committed_file.contains("latestHighlightSeq"));

    // 主仓库依然停留在 `main`，未提交的 `local-scratch.txt` 毫发无损，且沙盒已彻底清理。
    assert_eq!(run_git(&repo, &["branch", "--show-current"]), "main");
    assert_eq!(
        fs::read_to_string(repo.join("local-scratch.txt")).unwrap(),
        "user uncommitted note"
    );
    assert!(!storage_dir.exists());
    let wt_list = run_git(&repo, &["worktree", "list", "--porcelain"]);
    assert_eq!(
        wt_list
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .count(),
        1
    );
}

#[test]
fn verify_timeout_empty_delivery_and_conflict_free_session_finish() {
    let tmp = TempDirGuard::new("edge-cases");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");

    init_temp_repo(
        &repo,
        &[("src/main.rs", b"fn main() {\n    println!(\"hi\");\n}\n")],
    );

    // 1. 测试验证命令超时控制与无改动交付拒绝（`EmptyDelivery`）。
    let sandbox_empty =
        PairSandbox::create(&repo, None, "feature/empty-check", Some(&storage)).unwrap();
    let slow_cmd = if cfg!(windows) {
        "ping -n 4 127.0.0.1 >nul"
    } else {
        "sleep 3"
    };
    let timed = sandbox_empty
        .verify_with_timeout(Some(slow_cmd), Duration::from_millis(150))
        .unwrap();
    let check = timed.test_result.unwrap();
    assert!(check.timed_out);
    assert!(!check.passed);

    let storage_dir_empty = sandbox_empty.storage_dir().to_path_buf();
    let deliver_err = sandbox_empty.deliver_local_branch("chore: empty");
    assert!(matches!(deliver_err, Err(PairError::EmptyDelivery)));
    // `deliver_local_branch` 在返回 `EmptyDelivery` 前尚未删除沙盒，清理测试临时 worktree。
    let _ = run_git(
        &repo,
        &[
            "worktree",
            "remove",
            "--force",
            &storage_dir_empty.join("dev-worktree").to_string_lossy(),
        ],
    );

    // 2. 测试两位伙伴同时改写同一文件同一行时，纯 CRDT 直接自动收敛，无需人工裁决即可顺利完成收尾验证。
    let sandbox =
        PairSandbox::create(&repo, None, "feature/crdt-session-finish", Some(&storage)).unwrap();
    let (agent_a, handle_a) = MockPairAgent::new();
    let (agent_b, handle_b) = MockPairAgent::new();
    let mut session = PairSession::start(
        sandbox,
        Box::new(agent_a),
        Box::new(agent_b),
        PairSessionConfig::new("验证纯 CRDT 无冲突收尾"),
    )
    .unwrap();

    fs::write(
        session.sandbox().agent_a_dir().join("src/main.rs"),
        "fn main() { println!(\"from A\"); }\n",
    )
    .unwrap();
    fs::write(
        session.sandbox().agent_b_dir().join("src/main.rs"),
        "fn main() { println!(\"from B\"); }\n",
    )
    .unwrap();
    handle_a.push_event(PairAgentEvent::FileWritten(PathBuf::from("src/main.rs")));
    handle_b.push_event(PairAgentEvent::FileWritten(PathBuf::from("src/main.rs")));
    let rep = session.poll().unwrap();
    assert!(rep.files_synced >= 1);
    assert!(rep.synced_dev_files.contains(&PathBuf::from("src/main.rs")));

    let dev_bytes = fs::read(session.sandbox().dev_worktree().join("src/main.rs")).unwrap();
    assert_eq!(
        fs::read(session.sandbox().agent_a_dir().join("src/main.rs")).unwrap(),
        dev_bytes
    );
    assert_eq!(
        fs::read(session.sandbox().agent_b_dir().join("src/main.rs")).unwrap(),
        dev_bytes
    );

    let preview = session.request_finish(None).unwrap();
    assert_eq!(session.state(), PairSessionState::ReadyForDelivery);
    assert_eq!(preview.changed_files.len(), 1);
    session.cancel().unwrap();
}

#[test]
fn default_storage_root_uses_sibling_pair_directory() {
    let tmp = TempDirGuard::new("default-storage");
    let repo = tmp.path().join("my-project");
    init_temp_repo(&repo, &[("README.md", b"# Hello\n")]);

    let sandbox = PairSandbox::create(&repo, None, "feature/default-root", None).unwrap();
    let expected_parent = tmp.path().join("my-project.pair");
    assert_eq!(
        sandbox.storage_dir().parent().unwrap().file_name(),
        expected_parent.file_name()
    );
    assert!(!sandbox.storage_dir().starts_with(&repo));
    assert!(sandbox.dev_worktree().is_dir());
    assert!(sandbox.agent_a_dir().is_dir());
    assert!(sandbox.agent_b_dir().is_dir());

    sandbox.cleanup().unwrap();
}

#[test]
fn failed_try_deliver_branch_preserves_session_for_resume_and_retry() {
    let tmp = TempDirGuard::new("retry-deliver");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("sandboxes");
    init_temp_repo(&repo, &[("src/main.rs", b"fn main() {}\n")]);

    let sandbox =
        PairSandbox::create(&repo, None, "feature/retry-deliver", Some(&storage)).unwrap();
    let (agent_a, handle_a) = MockPairAgent::new();
    let (agent_b, _handle_b) = MockPairAgent::new();
    let mut session = PairSession::start(
        sandbox,
        Box::new(agent_a),
        Box::new(agent_b),
        PairSessionConfig::new("验证交付失败后保留会话"),
    )
    .unwrap();
    session.sync_engine_mut().start_watcher().unwrap();
    assert!(session.sync_engine().is_watcher_running());

    // 尚未改动任何文件时完成验证并尝试交付：应返回 `EmptyDelivery`，且会话、沙盒与监视器完好保留。
    let preview = session.request_finish(None).unwrap();
    assert!(preview.changed_files.is_empty());
    let err = session.try_deliver_branch("feat: should fail empty");
    assert!(matches!(err, Err(PairError::EmptyDelivery)));
    assert_eq!(session.state(), PairSessionState::ReadyForDelivery);
    assert!(session.sandbox().dev_worktree().is_dir());
    assert!(session.sync_engine().is_watcher_running());

    // 恢复开发、补充修改后再次完成并成功交付本地分支。
    session
        .resume_development(Some("补充实现后再交付"))
        .unwrap();
    assert_eq!(session.state(), PairSessionState::Active);

    fs::write(
        session.sandbox().agent_a_dir().join("src/main.rs"),
        "fn main() { println!(\"retried\"); }\n",
    )
    .unwrap();
    handle_a.push_event(PairAgentEvent::FileWritten(PathBuf::from("src/main.rs")));
    let rep = session.poll().unwrap();
    assert!(rep.synced_dev_files.contains(&PathBuf::from("src/main.rs")));

    let preview2 = session.request_finish(None).unwrap();
    assert_eq!(preview2.changed_files.len(), 1);

    let delivered = session
        .try_deliver_branch("feat: delivered after retry")
        .unwrap();
    assert_eq!(delivered.target_branch, "feature/retry-deliver");
    assert!(!session.sandbox().storage_dir().exists());

    let branch_oid = run_git(&repo, &["rev-parse", "refs/heads/feature/retry-deliver"]);
    assert_eq!(branch_oid.trim(), delivered.commit_oid);
}

#[test]
fn watcher_synced_disk_edit_populates_poll_report_synced_dev_files() {
    let tmp = TempDirGuard::new("watcher-poll-report");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("sandboxes");
    init_temp_repo(&repo, &[("src/lib.rs", b"pub fn v() -> i32 { 1 }\n")]);

    let sandbox =
        PairSandbox::create(&repo, None, "feature/watcher-reload", Some(&storage)).unwrap();
    let (agent_a, _handle_a) = MockPairAgent::new();
    let (agent_b, _handle_b) = MockPairAgent::new();
    let mut session = PairSession::start(
        sandbox,
        Box::new(agent_a),
        Box::new(agent_b),
        PairSessionConfig::new("验证监视器直接同步文件上报 PollReport"),
    )
    .unwrap();
    session.sync_engine_mut().start_watcher().unwrap();

    // 直接通过磁盘写入 `agent-a/src/lib.rs`（不发送 `PairAgentEvent::FileWritten`），模拟 shell/formatter 改动。
    let updated = "pub fn v() -> i32 { 42 }\n";
    fs::write(session.sandbox().agent_a_dir().join("src/lib.rs"), updated).unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut reported_synced = false;
    while Instant::now() < deadline {
        let rep = session.poll().unwrap();
        if rep
            .synced_dev_files
            .iter()
            .any(|p| p == Path::new("src/lib.rs"))
        {
            reported_synced = true;
            break;
        }
        thread::sleep(Duration::from_millis(40));
    }

    assert!(
        reported_synced,
        "PollReport::synced_dev_files 应包含经 notify 监视器同步到 dev-worktree 的文件"
    );
    assert_eq!(
        fs::read_to_string(session.sandbox().dev_worktree().join("src/lib.rs")).unwrap(),
        updated
    );
    assert!(session.timeline().iter().any(|e| matches!(
        &e.kind,
        TimelineEventKind::CodeEdit { rel_path } if rel_path == Path::new("src/lib.rs")
    )));

    session.cancel().unwrap();
}

#[test]
fn sync_engine_isolates_dot_wincco_and_injected_root_co_soul_from_sync_and_delivery() {
    let tmp = TempDirGuard::new("co-soul-isolation");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");

    init_temp_repo(&repo, &[("src/app.rs", b"pub fn run() {}\n")]);
    let sandbox = PairSandbox::create(&repo, None, "feat/co-soul-iso", Some(&storage)).unwrap();
    let mut engine = SyncEngine::new(&sandbox).unwrap();
    assert!(!engine.repo_has_root_co_soul());

    // 分别在 agent-a 和 agent-b 中注入完全不同的员工 CO-SOUL.md 与 .wincco/ 设定文件。
    let soul_a = "# Agent Employee: 凌风\n你是架构专家。\n";
    let soul_b = "# Agent Employee: 织雾\n你是测试与实现专家。\n";
    fs::create_dir_all(sandbox.agent_a_dir().join(".wincco")).unwrap();
    fs::create_dir_all(sandbox.agent_b_dir().join(".wincco")).unwrap();
    fs::write(sandbox.agent_a_dir().join(".wincco/CO-SOUL.md"), soul_a).unwrap();
    fs::write(sandbox.agent_a_dir().join(".wincco/TASK.md"), "# Task A\n").unwrap();
    fs::write(sandbox.agent_a_dir().join("CO-SOUL.md"), soul_a).unwrap();
    fs::write(sandbox.agent_b_dir().join(".wincco/CO-SOUL.md"), soul_b).unwrap();
    fs::write(sandbox.agent_b_dir().join(".wincco/TASK.md"), "# Task B\n").unwrap();
    fs::write(sandbox.agent_b_dir().join("CO-SOUL.md"), soul_b).unwrap();

    // 显式触发同步必须返回 Skipped，且双方文件互不覆盖，dev-worktree 保持干净。
    assert_eq!(
        engine
            .sync_file_from(ReplicaSite::AgentA, Path::new(".wincco/CO-SOUL.md"))
            .unwrap(),
        SyncOutcome::Skipped
    );
    assert_eq!(
        engine
            .sync_file_from(ReplicaSite::AgentA, Path::new("CO-SOUL.md"))
            .unwrap(),
        SyncOutcome::Skipped
    );
    assert_eq!(
        engine
            .sync_file_from(ReplicaSite::AgentB, Path::new("CO-SOUL.md"))
            .unwrap(),
        SyncOutcome::Skipped
    );

    // 正常业务文件修改仍正常同步收敛。
    fs::write(
        sandbox.agent_a_dir().join("src/app.rs"),
        "pub fn run() { println!(\"ok\"); }\n",
    )
    .unwrap();
    assert!(matches!(
        engine
            .sync_file_from(ReplicaSite::AgentA, Path::new("src/app.rs"))
            .unwrap(),
        SyncOutcome::Synced { .. }
    ));

    // 收尾一致性检查必须返回 true。
    assert!(engine.flush_and_check_converged().unwrap());

    // 两位员工的 CO-SOUL.md 互不干扰，dev-worktree 不含任何注入文件。
    assert_eq!(
        fs::read_to_string(sandbox.agent_a_dir().join("CO-SOUL.md")).unwrap(),
        soul_a
    );
    assert_eq!(
        fs::read_to_string(sandbox.agent_b_dir().join("CO-SOUL.md")).unwrap(),
        soul_b
    );
    assert!(!sandbox.dev_worktree().join("CO-SOUL.md").exists());
    assert!(!sandbox.dev_worktree().join(".wincco").exists());

    // 交付分支预览与提交中不包含任何 .wincco/ 或注入的 CO-SOUL.md。
    let preview = sandbox.verify(None).unwrap();
    assert_eq!(preview.changed_files.len(), 1);
    assert_eq!(preview.changed_files[0].path, PathBuf::from("src/app.rs"));

    let delivered = sandbox
        .deliver_local_branch("feat: clean delivery without co-soul")
        .unwrap();
    assert_eq!(delivered.target_branch, "feat/co-soul-iso");
    let committed_files = run_git(
        &repo,
        &["show", "--name-only", "--format=", &delivered.commit_oid],
    );
    assert_eq!(committed_files.trim(), "src/app.rs");
}

/// 在指定目录启动一个直接持工作目录句柄的子进程（复现 Windows 上运行中进程锁住 `cwd` 的真实场景）。
fn spawn_cwd_holder(dir: &Path) -> std::process::Child {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("ping.exe");
        c.args(["-n", "30", "127.0.0.1"]);
        c
    } else {
        let mut c = Command::new("sleep");
        c.arg("30");
        c
    };
    cmd.current_dir(dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.spawn().expect("启动目录占用测试子进程失败")
}

/// 持有真实子进程 `cwd` 锁并在 `shutdown()` 时同步终止释放的模拟智能体。
struct CwdLockingAgent {
    cwd: PathBuf,
    child: Option<std::process::Child>,
    shutdown_before_dir_removed: Arc<Mutex<Option<bool>>>,
    turn_active: bool,
}

impl CwdLockingAgent {
    fn new(cwd: PathBuf) -> (Self, Arc<Mutex<Option<bool>>>) {
        let child = spawn_cwd_holder(&cwd);
        let flag = Arc::new(Mutex::new(None));
        (
            Self {
                cwd,
                child: Some(child),
                shutdown_before_dir_removed: flag.clone(),
                turn_active: true,
            },
            flag,
        )
    }
}

impl Drop for CwdLockingAgent {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl PairAgent for CwdLockingAgent {
    fn prompt(&mut self, _text: &str) -> Result<(), PairError> {
        self.turn_active = true;
        Ok(())
    }

    fn steer(&mut self, _text: &str, _interrupt: bool) -> Result<(), PairError> {
        Ok(())
    }

    fn cancel(&mut self) -> Result<(), PairError> {
        self.turn_active = false;
        Ok(())
    }

    fn try_recv(&mut self) -> Option<PairAgentEvent> {
        None
    }

    fn is_turn_active(&self) -> bool {
        self.turn_active
    }

    fn shutdown(&mut self) {
        // 验证在清理 `agent-a/`、`agent-b/` 之前就已经调用了 `shutdown()`。
        *self.shutdown_before_dir_removed.lock().unwrap() = Some(self.cwd.exists());
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.turn_active = false;
    }
}

#[test]
fn pre_cleanup_agent_shutdown_releases_cwd_locks_on_delivery_and_cancel() {
    let tmp = TempDirGuard::new("pre-cleanup-shutdown");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(&repo, &[("src/app.rs", b"pub fn v() -> i32 { 1 }\n")]);

    // 1. 交付路径：两位智能体分别持有 `agent-a/` 与 `agent-b/` 的真实 OS `cwd` 进程锁，
    //    `try_deliver_branch` 必须先 `shutdown()` 释放句柄，随后干净删除整个沙盒目录。
    let sandbox =
        PairSandbox::create(&repo, None, "feature/shutdown-deliver", Some(&storage)).unwrap();
    let storage_dir = sandbox.storage_dir().to_path_buf();
    let (agent_a, flag_a) = CwdLockingAgent::new(sandbox.agent_a_dir().to_path_buf());
    let (agent_b, flag_b) = CwdLockingAgent::new(sandbox.agent_b_dir().to_path_buf());

    let mut session = PairSession::start(
        sandbox,
        Box::new(agent_a),
        Box::new(agent_b),
        PairSessionConfig::new("验证交付前先关闭智能体释放目录锁"),
    )
    .unwrap();
    session.sync_engine_mut().start_watcher().unwrap();

    fs::write(
        session.sandbox().agent_a_dir().join("src/app.rs"),
        "pub fn v() -> i32 { 2 }\n",
    )
    .unwrap();
    session.request_finish(None).unwrap();

    let delivered = session
        .try_deliver_branch("feat: shutdown agents before cleanup")
        .unwrap();
    assert_eq!(delivered.target_branch, "feature/shutdown-deliver");
    assert_eq!(*flag_a.lock().unwrap(), Some(true));
    assert_eq!(*flag_b.lock().unwrap(), Some(true));
    assert!(!session.sync_engine().is_watcher_running());
    assert!(
        !storage_dir.exists(),
        "智能体在清理前已同步退出，沙盒目录应完整删除"
    );

    // 2. 取消路径：`cancel()` 与 `cancel_with_options(true)` 同样必须先 `shutdown()` 再清理。
    let sandbox2 =
        PairSandbox::create(&repo, None, "feature/shutdown-cancel", Some(&storage)).unwrap();
    let storage_dir2 = sandbox2.storage_dir().to_path_buf();
    let (agent_a2, flag_a2) = CwdLockingAgent::new(sandbox2.agent_a_dir().to_path_buf());
    let (agent_b2, flag_b2) = CwdLockingAgent::new(sandbox2.agent_b_dir().to_path_buf());
    let session2 = PairSession::start(
        sandbox2,
        Box::new(agent_a2),
        Box::new(agent_b2),
        PairSessionConfig::new("验证取消前先关闭智能体"),
    )
    .unwrap();
    session2.cancel().unwrap();
    assert_eq!(*flag_a2.lock().unwrap(), Some(true));
    assert_eq!(*flag_b2.lock().unwrap(), Some(true));
    assert!(!storage_dir2.exists());

    let sandbox3 =
        PairSandbox::create(&repo, None, "feature/shutdown-cancel-keep", Some(&storage)).unwrap();
    let storage_dir3 = sandbox3.storage_dir().to_path_buf();
    let dev_dir3 = sandbox3.dev_worktree().to_path_buf();
    let agent_a_dir3 = sandbox3.agent_a_dir().to_path_buf();
    let agent_b_dir3 = sandbox3.agent_b_dir().to_path_buf();
    let (agent_a3, flag_a3) = CwdLockingAgent::new(agent_a_dir3.clone());
    let (agent_b3, flag_b3) = CwdLockingAgent::new(agent_b_dir3.clone());
    let session3 = PairSession::start(
        sandbox3,
        Box::new(agent_a3),
        Box::new(agent_b3),
        PairSessionConfig::new("验证取消时保留 dev-worktree"),
    )
    .unwrap();
    session3.cancel_with_options(true).unwrap();
    assert_eq!(*flag_a3.lock().unwrap(), Some(true));
    assert_eq!(*flag_b3.lock().unwrap(), Some(true));
    assert!(!agent_a_dir3.exists());
    assert!(!agent_b_dir3.exists());
    assert!(dev_dir3.is_dir());
    assert!(storage_dir3.join(RETIRED_MARKER_FILE).is_file());

    // 取消保护后由延迟 GC 回收。
    assert_eq!(
        PairSandbox::sweep_retired_sandboxes(&repo, Some(&storage), &[]),
        1
    );
    assert!(!storage_dir3.exists());
}

#[test]
fn delivery_succeeds_when_dev_worktree_is_kept_or_locked_and_deferred_sweep_reclaims_later() {
    let tmp = TempDirGuard::new("keep-or-locked-dev");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    init_temp_repo(&repo, &[("src/app.rs", b"pub fn v() -> i32 { 1 }\n")]);

    // 同时创建一个活跃未退役沙盒，验证延迟 GC 绝不误删活跃会话。
    let active_sandbox =
        PairSandbox::create(&repo, None, "feature/active-untouched", Some(&storage)).unwrap();

    // 场景 A：`keep_dev_worktree == true`（编辑器正打开 `dev-worktree/` 下的文件）。
    let sandbox_keep =
        PairSandbox::create(&repo, None, "feature/keep-dev", Some(&storage)).unwrap();
    let storage_keep = sandbox_keep.storage_dir().to_path_buf();
    let dev_keep = sandbox_keep.dev_worktree().to_path_buf();
    let (agent_a, handle_a) = MockPairAgent::new();
    let (agent_b, handle_b) = MockPairAgent::new();
    let mut session_keep = PairSession::start(
        sandbox_keep,
        Box::new(agent_a),
        Box::new(agent_b),
        PairSessionConfig::new("验证保留已打开的 dev-worktree"),
    )
    .unwrap();

    fs::write(
        session_keep.sandbox().agent_a_dir().join("src/app.rs"),
        "pub fn v() -> i32 { 10 }\n",
    )
    .unwrap();
    session_keep.request_finish(None).unwrap();

    let delivered_keep = session_keep
        .try_deliver_branch_with_options(None, "feat: deliver while keeping dev-worktree", true)
        .unwrap();
    assert_eq!(delivered_keep.target_branch, "feature/keep-dev");
    assert_eq!(handle_a.shutdown_count(), 1);
    assert_eq!(handle_b.shutdown_count(), 1);
    assert!(!session_keep.sandbox().agent_a_dir().exists());
    assert!(!session_keep.sandbox().agent_b_dir().exists());
    assert!(dev_keep.join("src/app.rs").is_file());
    assert!(storage_keep.join(RETIRED_MARKER_FILE).is_file());

    // 文件仍被编辑器打开受保护时，延迟 GC 必须跳过该 `dev-worktree/`。
    let protected = vec![dev_keep.join("src/app.rs")];
    assert_eq!(
        PairSandbox::sweep_retired_sandboxes(&repo, Some(&storage), &protected),
        0
    );
    assert!(dev_keep.join("src/app.rs").is_file());

    // 场景 B：`keep_dev_worktree == false`，但外部进程正占用 `dev-worktree/` 目录句柄：
    //        分支交付仍必须返回 `Ok(DeliveredBranch)`，绝不能因为清理锁报错！
    let sandbox_locked =
        PairSandbox::create(&repo, None, "feature/locked-dev", Some(&storage)).unwrap();
    let storage_locked = sandbox_locked.storage_dir().to_path_buf();
    let dev_locked = sandbox_locked.dev_worktree().to_path_buf();
    let (agent_a2, _handle_a2) = MockPairAgent::new();
    let (agent_b2, _handle_b2) = MockPairAgent::new();
    let mut session_locked = PairSession::start(
        sandbox_locked,
        Box::new(agent_a2),
        Box::new(agent_b2),
        PairSessionConfig::new("验证外部锁占用 dev-worktree 时交付仍成功"),
    )
    .unwrap();

    fs::write(
        session_locked.sandbox().agent_a_dir().join("src/app.rs"),
        "pub fn v() -> i32 { 20 }\n",
    )
    .unwrap();
    session_locked.request_finish(None).unwrap();

    // 在 `dev-worktree/` 上挂一个外部进程锁（Windows 上必然导致目录删除触发 `os error 32`）。
    let mut dev_lock_holder = spawn_cwd_holder(&dev_locked);
    let delivered_locked = session_locked
        .try_deliver_branch_with_options(None, "feat: deliver despite locked dev-worktree", false)
        .unwrap();
    assert_eq!(delivered_locked.target_branch, "feature/locked-dev");
    assert_eq!(
        run_git(&repo, &["rev-parse", "refs/heads/feature/locked-dev"]),
        delivered_locked.commit_oid
    );
    assert!(!session_locked.sandbox().agent_a_dir().exists());
    assert!(!session_locked.sandbox().agent_b_dir().exists());
    #[cfg(windows)]
    {
        assert!(dev_locked.is_dir());
        assert!(storage_locked.join(RETIRED_MARKER_FILE).is_file());
        // 外部锁仍存在时，延迟 GC 静默跳过且不报错。
        assert_eq!(
            PairSandbox::sweep_retired_sandboxes(&repo, Some(&storage), &protected),
            0
        );
    }

    // 释放外部锁并解除受保护路径后，延迟 GC 一次性回收所有已退役沙盒，且绝不触碰活跃沙盒。
    let _ = dev_lock_holder.kill();
    let _ = dev_lock_holder.wait();

    let swept = PairSandbox::sweep_retired_sandboxes(&repo, Some(&storage), &[]);
    assert!(swept >= 1);
    assert!(!storage_keep.exists());
    assert!(!storage_locked.exists());
    assert!(
        active_sandbox.dev_worktree().is_dir(),
        "未写入退役墓碑的活跃沙盒绝不能被延迟 GC 清理"
    );

    active_sandbox.cleanup().unwrap();
}

#[test]
fn branch_collision_and_idempotent_head_allow_rename_retry_without_empty_delivery() {
    let tmp = TempDirGuard::new("branch-rename-retry");
    let repo = tmp.path().join("repo");
    let storage = tmp.path().join("storage");
    let base_oid = init_temp_repo(&repo, &[("src/app.rs", b"pub fn v() -> i32 { 1 }\n")]);

    // 场景 A：结对期间主仓库外部创建了同名分支 `feature/collide`，首次交付返回 `BranchAlreadyExists`
    //        且保留监视器与智能体，改名为 `feature/collide-2` 重试后立即成功，无 `EmptyDelivery`。
    let sandbox = PairSandbox::create(&repo, None, "feature/collide", Some(&storage)).unwrap();
    let (agent_a, handle_a) = MockPairAgent::new();
    let (agent_b, handle_b) = MockPairAgent::new();
    let mut session = PairSession::start(
        sandbox,
        Box::new(agent_a),
        Box::new(agent_b),
        PairSessionConfig::new("验证分支重名后改名重试"),
    )
    .unwrap();
    session.sync_engine_mut().start_watcher().unwrap();

    fs::write(
        session.sandbox().agent_a_dir().join("src/app.rs"),
        "pub fn v() -> i32 { 100 }\n",
    )
    .unwrap();
    session.request_finish(None).unwrap();

    // 外部在主仓库抢先创建同名分支 `feature/collide`。
    run_git(&repo, &["branch", "feature/collide", "HEAD"]);

    let err = session.try_deliver_branch_with_options(None, "feat: first try", false);
    assert!(matches!(err, Err(PairError::BranchAlreadyExists(ref b)) if b == "feature/collide"));
    assert_eq!(session.state(), PairSessionState::ReadyForDelivery);
    assert!(session.sync_engine().is_watcher_running());
    assert_eq!(handle_a.shutdown_count(), 0);
    assert_eq!(handle_b.shutdown_count(), 0);

    // 改名后重试交付成功，且新分支在基线上仅有 1 个提交。
    let delivered = session
        .try_deliver_branch_with_options(
            Some("feature/collide-2"),
            "feat: renamed delivery succeeds",
            false,
        )
        .unwrap();
    assert_eq!(delivered.target_branch, "feature/collide-2");
    assert_eq!(handle_a.shutdown_count(), 1);
    assert_eq!(handle_b.shutdown_count(), 1);
    assert_eq!(
        run_git(&repo, &["rev-parse", "feature/collide-2^"]),
        base_oid
    );
    assert_eq!(
        run_git(&repo, &["log", "-1", "--format=%s", "feature/collide-2"]),
        "feat: renamed delivery succeeds"
    );

    // 场景 B：幂等提交复用/修订 —— 若 `dev-worktree` 的 `HEAD` 已先于 `base_oid` 提交且工作区干净，
    //        使用新目标分支名重试时仍能修订提交信息并创建分支，绝不误报 `EmptyDelivery`。
    let mut sandbox_idem =
        PairSandbox::create(&repo, None, "feature/idem", Some(&storage)).unwrap();
    fs::write(
        sandbox_idem.dev_worktree().join("src/app.rs"),
        "pub fn v() -> i32 { 200 }\n",
    )
    .unwrap();
    run_git(sandbox_idem.dev_worktree(), &["add", "-A"]);
    run_git(
        sandbox_idem.dev_worktree(),
        &["commit", "-m", "chore: pre-committed head"],
    );

    let delivered_idem = sandbox_idem
        .try_deliver_local_branch_with_options(
            Some("feature/idem-renamed"),
            "feat: amended idempotent commit",
            false,
        )
        .unwrap();
    assert_eq!(delivered_idem.target_branch, "feature/idem-renamed");
    assert_eq!(
        run_git(&repo, &["rev-parse", "feature/idem-renamed^"]),
        base_oid
    );
    assert_eq!(
        run_git(&repo, &["log", "-1", "--format=%s", "feature/idem-renamed"]),
        "feat: amended idempotent commit"
    );
    assert!(run_git(&repo, &["show", "feature/idem-renamed:src/app.rs"]).contains("200"));
}
