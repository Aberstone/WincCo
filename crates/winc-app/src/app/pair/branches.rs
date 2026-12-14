//! 结对编程「基于」基线分支发现与排序：同时支持复用 `self.git` 内存状态与通过后台 `git`
//! 命令直接查询（即使 `config.git_enabled` 关闭也能列出完整本地与远程分支）。

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use winc_editor::git::{Branch, Head};

/// 单次后台 `git` 分支探测的最大允许耗时。
const GIT_BRANCH_TIMEOUT: Duration = Duration::from_secs(5);

/// 清理从父进程或 Git 钩子继承的仓库级环境变量，避免误读外部仓库引用。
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

/// 「基于」分支下拉菜单中的单条候选基线分支。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BaseBranchOption {
    /// 供界面展示及 `PairSandbox::create_with_env` 解析的引用名（如 `"main"`、`"origin/dev"`）。
    pub(crate) name: String,
    /// 是否为当前检出的 `HEAD`（分支名或游离短提交号）。
    pub(crate) is_head: bool,
    /// 是否为远程跟踪分支（`refs/remotes/...`）。
    pub(crate) remote: bool,
}

/// 仓库基线分支探测结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DiscoveredBranches {
    /// 当前检出的 `HEAD` 标签（当前分支名或游离短提交号）。
    pub(crate) head: Option<String>,
    /// 已去重并按「当前 `HEAD` → 本地分支字典序 → 远程分支字典序」排列的候选列表。
    pub(crate) options: Vec<BaseBranchOption>,
}

/// 判断分支名是否为应排除的远程符号 `HEAD` 引用（如 `origin/HEAD`）。
#[must_use]
fn is_symbolic_remote_head(remote: bool, name: &str, symref: &str) -> bool {
    remote && (!symref.is_empty() || name == "HEAD" || name.ends_with("/HEAD"))
}

/// 按统一规则去重并排序候选分支：当前 `HEAD` 置顶，其次本地分支字典序，最后远程分支字典序。
#[must_use]
pub(crate) fn sort_and_dedup_branches(
    head: Option<String>,
    raw: Vec<(String, bool)>,
) -> DiscoveredBranches {
    let head = head.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());

    let mut local_seen = HashSet::new();
    let mut remote_seen = HashSet::new();
    let mut locals = Vec::new();
    let mut remotes = Vec::new();

    if let Some(ref h) = head {
        local_seen.insert(h.clone());
    }

    for (name, remote) in raw {
        let trimmed = name.trim();
        if trimmed.is_empty() || is_symbolic_remote_head(remote, trimmed, "") {
            continue;
        }
        if remote {
            if remote_seen.insert(trimmed.to_owned()) {
                remotes.push(trimmed.to_owned());
            }
        } else if local_seen.insert(trimmed.to_owned()) {
            locals.push(trimmed.to_owned());
        }
    }

    locals.sort();
    remotes.sort();

    let mut options =
        Vec::with_capacity(usize::from(head.is_some()) + locals.len() + remotes.len());
    if let Some(ref h) = head {
        options.push(BaseBranchOption {
            name: h.clone(),
            is_head: true,
            remote: false,
        });
    }
    for name in locals {
        options.push(BaseBranchOption {
            name,
            is_head: false,
            remote: false,
        });
    }
    for name in remotes {
        options.push(BaseBranchOption {
            name,
            is_head: false,
            remote: true,
        });
    }

    DiscoveredBranches { head, options }
}

/// 从主界面的 `self.git` 内存状态即时构造基线分支候选列表（零子进程开销）。
#[must_use]
pub(crate) fn discover_from_git_state(
    head: Option<&Head>,
    branches: &[Branch],
) -> DiscoveredBranches {
    let head_label = head
        .map(|h| match h {
            Head::Branch(name) => name.clone(),
            Head::Detached(sha) => sha.clone(),
        })
        .or_else(|| {
            branches
                .iter()
                .find(|b| b.current && !b.remote)
                .map(|b| b.name.clone())
        });
    let raw = branches
        .iter()
        .filter(|b| !is_symbolic_remote_head(b.remote, &b.name, ""))
        .map(|b| (b.name.clone(), b.remote))
        .collect();
    sort_and_dedup_branches(head_label, raw)
}

/// 合并 `self.git` 内存结果与 `PairRuntime` 后台 `git for-each-ref` 结果。
///
/// 后台探测已有有效结果时优先使用（保证 `config.git_enabled` 关闭时也能完整列出本地与远程分支），
/// 否则回退到 `self.git` 内存快照。
#[must_use]
pub(crate) fn merge_branch_sources(
    git_state: &DiscoveredBranches,
    runtime: Option<&DiscoveredBranches>,
) -> DiscoveredBranches {
    if let Some(rt) = runtime
        && (!rt.options.is_empty() || rt.head.is_some())
    {
        return rt.clone();
    }
    git_state.clone()
}

/// 在后台线程中通过 `git for-each-ref refs/heads refs/remotes` 探测仓库当前 `HEAD` 与全部分支。
///
/// 使用 `Shell::env_vars()` 传入的环境覆盖，确保 macOS / Linux 图形界面启动也能定位本机 `git`。
///
/// # Errors
///
/// 当目录不是 Git 仓库、`git` 无法执行或执行超时时返回可读错误说明。
pub(crate) fn discover_repo_branches(
    repo_root: &Path,
    env: &[(String, String)],
) -> Result<DiscoveredBranches, String> {
    let git_bin = resolve_git_binary(env);

    // 1. 查询当前 HEAD（优先符号分支名，游离 HEAD 回退短提交号）。
    let head = match run_git_capture(
        &git_bin,
        repo_root,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
        env,
    ) {
        Ok((true, out)) if !out.trim().is_empty() => Some(out.trim().to_owned()),
        _ => match run_git_capture(&git_bin, repo_root, &["rev-parse", "--short", "HEAD"], env) {
            Ok((true, out)) if !out.trim().is_empty() => Some(out.trim().to_owned()),
            _ => None,
        },
    };

    // 2. 一次性枚举本地与远程引用，并附带 `%(symref)` 以精确过滤 `*/HEAD` 符号引用。
    let (ok, output) = run_git_capture(
        &git_bin,
        repo_root,
        &[
            "for-each-ref",
            "--format=%(refname:short)\t%(refname)\t%(symref)",
            "refs/heads",
            "refs/remotes",
        ],
        env,
    )?;
    if !ok {
        return Err("无法读取当前目录的 Git 分支列表".to_owned());
    }

    let raw = parse_for_each_ref_output(&output);
    Ok(sort_and_dedup_branches(head, raw))
}

/// 解析 `git for-each-ref --format=%(refname:short)\t%(refname)\t%(symref)` 输出。
#[must_use]
pub(crate) fn parse_for_each_ref_output(output: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    for line in output.lines() {
        let mut parts = line.split('\t');
        let Some(short) = parts.next() else {
            continue;
        };
        let Some(full) = parts.next() else {
            continue;
        };
        let symref = parts.next().unwrap_or("");
        let remote = full.starts_with("refs/remotes/");
        if short.is_empty() || is_symbolic_remote_head(remote, short, symref) {
            continue;
        }
        out.push((short.to_owned(), remote));
    }
    out
}

/// 执行带无控制台窗口标志与有界超时的本机 `git` 子命令，返回 `(success, stdout)`。
fn run_git_capture(
    git_bin: &Path,
    cwd: &Path,
    args: &[&str],
    env: &[(String, String)],
) -> Result<(bool, String), String> {
    let mut cmd = Command::new(git_bin);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (k, v) in env {
        cmd.env(k, v);
    }
    for var in REPOSITORY_ENV {
        cmd.env_remove(var);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().map_err(|err| format!("启动 git 失败：{err}"))?;
    let stdout_pipe = child.stdout.take();
    let stdout_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stdout_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });

    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if start.elapsed() >= GIT_BRANCH_TIMEOUT {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("等待 git 退出失败：{err}"));
            }
        }
    };

    let stdout = String::from_utf8_lossy(&stdout_handle.join().unwrap_or_default()).into_owned();
    let Some(status) = status else {
        return Err("读取 Git 分支超时".to_owned());
    };
    Ok((status.success(), stdout))
}

/// 优先从传入环境 `PATH` 解析本机 `git` 可执行文件；找不到时检查常见系统安装路径。
#[allow(
    clippy::disallowed_methods,
    reason = "在本地 PATH 与常见系统目录探测本机 git 可执行文件"
)]
fn resolve_git_binary(env: &[(String, String)]) -> PathBuf {
    let path_val = env
        .iter()
        .rev()
        .find(|(k, _)| {
            if cfg!(windows) {
                k.eq_ignore_ascii_case("PATH")
            } else {
                k == "PATH"
            }
        })
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var("PATH").ok());

    #[cfg(windows)]
    let names = ["git.exe", "git.cmd", "git"];
    #[cfg(not(windows))]
    let names = ["git"];

    if let Some(path_str) = path_val {
        for dir in std::env::split_paths(&path_str) {
            for name in names {
                let candidate = dir.join(name);
                if is_executable_file(&candidate) {
                    return candidate;
                }
            }
        }
    }

    #[cfg(not(windows))]
    {
        for candidate in [
            PathBuf::from("/opt/homebrew/bin/git"),
            PathBuf::from("/usr/local/bin/git"),
            PathBuf::from("/usr/bin/git"),
        ] {
            if is_executable_file(&candidate) {
                return candidate;
            }
        }
    }

    PathBuf::from("git")
}

#[allow(
    clippy::disallowed_methods,
    reason = "检查本地探测到的 git 可执行文件元数据"
)]
fn is_executable_file(path: &Path) -> bool {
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

#[cfg(test)]
#[allow(
    clippy::disallowed_methods,
    reason = "单元测试在系统临时目录中初始化本地 Git 仓库以验证分支发现与选择器交互"
)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use cpui_render::Rect;
    use winit::keyboard::{Key, NamedKey};

    use super::*;
    use crate::app::App;
    use crate::app::pair::{PairHit, PairModal, PairUiMessage};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "winc-pair-branches-{label}-{}-{seq}",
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
            .env("GIT_AUTHOR_NAME", "Winc Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@winc.local")
            .env("GIT_COMMITTER_NAME", "Winc Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@winc.local")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        for var in REPOSITORY_ENV {
            cmd.env_remove(var);
        }
        let out = cmd.output().expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed in {:?}: {}",
            args,
            cwd,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// 创建含本地多分支与远程分支（含 `origin/HEAD` 符号引用）的真实临时 Git 仓库。
    fn init_repo_with_remote(root: &Path) -> (PathBuf, PathBuf) {
        let bare = root.join("origin.git");
        let repo = root.join("repo");
        fs::create_dir_all(&bare).unwrap();
        fs::create_dir_all(&repo).unwrap();
        run_git(&bare, &["init", "--bare", "-b", "main"]);
        run_git(&repo, &["init", "-b", "main"]);
        fs::write(repo.join("README.md"), "main base\n").unwrap();
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-m", "init main"]);
        run_git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
        run_git(&repo, &["push", "-u", "origin", "main"]);

        // 远程独有与本地共有的 release 分支，以及 `origin/HEAD` 符号引用。
        run_git(&repo, &["checkout", "-b", "release/v1"]);
        fs::write(repo.join("README.md"), "release v1\n").unwrap();
        run_git(&repo, &["commit", "-am", "release v1"]);
        run_git(&repo, &["push", "-u", "origin", "release/v1"]);

        run_git(&repo, &["checkout", "-b", "dev", "main"]);
        fs::write(repo.join("README.md"), "dev tip\n").unwrap();
        run_git(&repo, &["commit", "-am", "dev tip"]);
        run_git(&repo, &["remote", "set-head", "origin", "main"]);

        (repo, bare)
    }

    #[test]
    fn parses_and_sorts_local_and_remote_branches_excluding_symbolic_heads() {
        let raw_output = concat!(
            "zeta\trefs/heads/zeta\t\n",
            "feat/active\trefs/heads/feat/active\t\n",
            "alpha\trefs/heads/alpha\t\n",
            "origin/HEAD\trefs/remotes/origin/HEAD\trefs/remotes/origin/main\n",
            "upstream/HEAD\trefs/remotes/upstream/HEAD\t\n",
            "origin/z-branch\trefs/remotes/origin/z-branch\t\n",
            "origin/alpha\trefs/remotes/origin/alpha\t\n",
        );
        let parsed = parse_for_each_ref_output(raw_output);
        let discovered = sort_and_dedup_branches(Some("feat/active".to_owned()), parsed);

        assert_eq!(discovered.head.as_deref(), Some("feat/active"));
        assert_eq!(
            discovered.options,
            vec![
                BaseBranchOption {
                    name: "feat/active".to_owned(),
                    is_head: true,
                    remote: false,
                },
                BaseBranchOption {
                    name: "alpha".to_owned(),
                    is_head: false,
                    remote: false,
                },
                BaseBranchOption {
                    name: "zeta".to_owned(),
                    is_head: false,
                    remote: false,
                },
                BaseBranchOption {
                    name: "origin/alpha".to_owned(),
                    is_head: false,
                    remote: true,
                },
                BaseBranchOption {
                    name: "origin/z-branch".to_owned(),
                    is_head: false,
                    remote: true,
                },
            ]
        );
    }

    #[test]
    fn discover_repo_branches_lists_head_local_and_remote_excluding_origin_head() {
        let tmp = TempDirGuard::new("real-git");
        let (repo, _bare) = init_repo_with_remote(tmp.path());

        let discovered = discover_repo_branches(&repo, &[]).expect("discover branches");
        assert_eq!(discovered.head.as_deref(), Some("dev"));
        let names: Vec<(&str, bool, bool)> = discovered
            .options
            .iter()
            .map(|o| (o.name.as_str(), o.is_head, o.remote))
            .collect();
        assert_eq!(
            names,
            vec![
                ("dev", true, false),
                ("main", false, false),
                ("release/v1", false, false),
                ("origin/main", false, true),
                ("origin/release/v1", false, true),
            ]
        );

        // 游离 HEAD 时首位展示短提交号，本地与远程分支顺序不变。
        run_git(&repo, &["checkout", "--detach", "main"]);
        let detached = discover_repo_branches(&repo, &[]).expect("discover detached");
        let short_sha = run_git(&repo, &["rev-parse", "--short", "HEAD"]);
        assert_eq!(detached.head.as_deref(), Some(short_sha.as_str()));
        assert_eq!(detached.options[0].name, short_sha);
        assert!(detached.options[0].is_head);
        assert!(
            detached
                .options
                .iter()
                .all(|o| !o.name.ends_with("/HEAD") && o.name != "HEAD")
        );
    }

    #[test]
    fn base_branch_picker_opens_scrolls_selects_and_works_with_git_disabled() {
        let tmp = TempDirGuard::new("picker-ui");
        let (repo, _bare) = init_repo_with_remote(tmp.path());
        let other_repo = tmp.path().join("other-repo");
        fs::create_dir_all(&other_repo).unwrap();
        run_git(&other_repo, &["init", "-b", "trunk"]);
        fs::write(other_repo.join("a.txt"), "hi\n").unwrap();
        run_git(&other_repo, &["add", "."]);
        run_git(&other_repo, &["commit", "-m", "init trunk"]);

        let config = winc_config::Config {
            git_enabled: Some(false),
            ..winc_config::Config::default()
        };
        let mut editor = winc_editor::Editor::default();
        editor.open_folder(&repo).expect("open repo folder");
        let mut app = App::for_test(editor, config);
        assert!(
            app.git.root.is_none(),
            "git_enabled=false 时 self.git 保持未初始化"
        );

        let _tab_id = app.pair_new_tab();
        app.pair.base_branch_rect = Rect::new(400.0, 200.0, 220.0, 28.0);

        // 1. 点击「基于」打开锚定下拉并触发后台非阻塞 git 分支探测。
        app.execute_pair_hit(PairHit::OpenBaseBranchDropdown, 420.0, 210.0);
        assert_eq!(app.pair.modal, Some(PairModal::BaseBranchDropdown));
        assert!(
            app.pair
                .modal
                .as_ref()
                .is_some_and(PairModal::is_anchored_dropdown)
        );
        assert_eq!(app.pair.dropdown_anchor, app.pair.base_branch_rect);

        let deadline = Instant::now() + Duration::from_secs(5);
        while app.pair.base_branches_loading && Instant::now() < deadline {
            app.pair_poll_events();
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !app.pair.base_branches_loading,
            "后台分支探测应在超时前完成"
        );
        let opts = app.pair_base_branch_options();
        assert_eq!(opts.head.as_deref(), Some("dev"));
        assert!(
            opts.options
                .iter()
                .any(|o| o.name == "origin/release/v1" && o.remote)
        );
        assert!(opts.options.iter().all(|o| o.name != "origin/HEAD"));

        // 2. 长列表支持滚轮滚动并限制在合法范围。
        app.pair.modal_viewport = Rect::new(360.0, 232.0, 260.0, 120.0);
        app.pair.modal_content_h = 600.0;
        assert!(app.pair_handle_wheel(400.0, 260.0, 90.0));
        assert_eq!(app.pair.modal_scroll, 90.0);

        // 3. 选择远程基线分支后关闭下拉并更新「基于」展示文案。
        app.execute_pair_hit(
            PairHit::SelectBaseBranch(Some("origin/release/v1".to_owned())),
            0.0,
            0.0,
        );
        assert_eq!(app.pair.modal, None);
        assert_eq!(
            app.pair.active_tab().unwrap().form.base_ref.as_deref(),
            Some("origin/release/v1")
        );
        assert_eq!(
            app.pair_repo_summary(),
            Some(("repo".to_owned(), "origin/release/v1".to_owned()))
        );

        // 4. 选回当前 HEAD（`None`）时自动展示当前仓库 HEAD 分支名。
        app.execute_pair_hit(PairHit::SelectBaseBranch(None), 0.0, 0.0);
        assert_eq!(app.pair.active_tab().unwrap().form.base_ref, None);
        assert_eq!(
            app.pair_repo_summary(),
            Some(("repo".to_owned(), "dev".to_owned()))
        );

        // 5. 切换仓库目录时自动重置跨仓库失效的 `base_ref` 与缓存。
        app.execute_pair_hit(
            PairHit::SelectBaseBranch(Some("release/v1".to_owned())),
            0.0,
            0.0,
        );
        app.editor
            .open_folder(&other_repo)
            .expect("switch to other repo");
        app.pair_on_repo_changed();
        assert_eq!(app.pair.active_tab().unwrap().form.base_ref, None);
        assert_eq!(app.pair.base_branches_repo, None);
        assert_eq!(
            app.pair_repo_summary(),
            Some(("other-repo".to_owned(), "HEAD".to_owned()))
        );
    }

    #[test]
    fn base_branch_dropdown_supports_keyboard_navigation_and_reconciles_deleted_ref() {
        let mut app = App::for_test(
            winc_editor::Editor::default(),
            winc_config::Config::default(),
        );
        let repo = PathBuf::from("/tmp/fake-pair-repo");
        app.git.root = Some(repo.clone());
        let _tab_id = app.pair_new_tab();
        app.pair.modal = Some(PairModal::BaseBranchDropdown);
        app.pair.dropdown_hits = vec![
            (Rect::new(0.0, 0.0, 800.0, 600.0), PairHit::ModalScrim),
            (Rect::new(10.0, 10.0, 200.0, 100.0), PairHit::ModalSurface),
            (
                Rect::new(14.0, 14.0, 190.0, 30.0),
                PairHit::SelectBaseBranch(None),
            ),
            (
                Rect::new(14.0, 46.0, 190.0, 30.0),
                PairHit::SelectBaseBranch(Some("release/v2".to_owned())),
            ),
        ];

        assert!(app.pair_handle_logical_key(&Key::Named(NamedKey::ArrowDown)));
        assert_eq!(app.pair.dropdown_index, Some(0));
        assert!(app.pair_handle_logical_key(&Key::Named(NamedKey::ArrowDown)));
        assert_eq!(app.pair.dropdown_index, Some(1));
        assert!(app.pair_handle_logical_key(&Key::Named(NamedKey::Enter)));
        assert_eq!(app.pair.modal, None);
        assert_eq!(
            app.pair.active_tab().unwrap().form.base_ref.as_deref(),
            Some("release/v2")
        );

        // 后台返回最新分支列表中不再包含 `release/v2` 时，自动复位为默认 HEAD。
        app.pair_apply_ui_message(PairUiMessage::BaseBranchesListed {
            repo_root: repo,
            result: Ok(DiscoveredBranches {
                head: Some("main".to_owned()),
                options: vec![BaseBranchOption {
                    name: "main".to_owned(),
                    is_head: true,
                    remote: false,
                }],
            }),
        });
        assert_eq!(app.pair.active_tab().unwrap().form.base_ref, None);
        assert_eq!(
            app.pair_repo_summary(),
            Some(("fake-pair-repo".to_owned(), "main".to_owned()))
        );
    }

    #[test]
    fn scrolled_base_branch_dropdown_keyboard_navigation_matches_full_list_and_auto_scrolls() {
        let mut app = App::for_test(
            winc_editor::Editor::default(),
            winc_config::Config::default(),
        );
        let repo = PathBuf::from("/tmp/long-branch-repo");
        app.git.root = Some(repo);
        let _tab_id = app.pair_new_tab();
        app.pair.modal = Some(PairModal::BaseBranchDropdown);

        // 构造 14 个分支（每行 30px + 2px 间距，总高 446px），视口高 120px 仅能显示约 4 行。
        let mut full_items = Vec::new();
        for i in 0..14usize {
            let top = (i as f32) * 32.0;
            let hit = if i == 0 {
                PairHit::SelectBaseBranch(None)
            } else {
                PairHit::SelectBaseBranch(Some(format!("branch-{i:02}")))
            };
            full_items.push((top, top + 30.0, hit));
        }
        let content_h = 14.0 * 30.0 + 13.0 * 2.0;
        let viewport = Rect::new(360.0, 200.0, 260.0, 120.0);

        let populate_frame = |app: &mut App| {
            app.pair.modal_viewport = viewport;
            app.pair.modal_content_h = content_h;
            app.pair.dropdown_items = full_items.clone();
            app.pair.dropdown_hits = vec![
                (Rect::new(0.0, 0.0, 800.0, 600.0), PairHit::ModalScrim),
                (Rect::new(355.0, 195.0, 270.0, 130.0), PairHit::ModalSurface),
            ];
            for (top, bottom, hit) in &full_items {
                let row_top = viewport.y + top - app.pair.modal_scroll;
                let row_bottom = viewport.y + bottom - app.pair.modal_scroll;
                if row_bottom >= viewport.y && row_top <= viewport.bottom() {
                    app.pair.dropdown_hits.push((
                        Rect::new(viewport.x, row_top, viewport.w, 30.0).intersect(viewport),
                        hit.clone(),
                    ));
                }
            }
        };

        // 1. 先向下滚轮滚动 192px（前 6 行已滚出可视区，`dropdown_hits` 不含前 6 行）。
        populate_frame(&mut app);
        assert!(app.pair_handle_wheel(400.0, 240.0, 192.0));
        assert_eq!(app.pair.modal_scroll, 192.0);
        populate_frame(&mut app);
        assert!(app.pair.dropdown_hits.len() < full_items.len());

        // 2. 按 `ArrowUp` 选中完整列表末项（索引 13：`branch-13`）并自动滚入视口，再按 `ArrowUp` 选中 `branch-12`，
        //    按 `Enter` 必须精准选中 `branch-12` 而非可见行偏移后的错误分支。
        assert!(app.pair_handle_logical_key(&Key::Named(NamedKey::ArrowUp)));
        assert_eq!(app.pair.dropdown_index, Some(13));
        assert!(
            app.pair.modal_scroll >= full_items[13].1 - viewport.h - 0.5,
            "末项应自动滚入视口，当前 modal_scroll = {}",
            app.pair.modal_scroll
        );
        populate_frame(&mut app);
        assert!(app.pair_handle_logical_key(&Key::Named(NamedKey::ArrowUp)));
        assert_eq!(app.pair.dropdown_index, Some(12));
        assert!(app.pair_handle_logical_key(&Key::Named(NamedKey::Enter)));
        assert_eq!(app.pair.modal, None);
        assert_eq!(
            app.pair.active_tab().unwrap().form.base_ref.as_deref(),
            Some("branch-12")
        );

        // 3. 在向下滚动状态下按 `ArrowDown` 选中首项（索引 0）应自动滚回顶部，`ArrowDown` + `Enter` 选中 `branch-01`。
        app.pair.modal = Some(PairModal::BaseBranchDropdown);
        app.pair.dropdown_index = None;
        app.pair.modal_scroll = 220.0;
        populate_frame(&mut app);
        assert!(app.pair_handle_logical_key(&Key::Named(NamedKey::ArrowDown)));
        assert_eq!(app.pair.dropdown_index, Some(0));
        assert_eq!(app.pair.modal_scroll, 0.0);
        populate_frame(&mut app);
        assert!(app.pair_handle_logical_key(&Key::Named(NamedKey::ArrowDown)));
        assert_eq!(app.pair.dropdown_index, Some(1));
        assert!(app.pair_handle_logical_key(&Key::Named(NamedKey::Enter)));
        assert_eq!(
            app.pair.active_tab().unwrap().form.base_ref.as_deref(),
            Some("branch-01")
        );
    }

    #[test]
    fn failed_start_in_repo_a_then_switch_to_repo_b_preserves_repo_b_selected_base() {
        let tmp = TempDirGuard::new("failed-start-switch");
        let repo_a = tmp.path().join("repo-a");
        let repo_b = tmp.path().join("repo-b");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&repo_b).unwrap();

        run_git(&repo_a, &["init", "-b", "main"]);
        fs::write(repo_a.join("a.txt"), "a\n").unwrap();
        run_git(&repo_a, &["add", "."]);
        run_git(&repo_a, &["commit", "-m", "init a"]);

        run_git(&repo_b, &["init", "-b", "trunk"]);
        fs::write(repo_b.join("b.txt"), "b1\n").unwrap();
        run_git(&repo_b, &["add", "."]);
        run_git(&repo_b, &["commit", "-m", "init b"]);
        run_git(&repo_b, &["checkout", "-b", "release/b-v2"]);
        fs::write(repo_b.join("b.txt"), "b2\n").unwrap();
        run_git(&repo_b, &["commit", "-am", "release b v2"]);
        run_git(&repo_b, &["checkout", "trunk"]);

        let config = winc_config::Config {
            git_enabled: Some(false),
            ..winc_config::Config::default()
        };
        let mut editor = winc_editor::Editor::default();
        editor.open_folder(&repo_a).expect("open repo A");
        let mut app = App::for_test(editor, config);
        let tab_id = app.pair_new_tab();

        // 1. 模拟在仓库 A 发起启动后失败：`original_repo_root` 必须被清零，不得粘滞到仓库 A。
        app.pair.active_tab_mut().unwrap().original_repo_root = Some(repo_a.clone());
        app.pair_apply_ui_message(PairUiMessage::Error {
            task_id: Some(tab_id),
            context: "start",
            message: "agent start failed".to_owned(),
        });
        assert_eq!(app.pair.active_tab().unwrap().original_repo_root, None);
        assert_eq!(
            app.pair.active_tab().unwrap().form.error.as_deref(),
            Some("agent start failed")
        );

        // 2. 即使草稿标签上残留旧 `original_repo_root`，Create 阶段也必须与启动路径一样解析实时仓库 B。
        app.pair.active_tab_mut().unwrap().original_repo_root = Some(repo_a);
        app.editor.open_folder(&repo_b).expect("switch to repo B");
        app.pair_on_repo_changed();
        assert_eq!(
            app.pair_current_repo_root().as_deref(),
            Some(repo_b.as_path())
        );

        // 3. 在仓库 B 打开「基于」下拉、加载并选择 `release/b-v2`，确认展示与提交基线均精确指向仓库 B 的分支。
        app.execute_pair_hit(PairHit::OpenBaseBranchDropdown, 0.0, 0.0);
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.pair.base_branches_loading && Instant::now() < deadline {
            app.pair_poll_events();
            thread::sleep(Duration::from_millis(20));
        }
        assert!(!app.pair.base_branches_loading);
        assert!(
            app.pair_base_branch_options()
                .options
                .iter()
                .any(|o| o.name == "release/b-v2")
        );

        app.execute_pair_hit(
            PairHit::SelectBaseBranch(Some("release/b-v2".to_owned())),
            0.0,
            0.0,
        );
        let tab = app.pair.active_tab().unwrap();
        assert_eq!(tab.form.base_ref.as_deref(), Some("release/b-v2"));
        assert_eq!(tab.form.base_ref_repo.as_deref(), Some(repo_b.as_path()));
        assert_eq!(
            App::resolved_form_base_ref(&tab.form, &repo_b).as_deref(),
            Some("release/b-v2")
        );
        assert_eq!(
            app.pair_repo_summary(),
            Some(("repo-b".to_owned(), "release/b-v2".to_owned()))
        );
    }
}
