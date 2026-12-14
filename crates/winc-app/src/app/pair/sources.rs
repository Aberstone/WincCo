//! 多来源需求加载器：支持「需求描述 + 本地文件/文档 + GitHub Issue」任意组合拼装。
//!
//! 所有外部 `gh` CLI 调用均运行在后台线程中，带无控制台窗口标志与有界超时，
//! 当 `gh` 未安装、未登录或当前仓库非 GitHub 仓库时返回友好的可展示错误文本，绝不阻塞主界面。

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use winc_config::Json;

/// 单份关联文件内联拼装到任务书的最大字节数（64 KiB），超出时保留前部并提示 Agent 直接读取完整路径。
pub(crate) const MAX_INLINE_FILE_BYTES: usize = 64 << 10;
/// `gh` 子进程最大允许执行时长。
const GH_COMMAND_TIMEOUT: Duration = Duration::from_secs(12);

/// 需求工作台的三个可组合来源标签页。
#[allow(
    dead_code,
    reason = "全部三种需求来源标签供即将接入的新版工作台视图切换"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequirementTab {
    /// 自由编写的多行需求描述。
    Description,
    /// 关联的本地设计文档、代码文件或需求说明。
    Files,
    /// 从当前仓库拉取或按编号检索的 GitHub Issue。
    Issue,
}

/// 已关联到本次结对任务的一份本地文件快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AttachedFile {
    /// 文件在磁盘上的绝对路径。
    pub(crate) path: PathBuf,
    /// 相对仓库根目录的紧凑展示路径（若在仓库外则显示文件名或完整路径）。
    pub(crate) rel_display: String,
    /// 文本总行数。
    pub(crate) line_count: usize,
    /// 原始文件大小（字节）。
    pub(crate) byte_len: usize,
    /// 供界面预览的 1–2 行紧凑摘录。
    pub(crate) preview: String,
    /// 供任务书内联的正文（超过 [`MAX_INLINE_FILE_BYTES`] 时按 UTF-8 字符边界截断）。
    pub(crate) content: String,
    /// 内容是否经过截断。
    pub(crate) truncated: bool,
}

/// GitHub 开放 Issue 列表中的单条摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitHubIssueSummary {
    /// Issue 编号。
    pub(crate) number: u64,
    /// 标题。
    pub(crate) title: String,
    /// 标签名称列表。
    pub(crate) labels: Vec<String>,
    /// 网页链接。
    pub(crate) url: String,
}

/// GitHub Issue 的单条评论摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitHubIssueComment {
    /// 评论作者登录名。
    pub(crate) author: String,
    /// 评论正文。
    pub(crate) body: String,
}

/// 完整的 GitHub Issue 详情，用于需求预览与最终任务书拼装。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitHubIssueDetail {
    /// Issue 编号。
    pub(crate) number: u64,
    /// 标题。
    pub(crate) title: String,
    /// 正文 Markdown。
    pub(crate) body: String,
    /// 标签列表。
    pub(crate) labels: Vec<String>,
    /// 网页链接。
    pub(crate) url: String,
    /// 评论列表。
    pub(crate) comments: Vec<GitHubIssueComment>,
}

/// 读取一份本地文本文件并构造 [`AttachedFile`] 快照。
///
/// 拒绝二进制文件（含 NUL 字节或非 UTF-8 编码），超过 [`MAX_INLINE_FILE_BYTES`] 时安全截断。
#[allow(
    clippy::disallowed_methods,
    reason = "需求关联文件由用户显式从本地磁盘选取读取"
)]
pub(crate) fn load_attached_file(
    path: &Path,
    repo_root: Option<&Path>,
) -> Result<AttachedFile, String> {
    let bytes = fs::read(path).map_err(|e| format!("读取文件 `{}` 失败：{e}", path.display()))?;
    if bytes.iter().take(8192).any(|&b| b == 0) {
        return Err(format!(
            "`{}` 是二进制文件，无法作为文本需求关联",
            path.display()
        ));
    }
    let full_text = String::from_utf8(bytes)
        .map_err(|_| format!("`{}` 不是有效的 UTF-8 文本文件", path.display()))?;
    let byte_len = full_text.len();
    let normalized = full_text.replace("\r\n", "\n");
    let line_count = if normalized.is_empty() {
        0
    } else {
        normalized.lines().count()
    };

    let preview = normalized
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(2)
        .collect::<Vec<_>>()
        .join(" · ");
    let preview = truncate_chars(&preview, 120);

    let (content, truncated) = if normalized.len() > MAX_INLINE_FILE_BYTES {
        let mut end = MAX_INLINE_FILE_BYTES;
        while end > 0 && !normalized.is_char_boundary(end) {
            end -= 1;
        }
        (normalized[..end].to_owned(), true)
    } else {
        (normalized, false)
    };

    let rel_display = repo_root
        .and_then(|root| path.strip_prefix(root).ok())
        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|| path.to_string_lossy().replace('\\', "/"));

    Ok(AttachedFile {
        path: path.to_path_buf(),
        rel_display,
        line_count,
        byte_len,
        preview,
        content,
        truncated,
    })
}

/// 规整用户输入的 GitHub Issue 引用（支持 `#123`、`123`、`owner/repo#123` 或完整 URL）。
#[must_use]
pub(crate) fn normalize_issue_reference(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(num) = trimmed.strip_prefix('#')
        && !num.is_empty()
        && num.chars().all(|c| c.is_ascii_digit())
    {
        return Some(num.to_owned());
    }
    if trimmed.chars().all(|c| c.is_ascii_digit()) {
        return Some(trimmed.to_owned());
    }
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        return Some(trimmed.to_owned());
    }
    // 支持 `owner/repo#123` 语法，转换为 `gh issue view` 原生接受的 URL 形式。
    if let Some((repo, num)) = trimmed.split_once('#')
        && repo.contains('/')
        && !num.is_empty()
        && num.chars().all(|c| c.is_ascii_digit())
    {
        return Some(format!("https://github.com/{repo}/issues/{num}"));
    }
    Some(trimmed.to_owned())
}

/// 根据 Issue 编号生成建议的本地特性分支名（`feat/issue-<n>`）。
#[must_use]
pub(crate) fn suggested_branch_for_issue(number: u64) -> String {
    format!("feat/issue-{number}")
}

/// 列出当前 GitHub 仓库最近 15 条开放 Issue（通过 `gh issue list`）。
pub(crate) fn list_github_issues(
    repo_root: &Path,
    env: &[(String, String)],
) -> Result<Vec<GitHubIssueSummary>, String> {
    let (ok, stdout, stderr) = run_gh(
        repo_root,
        &[
            "issue",
            "list",
            "--limit",
            "15",
            "--state",
            "open",
            "--json",
            "number,title,labels,url",
        ],
        env,
    )?;
    if !ok {
        return Err(friendly_gh_error(&stderr, &stdout));
    }
    parse_github_issue_list_json(&stdout)
}

/// 拉取指定 GitHub Issue 的完整正文与评论（通过 `gh issue view`）。
pub(crate) fn fetch_github_issue(
    repo_root: &Path,
    reference: &str,
    env: &[(String, String)],
) -> Result<GitHubIssueDetail, String> {
    let Some(target) = normalize_issue_reference(reference) else {
        return Err("请输入 Issue 编号（如 #123）、owner/repo#123 或完整链接".to_owned());
    };
    let (ok, stdout, stderr) = run_gh(
        repo_root,
        &[
            "issue",
            "view",
            &target,
            "--json",
            "number,title,body,labels,url,comments",
        ],
        env,
    )?;
    if !ok {
        return Err(friendly_gh_error(&stderr, &stdout));
    }
    parse_github_issue_detail_json(&stdout)
}

/// 解析 `gh issue list --json number,title,labels,url` 的标准输出。
pub(crate) fn parse_github_issue_list_json(raw: &str) -> Result<Vec<GitHubIssueSummary>, String> {
    let json =
        Json::parse(raw.trim()).ok_or_else(|| "无法解析 gh issue list 返回的 JSON".to_owned())?;
    let items = json
        .as_array()
        .ok_or_else(|| "gh issue list 返回格式不是 JSON 数组".to_owned())?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(number) = json_u64(item.get("number")) else {
            continue;
        };
        let title = item
            .get("title")
            .and_then(Json::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let url = item
            .get("url")
            .and_then(Json::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let labels = parse_labels(item.get("labels"));
        out.push(GitHubIssueSummary {
            number,
            title,
            labels,
            url,
        });
    }
    Ok(out)
}

/// 解析 `gh issue view --json number,title,body,labels,url,comments` 的标准输出。
pub(crate) fn parse_github_issue_detail_json(raw: &str) -> Result<GitHubIssueDetail, String> {
    let json =
        Json::parse(raw.trim()).ok_or_else(|| "无法解析 gh issue view 返回的 JSON".to_owned())?;
    let number = json_u64(json.get("number"))
        .ok_or_else(|| "gh issue view 返回结果缺少 number 字段".to_owned())?;
    let title = json
        .get("title")
        .and_then(Json::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let body = json
        .get("body")
        .and_then(Json::as_str)
        .unwrap_or("")
        .replace("\r\n", "\n");
    let url = json
        .get("url")
        .and_then(Json::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let labels = parse_labels(json.get("labels"));
    let comments = json
        .get("comments")
        .and_then(Json::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|c| {
                    let body = c.get("body").and_then(Json::as_str)?.trim();
                    if body.is_empty() {
                        return None;
                    }
                    let author = c
                        .get("author")
                        .and_then(|a| a.get("login"))
                        .and_then(Json::as_str)
                        .unwrap_or("unknown")
                        .to_owned();
                    Some(GitHubIssueComment {
                        author,
                        body: body.replace("\r\n", "\n"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(GitHubIssueDetail {
        number,
        title,
        body,
        labels,
        url,
        comments,
    })
}

/// 将用户填写的多行需求描述、已关联文件和选中的 GitHub Issue 组合拼装为一份结构化 Markdown 任务书。
///
/// 当三个来源均为空时返回 `None`。
#[must_use]
pub(crate) fn assemble_requirement_brief(
    description: &str,
    files: &[AttachedFile],
    issue: Option<&GitHubIssueDetail>,
) -> Option<String> {
    let desc = description.trim();
    if desc.is_empty() && files.is_empty() && issue.is_none() {
        return None;
    }

    let mut sections: Vec<String> = Vec::new();

    if !desc.is_empty() {
        sections.push(format!("## 需求描述\n\n{desc}"));
    }

    if let Some(issue) = issue {
        let mut s = format!("## GitHub Issue #{}: {}\n", issue.number, issue.title);
        if !issue.url.is_empty() {
            s.push_str(&format!("- 链接：{}\n", issue.url));
        }
        if !issue.labels.is_empty() {
            s.push_str(&format!("- 标签：{}\n", issue.labels.join(", ")));
        }
        let body = issue.body.trim();
        if !body.is_empty() {
            s.push_str("\n### Issue 正文\n\n");
            s.push_str(body);
            s.push('\n');
        }
        if !issue.comments.is_empty() {
            s.push_str("\n### 相关评论\n");
            for comment in issue.comments.iter().take(10) {
                s.push_str(&format!("\n**@{}**:\n{}\n", comment.author, comment.body));
            }
        }
        sections.push(s.trim_end().to_owned());
    }

    if !files.is_empty() {
        let mut s = String::from("## 关联参考文件\n");
        for file in files {
            s.push_str(&format!(
                "\n### `{}` ({} 行, {} 字节)\n",
                file.rel_display, file.line_count, file.byte_len
            ));
            s.push_str("````\n");
            s.push_str(file.content.trim_end_matches('\n'));
            s.push_str("\n````\n");
            if file.truncated {
                s.push_str(&format!(
                    "> 注：文件超过 64 KiB，仅内联前 64 KiB，请直接读取工作区路径 `{}` 查看完整内容。\n",
                    file.rel_display
                ));
            }
        }
        sections.push(s.trim_end().to_owned());
    }

    Some(sections.join("\n\n---\n\n"))
}

/// 在指定仓库目录下静默运行 `gh` 子进程（带登录 shell 环境变量、超时保护与无控制台窗口标志）。
fn run_gh(
    cwd: &Path,
    args: &[&str],
    env: &[(String, String)],
) -> Result<(bool, String, String), String> {
    let program = resolve_gh_binary(env);
    let mut cmd = Command::new(&program);
    cmd.current_dir(cwd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            "未检测到 GitHub CLI（gh），请先安装并登录 `gh auth login`".to_owned()
        } else {
            format!("启动 gh CLI 失败：{err}")
        }
    })?;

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
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if start.elapsed() >= GH_COMMAND_TIMEOUT {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(err) => {
                let _ = child.kill();
                return Err(format!("等待 gh CLI 退出失败：{err}"));
            }
        }
    };

    let stdout = String::from_utf8_lossy(&stdout_handle.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&stderr_handle.join().unwrap_or_default()).into_owned();
    let Some(status) = status else {
        return Err("调用 GitHub CLI（gh）超时，请检查网络或认证状态".to_owned());
    };
    Ok((status.success(), stdout, stderr))
}

/// 优先从登录 shell 的 `PATH` 解析 `gh` 可执行文件；macOS / Unix 找不到时回退检查常见安装目录。
#[allow(
    clippy::disallowed_methods,
    reason = "在本地 PATH 与标准安装目录探测本机 GitHub CLI（gh）可执行文件"
)]
fn resolve_gh_binary(env: &[(String, String)]) -> PathBuf {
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
    let names = ["gh.exe", "gh.cmd", "gh"];
    #[cfg(not(windows))]
    let names = ["gh"];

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
        let mut fallbacks = vec![
            PathBuf::from("/opt/homebrew/bin/gh"),
            PathBuf::from("/home/linuxbrew/.linuxbrew/bin/gh"),
            PathBuf::from("/usr/local/bin/gh"),
            PathBuf::from("/usr/bin/gh"),
            PathBuf::from("/snap/bin/gh"),
        ];
        if let Some(home) = env
            .iter()
            .rev()
            .find(|(k, _)| k == "HOME")
            .map(|(_, v)| v.clone())
            .or_else(|| std::env::var("HOME").ok())
            .filter(|s| !s.trim().is_empty())
        {
            fallbacks.insert(0, PathBuf::from(home).join(".local/bin/gh"));
        }
        for candidate in fallbacks {
            if is_executable_file(&candidate) {
                return candidate;
            }
        }
    }

    PathBuf::from("gh")
}

#[allow(
    clippy::disallowed_methods,
    reason = "检查本机 gh 可执行文件元数据与执行权限位"
)]
fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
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

fn friendly_gh_error(stderr: &str, stdout: &str) -> String {
    let raw = if !stderr.trim().is_empty() {
        stderr.trim()
    } else {
        stdout.trim()
    };
    let lower = raw.to_ascii_lowercase();
    if lower.contains("not logged into any github hosts") || lower.contains("gh auth login") {
        return "GitHub CLI 尚未登录，请在终端执行 `gh auth login`".to_owned();
    }
    if lower.contains("not a git repository") || lower.contains("no git remotes found") {
        return "当前目录不是带 GitHub 远程的 Git 仓库；可输入完整 Issue URL 或 owner/repo#123"
            .to_owned();
    }
    if raw.is_empty() {
        "调用 gh CLI 失败".to_owned()
    } else {
        truncate_chars(raw, 200)
    }
}

fn parse_labels(value: Option<&Json>) -> Vec<String> {
    value
        .and_then(Json::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    item.get("name")
                        .and_then(Json::as_str)
                        .or_else(|| item.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn json_u64(value: Option<&Json>) -> Option<u64> {
    match value? {
        Json::Number(n) if n.is_finite() && *n >= 0.0 => Some(*n as u64),
        _ => None,
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    #[test]
    fn normalizes_github_issue_references_and_branch_names() {
        assert_eq!(normalize_issue_reference("#123").as_deref(), Some("123"));
        assert_eq!(normalize_issue_reference("456").as_deref(), Some("456"));
        assert_eq!(
            normalize_issue_reference("Aberstone/WincCo#42").as_deref(),
            Some("https://github.com/Aberstone/WincCo/issues/42")
        );
        assert_eq!(
            normalize_issue_reference("https://github.com/Aberstone/WincCo/issues/7").as_deref(),
            Some("https://github.com/Aberstone/WincCo/issues/7")
        );
        assert_eq!(normalize_issue_reference("   "), None);
        assert_eq!(suggested_branch_for_issue(42), "feat/issue-42");
    }

    #[test]
    fn parses_github_issue_list_and_detail_json() {
        let list_json = r#"[
            {"number": 12, "title": "Fix SearchBox race", "labels": [{"name": "bug"}, {"name": "ui"}], "url": "https://github.com/org/repo/issues/12"},
            {"number": 15, "title": "Add pair workbench", "labels": [], "url": "https://github.com/org/repo/issues/15"}
        ]"#;
        let list = parse_github_issue_list_json(list_json).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].number, 12);
        assert_eq!(list[0].labels, vec!["bug", "ui"]);

        let detail_json = r#"{
            "number": 12,
            "title": "Fix SearchBox race",
            "body": "When typing a then ab rapidly, stale highlights win.",
            "labels": [{"name": "bug"}],
            "url": "https://github.com/org/repo/issues/12",
            "comments": [
                {"author": {"login": "alice"}, "body": "Repro confirmed on Windows."}
            ]
        }"#;
        let detail = parse_github_issue_detail_json(detail_json).unwrap();
        assert_eq!(detail.number, 12);
        assert_eq!(detail.comments.len(), 1);
        assert_eq!(detail.comments[0].author, "alice");
    }

    #[test]
    fn loads_attached_files_with_truncation_and_assembles_multi_source_brief() {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("winc-sources-test-{}-{n}", std::process::id()));
        let docs = root.join("docs");
        fs::create_dir_all(&docs).unwrap();

        let small_path = docs.join("spec.md");
        fs::write(&small_path, "# Spec\nLine 2\nLine 3\n").unwrap();
        let small = load_attached_file(&small_path, Some(&root)).unwrap();
        assert_eq!(small.rel_display, "docs/spec.md");
        assert_eq!(small.line_count, 3);
        assert!(!small.truncated);

        let huge_path = docs.join("huge.txt");
        fs::write(&huge_path, "a".repeat(MAX_INLINE_FILE_BYTES + 1024)).unwrap();
        let huge = load_attached_file(&huge_path, Some(&root)).unwrap();
        assert!(huge.truncated);
        assert_eq!(huge.content.len(), MAX_INLINE_FILE_BYTES);

        let issue = GitHubIssueDetail {
            number: 88,
            title: "Multi-source pair workbench".to_owned(),
            body: "Support description + files + GitHub issue.".to_owned(),
            labels: vec!["enhancement".to_owned()],
            url: "https://github.com/Aberstone/WincCo/issues/88".to_owned(),
            comments: vec![GitHubIssueComment {
                author: "bob".to_owned(),
                body: "Keep it composable.".to_owned(),
            }],
        };

        assert!(assemble_requirement_brief("   ", &[], None).is_none());

        let brief = assemble_requirement_brief("先补齐后端能力", &[small, huge], Some(&issue))
            .expect("组合任务书不应为空");
        assert!(brief.contains("## 需求描述"));
        assert!(brief.contains("先补齐后端能力"));
        assert!(brief.contains("## GitHub Issue #88: Multi-source pair workbench"));
        assert!(brief.contains("@bob"));
        assert!(brief.contains("docs/spec.md"));
        assert!(brief.contains("超过 64 KiB"));

        let _ = fs::remove_dir_all(&root);
    }
}
