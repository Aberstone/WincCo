//! 无回声实时三向文件同步引擎（`dev-worktree/`、`agent-a/`、`agent-b/`）。
//!
//! 负责将三目录之间的文件新建、修改与删除实时收敛到同一版本：
//! - 为每个已跟踪文本文件维护一份 [`CrdtDoc`]、各站点上次已知基线文本与 [`OpId`] 映射表，
//!   以及 `expected_writeback_hash`，确保引擎自身写回绝不会触发回声死循环；
//! - 自动保留文件原有换行风格（Windows 上的 `\r\n` 在进入 CRDT 时规范化为 `\n`，写回磁盘时还原
//!   为 `\r\n`）；
//! - 在写入前先扫描三方磁盘状态，所有并发编辑（含同行修改、重叠区间、整文件改写与并发新建）
//!   均通过确定性 RGA 序列 CRDT 自动无冲突合并收敛；并发修改与删除遵循 Modify-Wins 语义自动
//!   重现并收敛，全程无需人工介入处理合并冲突；
//! - 内置基于 `notify` 的实时文件系统监视器，同时支持显式触发 [`SyncEngine::sync_file_from`]
//!   与收尾一致性检查 [`SyncEngine::flush_and_check_converged`]。

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use ignore::WalkBuilder;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::crdt::{CrdtDoc, OpId, ReplicaSite, diff_to_ops, line_char_spans};
use crate::error::PairError;
use crate::sandbox::{
    PairSandbox, has_excluded_component, is_excluded_component, normalize_path_best_effort,
};
use crate::sync_guard::{
    DirIgnoreState, IgnoreCache, ReplicaEntry, classify_replica_entry,
    has_symlink_component_within, hash_bytes, is_binary_bytes, is_gitignore_path,
    is_walk_not_found, normalize_line_endings, read_file_optional_with_retry, read_file_with_retry,
    remove_file_with_retry, resolve_contained_dir, visible_ids_after_local_ops,
    write_file_with_retry,
};

/// 跟踪文件的磁盘换行风格。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileLineEnding {
    /// Unix 风格 `\n`。
    Lf,
    /// Windows 风格 `\r\n`。
    CrLf,
}

impl FileLineEnding {
    /// 根据原始字节内容检测换行风格。
    #[must_use]
    pub fn detect(raw: &[u8]) -> Self {
        if raw.windows(2).any(|w| w == b"\r\n") {
            Self::CrLf
        } else {
            Self::Lf
        }
    }

    /// 将规范化为 `\n` 的文档文本编码为对应换行风格的 UTF-8 字节串。
    #[must_use]
    pub fn encode(self, normalized: &str) -> Vec<u8> {
        match self {
            Self::Lf => normalized.as_bytes().to_vec(),
            Self::CrLf => {
                let mut out = String::with_capacity(normalized.len() + normalized.len() / 16);
                let mut prev_cr = false;
                for ch in normalized.chars() {
                    if ch == '\n' && !prev_cr {
                        out.push('\r');
                    }
                    out.push(ch);
                    prev_cr = ch == '\r';
                }
                out.into_bytes()
            }
        }
    }
}

/// 某个副本站点在合并后的 `dev-worktree` 文本坐标系中的编辑行范围与光标位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SiteEditSpan {
    /// 产生该编辑的副本站点。
    pub site: ReplicaSite,
    /// 合并后 `dev-worktree` 文本中的 1-based 光标位置 `(line, col)`。
    pub caret: (usize, usize),
    /// 合并后 `dev-worktree` 文本中的 1-based 活跃/编辑行范围 `(start_line, end_line)`（闭区间）。
    pub active_lines: (usize, usize),
}

/// 单次同步文件调用的结果分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncOutcome {
    /// 该文件与上次同步基线一致，无需任何写回。
    NoChange,
    /// 命中 `expected_writeback_hash`，确认为引擎自身写回触发的回声事件，已静默抑制。
    EchoSuppressed,
    /// 目标路径属于二进制文件、`.git` 或被忽略路径，已跳过。
    Skipped,
    /// 文件在三目录间通过 RGA CRDT 成功完成无冲突合并并写回收敛。
    Synced {
        /// 参与本次写回的副本站点列表。
        written_sites: Vec<ReplicaSite>,
        /// 各改动站点在合并后 `dev-worktree` 文本坐标系中的编辑范围与光标位置。
        edit_spans: Vec<SiteEditSpan>,
    },
    /// 文件删除已同步传播到其余副本。
    Deleted {
        /// 同步执行删除的副本站点列表。
        deleted_sites: Vec<ReplicaSite>,
    },
}

/// 单次实时监视器轮询批处理的聚合结果。
///
/// 即使个别路径的目录扫描或磁盘写回失败，引擎仍会继续处理批内其余路径并保留失败路径待重试，
/// 从而避免单个只读文件阻塞无关保存或结对智能体事件轮询。
#[derive(Debug, Default)]
pub struct WatcherPollBatch {
    /// 本轮成功完成处理或跳过的路径同步结果。
    pub outcomes: Vec<(PathBuf, SyncOutcome)>,
    /// 本轮目录扫描或磁盘写回期间遇到的错误（对应路径已自动留待下轮重试）。
    pub errors: Vec<PairError>,
}

/// 同步引擎的运行期观测计数，可用于诊断与测试验证零回声循环。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncMetrics {
    /// 成功抑制的自身写回回声次数。
    pub echo_suppressed_count: u64,
    /// 实际向磁盘执行写回的文件次数。
    pub writeback_count: u64,
}

/// 单个副本站点在某文件上的基线快照与回声防护状态。
#[derive(Debug, Clone)]
struct SiteBaseline {
    text: String,
    visible_ids: Vec<OpId>,
    raw_hash: u64,
    expected_writeback_hash: Option<u64>,
}

/// 单个受跟踪相对路径的三向 CRDT 同步状态。
#[derive(Debug, Clone)]
struct TrackedFile {
    doc: CrdtDoc,
    line_ending: FileLineEnding,
    /// 当前 `doc` 按 `line_ending` 编码后的字节哈希，用于判定是否仍有未写回全部副本的合并结果。
    doc_hash: u64,
    sites: [SiteBaseline; 3],
}

impl TrackedFile {
    fn from_initial(raw_bytes: &[u8]) -> Option<Self> {
        if is_binary_bytes(raw_bytes) {
            return None;
        }
        let raw_str = std::str::from_utf8(raw_bytes).ok()?;
        let line_ending = FileLineEnding::detect(raw_bytes);
        let normalized = normalize_line_endings(raw_str);
        let doc = CrdtDoc::from_text(&normalized, ReplicaSite::Dev);
        let visible_ids = doc.visible_ids();
        let raw_hash = hash_bytes(raw_bytes);

        let baseline = SiteBaseline {
            text: normalized,
            visible_ids,
            raw_hash,
            expected_writeback_hash: None,
        };

        Some(Self {
            doc,
            line_ending,
            doc_hash: raw_hash,
            sites: [baseline.clone(), baseline.clone(), baseline],
        })
    }

    fn site(&self, site: ReplicaSite) -> &SiteBaseline {
        &self.sites[site_index(site)]
    }

    fn site_mut(&mut self, site: ReplicaSite) -> &mut SiteBaseline {
        &mut self.sites[site_index(site)]
    }
}

/// 读取某站点当前磁盘文件后的状态分类。
#[derive(Debug)]
enum DiskSnapshot {
    Missing,
    Binary,
    Text {
        raw_hash: u64,
        normalized: String,
        line_ending: FileLineEnding,
    },
}

/// 监视器后台回调传递到轮询线程的增量信号。
#[derive(Debug, PartialEq, Eq)]
enum WatchSignal {
    /// 单个副本内发生变更的相对路径（可能是文件或目录）。
    Path { site: ReplicaSite, rel: PathBuf },
    /// 底层监视器报告队列溢出或需要全量重扫（例如 Linux `inotify` `IN_Q_OVERFLOW`）。
    RescanAll,
}

/// 基于 `notify` 的三目录实时文件监视器句柄。
struct LiveWatcher {
    watcher: RecommendedWatcher,
    rx: Receiver<WatchSignal>,
    /// 上轮因扫描或同步错误未能处理的信号，留待下次 `poll_watcher` 重试，避免丢弃已排空的事件。
    deferred: Vec<WatchSignal>,
}

/// 三向无回声 CRDT 文件同步引擎。
pub struct SyncEngine {
    roots: [PathBuf; 3],
    ignore_cache: IgnoreCache,
    /// 当基线仓库本身未包含根目录 `CO-SOUL.md` 时，将该文件视为按员工注入的隔离设定文件并排除同步。
    ignore_root_co_soul: bool,
    files: BTreeMap<PathBuf, TrackedFile>,
    /// 因 `.gitignore` 变更暂时退出活跃同步的已跟踪文件基线，重新纳入同步时复用以避免重复合并原文。
    suspended_files: BTreeMap<PathBuf, TrackedFile>,
    /// 经共享同步路径应用的 `.gitignore` 变更对应待对账子树根目录（供下次轮询立即扫描新纳入文件）。
    pending_gitignore_scopes: BTreeSet<PathBuf>,
    expected_deletions: HashMap<(ReplicaSite, PathBuf), bool>,
    metrics: SyncMetrics,
    watcher: Option<LiveWatcher>,
}

impl SyncEngine {
    /// 为给定的三目录 [`PairSandbox`] 初始化同步引擎，并扫描建立初始文件 CRDT 基线。
    ///
    /// # Errors
    ///
    /// 当读取 `dev-worktree/` 初始文件或解析 `.gitignore` 发生致命错误时返回 [`PairError`]。
    pub fn new(sandbox: &PairSandbox) -> Result<Self, PairError> {
        let roots = [
            normalize_path_best_effort(sandbox.dev_worktree()),
            normalize_path_best_effort(sandbox.agent_a_dir()),
            normalize_path_best_effort(sandbox.agent_b_dir()),
        ];
        let ignore_root_co_soul = !roots[0].join("CO-SOUL.md").exists();

        let mut engine = Self {
            roots,
            ignore_cache: IgnoreCache::default(),
            ignore_root_co_soul,
            files: BTreeMap::new(),
            suspended_files: BTreeMap::new(),
            pending_gitignore_scopes: BTreeSet::new(),
            expected_deletions: HashMap::new(),
            metrics: SyncMetrics::default(),
            watcher: None,
        };
        engine.scan_initial_files()?;
        Ok(engine)
    }

    /// 返回基线仓库是否原本就在根目录跟踪了 `CO-SOUL.md`。
    #[must_use]
    pub const fn repo_has_root_co_soul(&self) -> bool {
        !self.ignore_root_co_soul
    }

    /// 返回同步引擎的累计观测指标（回声抑制数、写回次数）。
    #[must_use]
    pub const fn metrics(&self) -> SyncMetrics {
        self.metrics
    }

    /// 返回当前已纳入三向 CRDT 跟踪的相对路径数量。
    #[must_use]
    pub fn tracked_file_count(&self) -> usize {
        self.files.len()
    }

    /// 启动覆盖三个副本目录的 `notify` 实时文件系统监视器。
    ///
    /// 若监视器已在运行，则直接返回 `Ok(())`。
    ///
    /// # Errors
    ///
    /// 当底层操作系统文件监视器初始化或注册目录失败时返回 [`PairError::WatchError`]。
    pub fn start_watcher(&mut self) -> Result<(), PairError> {
        if self.watcher.is_some() {
            return Ok(());
        }
        let (tx, rx) = mpsc::channel();
        let watch_roots = self.roots.clone();
        let ignore_root_co_soul = self.ignore_root_co_soul;

        let mut watcher = RecommendedWatcher::new(
            move |res: Result<Event, notify::Error>| {
                let Ok(event) = res else {
                    return;
                };
                if event.need_rescan() {
                    let _ = tx.send(WatchSignal::RescanAll);
                }
                if !matches!(
                    event.kind,
                    EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                ) {
                    return;
                }
                for path in event.paths {
                    for site in ReplicaSite::all() {
                        let root = &watch_roots[site_index(site)];
                        let stripped =
                            path.strip_prefix(root).map(Path::to_path_buf).or_else(|_| {
                                // macOS FSEvents 始终上报规范路径（如 `/private/var/...`），若调用方经由符号链接
                                // 注册或事件路径含未规范前缀，按最深已存在祖先规范化后再匹配。
                                let norm = normalize_path_best_effort(&path);
                                norm.strip_prefix(root).map(Path::to_path_buf)
                            });
                        if let Ok(rel) = stripped
                            && !rel.as_os_str().is_empty()
                            && !has_excluded_component(&rel)
                            && !(ignore_root_co_soul && is_root_co_soul(&rel))
                        {
                            let _ = tx.send(WatchSignal::Path { site, rel });
                            break;
                        }
                    }
                }
            },
            notify::Config::default().with_follow_symlinks(false),
        )
        .map_err(|e| PairError::WatchError(e.to_string()))?;

        for root in &self.roots {
            watcher.watch(root, RecursiveMode::Recursive).map_err(|e| {
                PairError::WatchError(format!("监视目录 `{}` 失败：{e}", root.display()))
            })?;
        }

        self.watcher = Some(LiveWatcher {
            watcher,
            rx,
            deferred: Vec::new(),
        });
        Ok(())
    }

    /// 在监视器报告队列溢出（`need_rescan`）后重新挂载三副本递归目录监视，补齐溢出窗口内漏挂的新建子目录 watch。
    fn restore_recursive_watches(&mut self) -> Result<(), PairError> {
        let Some(live) = self.watcher.as_mut() else {
            return Ok(());
        };
        for root in &self.roots {
            if fs::symlink_metadata(root).is_ok_and(|meta| meta.file_type().is_dir()) {
                live.watcher
                    .watch(root, RecursiveMode::Recursive)
                    .map_err(|e| {
                        PairError::WatchError(format!(
                            "恢复递归监视目录 `{}` 失败：{e}",
                            root.display()
                        ))
                    })?;
            }
        }
        Ok(())
    }

    /// 停止并释放文件系统监视器（Windows 清理沙盒前必须调用以释放目录句柄）。
    pub fn stop_watcher(&mut self) {
        self.watcher = None;
    }

    /// 返回当前是否正在运行实时文件系统监视器。
    #[must_use]
    pub const fn is_watcher_running(&self) -> bool {
        self.watcher.is_some()
    }

    /// 排空当前已到达的实时监视器事件并立即执行三向同步，同时返回成功结果与非致命错误。
    ///
    /// 与 [`Self::poll_watcher`] 不同，本方法在单路径扫描或写回失败时不会中止批内剩余路径，
    /// 而是将失败路径保留在重试队列中继续同步其余文件，供会话协调器在回报错误的同时继续轮询智能体。
    pub fn poll_watcher_batch(&mut self) -> WatcherPollBatch {
        let mut rescan_all = false;
        let mut raw_paths = Vec::new();
        if let Some(w) = self.watcher.as_mut() {
            let mut enqueue = |signal: WatchSignal| match signal {
                WatchSignal::Path { site, rel } => raw_paths.push((site, rel)),
                WatchSignal::RescanAll => rescan_all = true,
            };
            for signal in std::mem::take(&mut w.deferred) {
                enqueue(signal);
            }
            while let Ok(signal) = w.rx.try_recv() {
                enqueue(signal);
            }
        }

        // 本轮批处理开始时清空一次 `.gitignore` 缓存，随后批内所有事件与扫描复用同一编译结果。
        if rescan_all || !raw_paths.is_empty() || !self.pending_gitignore_scopes.is_empty() {
            self.refresh_ignore_rules();
        }

        let mut retry_signals = Vec::new();
        let mut worklist = VecDeque::new();
        let mut errors = Vec::new();

        if rescan_all {
            // 先恢复三副本递归 watch，避免队列溢出窗口内新建的子目录在后续会话中持续失聪，再执行全量对账。
            if let Err(err) = self.restore_recursive_watches() {
                errors.push(err);
                retry_signals.push(WatchSignal::RescanAll);
            } else {
                let mut candidates: BTreeSet<PathBuf> = self.files.keys().cloned().collect();
                for site in ReplicaSite::all() {
                    match self.discover_replica_files(site) {
                        Ok(paths) => candidates.extend(paths),
                        Err(err) => {
                            errors.push(err);
                            retry_signals.push(WatchSignal::RescanAll);
                        }
                    }
                }
                for rel in candidates {
                    let trigger = self.pick_dirty_site(&rel).unwrap_or(ReplicaSite::Dev);
                    worklist.push_back((trigger, rel));
                }
            }
        }

        for (site, rel) in raw_paths {
            let Ok(norm_rel) = normalize_rel_path(&rel) else {
                continue;
            };
            if self.is_ignored_rel_path_on_site(site, &norm_rel)
                || self.has_symlink_component_within(site, &norm_rel)
            {
                continue;
            }
            let abs = self.abs_path(site, &norm_rel);
            match fs::symlink_metadata(&abs) {
                Ok(meta) if meta.file_type().is_symlink() => continue,
                Ok(meta) if meta.file_type().is_dir() => {
                    let Some(contained_dir) = self.resolve_contained_dir(site, &norm_rel) else {
                        continue;
                    };
                    match self.discover_files_in_dir(site, &contained_dir) {
                        Ok(children) => {
                            worklist.extend(children.into_iter().map(|c| (site, c)));
                        }
                        Err(err) => {
                            errors.push(err);
                            retry_signals.push(WatchSignal::Path {
                                site,
                                rel: norm_rel.clone(),
                            });
                        }
                    }
                    for child_rel in self.tracked_descendants(&norm_rel) {
                        if !self.has_symlink_component_within(site, &child_rel)
                            && fs::symlink_metadata(self.abs_path(site, &child_rel)).is_err()
                        {
                            worklist.push_back((site, child_rel));
                        }
                    }
                }
                Ok(_) => worklist.push_back((site, norm_rel)),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    if self.files.contains_key(&norm_rel) {
                        worklist.push_back((site, norm_rel));
                    } else {
                        let removed_children = self.tracked_descendants(&norm_rel);
                        if !removed_children.is_empty() {
                            worklist.extend(removed_children.into_iter().map(|c| (site, c)));
                        } else if !self.is_dir_on_any_replica(&norm_rel) {
                            worklist.push_back((site, norm_rel));
                        }
                    }
                }
                Err(_) => continue,
            }
        }

        let mut seen = BTreeSet::new();
        while let Some(scope_dir) = self.pending_gitignore_scopes.pop_first() {
            self.enqueue_gitignore_scope_reconcile(
                &scope_dir,
                &mut worklist,
                &mut seen,
                &mut retry_signals,
                &mut errors,
            );
        }

        let mut outcomes = Vec::new();
        while let Some((site, rel)) = worklist.pop_front() {
            if !seen.insert((site, rel.clone())) {
                continue;
            }
            match self.sync_file_from(site, &rel) {
                Ok(outcome) => {
                    while let Some(scope_dir) = self.pending_gitignore_scopes.pop_first() {
                        self.enqueue_gitignore_scope_reconcile(
                            &scope_dir,
                            &mut worklist,
                            &mut seen,
                            &mut retry_signals,
                            &mut errors,
                        );
                    }
                    outcomes.push((rel, outcome));
                }
                Err(err) => {
                    retry_signals.push(WatchSignal::Path { site, rel });
                    errors.push(err);
                }
            }
        }

        if !retry_signals.is_empty() {
            self.stash_deferred_signals(retry_signals);
        }
        WatcherPollBatch { outcomes, errors }
    }

    /// 排空当前已到达的实时监视器事件并立即执行三向同步，返回每个已处理路径的结果。
    ///
    /// 批内单路径失败不会阻断同批其余路径同步，失败路径仍会保留待后续重试；若本批存在任何错误，
    /// 则返回首条 [`PairError`]。需要同时获取成功结果与错误时请调用 [`Self::poll_watcher_batch`]。
    ///
    /// # Errors
    ///
    /// 当读取、扫描或写回同步文件发生不可恢复的 I/O 错误时返回 [`PairError`]。
    pub fn poll_watcher(&mut self) -> Result<Vec<(PathBuf, SyncOutcome)>, PairError> {
        let batch = self.poll_watcher_batch();
        if let Some(err) = batch.errors.into_iter().next() {
            return Err(err);
        }
        Ok(batch.outcomes)
    }

    /// 当 `.gitignore` 规则变更或删除后，扫描受影响子树 `scope_dir` 并把新纳入且存在差异的文件加入批处理队列。
    fn enqueue_gitignore_scope_reconcile(
        &mut self,
        scope_dir: &Path,
        worklist: &mut VecDeque<(ReplicaSite, PathBuf)>,
        seen: &mut BTreeSet<(ReplicaSite, PathBuf)>,
        retry_signals: &mut Vec<WatchSignal>,
        errors: &mut Vec<PairError>,
    ) {
        self.suspend_ignored_tracked_files();
        let mut candidates = BTreeSet::new();

        for site in ReplicaSite::all() {
            let scan_res = if scope_dir.as_os_str().is_empty() {
                self.discover_replica_files(site)
            } else if let Some(contained) = self.resolve_contained_dir(site, scope_dir) {
                self.discover_files_in_dir(site, &contained)
            } else {
                continue;
            };
            match scan_res {
                Ok(paths) => candidates.extend(paths),
                Err(err) => {
                    errors.push(err);
                    if scope_dir.as_os_str().is_empty() {
                        retry_signals.push(WatchSignal::RescanAll);
                    } else {
                        retry_signals.push(WatchSignal::Path {
                            site,
                            rel: scope_dir.to_path_buf(),
                        });
                    }
                }
            }
        }

        let suspended_keys: Vec<PathBuf> = self.suspended_files.keys().cloned().collect();
        for rel in suspended_keys {
            let in_scope = scope_dir.as_os_str().is_empty() || rel.starts_with(scope_dir);
            if in_scope && !self.is_ignored_rel_path_on_site(ReplicaSite::Dev, &rel) {
                candidates.insert(rel);
            }
        }

        for cand in candidates {
            if let Some(trigger) = self.pick_dirty_site(&cand) {
                if !is_gitignore_path(&cand) {
                    seen.remove(&(trigger, cand.clone()));
                }
                worklist.push_back((trigger, cand));
            }
        }
    }

    /// 将尚未处理成功的监视器信号去重后放回重试队列，待下次 `poll_watcher` 继续处理。
    fn stash_deferred_signals(&mut self, signals: Vec<WatchSignal>) {
        if let Some(w) = self.watcher.as_mut() {
            for sig in signals {
                if !w.deferred.contains(&sig) {
                    w.deferred.push(sig);
                }
            }
        }
    }

    /// 将来自指定副本站点 `trigger_site` 的相对路径 `rel_path` 变动实时同步到其余两个副本。
    ///
    /// 在写回前会同步检查三方磁盘状态，因此即使多个副本在同步触发前已各自保存了并发改动
    /// （包括同行修改、重叠区间、整文件改写或并发修改与删除），都会由确定性 RGA CRDT 自动
    /// 无冲突合并（修改与删除采用 Modify-Wins 语义），并将收敛结果写回所有三份副本。
    ///
    /// # Errors
    ///
    /// 当 `rel_path` 越界（[`PairError::PathOutsideReplica`]）或磁盘读写重试后仍失败时返回 [`PairError`]。
    pub fn sync_file_from(
        &mut self,
        trigger_site: ReplicaSite,
        rel_path: &Path,
    ) -> Result<SyncOutcome, PairError> {
        let rel = normalize_rel_path(rel_path)?;
        if self.is_ignored_rel_path_on_site(trigger_site, &rel) {
            // 若原本受跟踪的文件因 `.gitignore` 变更而转为忽略，暂停活跃跟踪但保留共享基线，
            // 既不阻塞最终一致性校验，又可在后续取消忽略时无缝恢复增量同步。
            self.suspend_tracked_file(&rel);
            return Ok(SyncOutcome::Skipped);
        }

        // 若任一副本上目标路径存在类型冲突（符号链接、目录、FIFO/设备或祖先为普通文件），安全跳过读写。
        if ReplicaSite::all().into_iter().any(|site| {
            classify_replica_entry(&self.roots[site_index(site)], &rel) == ReplicaEntry::Conflict
        }) {
            return Ok(SyncOutcome::Skipped);
        }
        let trigger_abs = self.abs_path(trigger_site, &rel);

        // 检查是否为自身删除回声。
        if !trigger_abs.exists()
            && self
                .expected_deletions
                .remove(&(trigger_site, rel.clone()))
                .is_some()
        {
            self.metrics.echo_suppressed_count += 1;
            return Ok(SyncOutcome::EchoSuppressed);
        }

        // 若文件曾因 `.gitignore` 暂停跟踪而现已重新纳入，恢复上次共享基线后再做增量合并。
        if !self.files.contains_key(&rel)
            && let Some(mut restored) = self.suspended_files.remove(&rel)
        {
            for site in ReplicaSite::all() {
                restored.site_mut(site).expected_writeback_hash = None;
            }
            self.files.insert(rel.clone(), restored);
        }

        // 尚未跟踪的新文件处理分支。
        if !self.files.contains_key(&rel) {
            return self.sync_new_file(trigger_site, &rel);
        }

        // 在写回前读取三方当前磁盘快照，防止覆盖另一方尚未同步的并发修改。
        let snapshots = [
            read_disk_snapshot(&self.abs_path(ReplicaSite::Dev, &rel))?,
            read_disk_snapshot(&self.abs_path(ReplicaSite::AgentA, &rel))?,
            read_disk_snapshot(&self.abs_path(ReplicaSite::AgentB, &rel))?,
        ];

        // 任一站点变成了二进制文件则安全跳过。
        if snapshots.iter().any(|s| matches!(s, DiskSnapshot::Binary)) {
            return Ok(SyncOutcome::Skipped);
        }

        let mut modified_sites: Vec<(ReplicaSite, String, u64)> = Vec::new();
        let mut deleted_sites: Vec<ReplicaSite> = Vec::new();
        let mut trigger_was_echo = false;
        let mut has_pending_writeback = false;

        {
            let Some(tracked) = self.files.get_mut(&rel) else {
                return Ok(SyncOutcome::NoChange);
            };
            let doc_hash = tracked.doc_hash;

            for site in ReplicaSite::all() {
                let idx = site_index(site);
                let base = &mut tracked.sites[idx];
                match &snapshots[idx] {
                    DiskSnapshot::Missing => {
                        deleted_sites.push(site);
                        if base.raw_hash != doc_hash {
                            has_pending_writeback = true;
                        }
                    }
                    DiskSnapshot::Text {
                        raw_hash,
                        normalized,
                        ..
                    } => {
                        if base.expected_writeback_hash == Some(*raw_hash) {
                            base.expected_writeback_hash = None;
                            base.raw_hash = *raw_hash;
                            if site == trigger_site {
                                trigger_was_echo = true;
                            }
                            if *raw_hash != doc_hash {
                                has_pending_writeback = true;
                            }
                            continue;
                        }
                        if *raw_hash != base.raw_hash {
                            base.expected_writeback_hash = None;
                            modified_sites.push((site, normalized.clone(), *raw_hash));
                        } else if *raw_hash != doc_hash {
                            has_pending_writeback = true;
                        }
                    }
                    DiskSnapshot::Binary => {}
                }
            }
        }

        if modified_sites.is_empty() && deleted_sites.is_empty() && !has_pending_writeback {
            if trigger_was_echo {
                self.metrics.echo_suppressed_count += 1;
                return Ok(SyncOutcome::EchoSuppressed);
            }
            return Ok(SyncOutcome::NoChange);
        }

        // 仅当无人并发修改且不存在尚未落盘的合并结果时传播删除；否则遵循 Modify-Wins 语义
        // 自动合并并重新物化全部副本，全程零冲突。
        if !deleted_sites.is_empty() && modified_sites.is_empty() && !has_pending_writeback {
            return self.propagate_deletion(&rel, &deleted_sites);
        }

        // 将所有发生改动的站点相对各自基线生成的 CRDT 操作合入同一份 `CrdtDoc`，并立即推进
        // 已吸收改动的站点基线，确保后续写回失败重试时直接复用 `tracked.doc` 而不重复应用编辑。
        let (converged_text, converged_ids, encoded_bytes, raw_hash, edit_spans) = {
            let Some(tracked) = self.files.get_mut(&rel) else {
                return Ok(SyncOutcome::NoChange);
            };
            let mut spans = Vec::with_capacity(modified_sites.len());

            if !modified_sites.is_empty() {
                let all_identical = modified_sites.len() > 1
                    && modified_sites.windows(2).all(|w| {
                        w[0].1 == w[1].1
                            && tracked.site(w[0].0).raw_hash == tracked.site(w[1].0).raw_hash
                    });
                let base_clock = tracked.doc.clock();

                if all_identical {
                    let (first_site, ref agreed_text, _) = modified_sites[0];
                    let mut site_clock = base_clock;
                    let base = tracked.site(first_site);
                    let ops = diff_to_ops(
                        &base.text,
                        &base.visible_ids,
                        agreed_text,
                        first_site,
                        &mut site_clock,
                    );
                    let post_ids = visible_ids_after_local_ops(&base.visible_ids, &ops);
                    tracked.doc.apply_batch(ops.iter().copied());
                    for (site, text, disk_hash) in &modified_sites {
                        let site_base = tracked.site_mut(*site);
                        site_base.text = text.clone();
                        site_base.visible_ids = post_ids.clone();
                        site_base.raw_hash = *disk_hash;
                        site_base.expected_writeback_hash = None;
                    }
                    if let Some((caret, active_lines)) = tracked.doc.merged_span_for_ops(&ops) {
                        for (site, _, _) in &modified_sites {
                            spans.push(SiteEditSpan {
                                site: *site,
                                caret,
                                active_lines,
                            });
                        }
                    }
                } else {
                    let mut per_site_ops = Vec::with_capacity(modified_sites.len());
                    for (site, new_text, disk_hash) in &modified_sites {
                        let mut site_clock = base_clock;
                        let base = tracked.site(*site);
                        let ops = diff_to_ops(
                            &base.text,
                            &base.visible_ids,
                            new_text,
                            *site,
                            &mut site_clock,
                        );
                        let post_ids = visible_ids_after_local_ops(&base.visible_ids, &ops);
                        per_site_ops.push((*site, ops, new_text.clone(), post_ids, *disk_hash));
                    }
                    for (_, ops, _, _, _) in &per_site_ops {
                        tracked.doc.apply_batch(ops.iter().copied());
                    }
                    for (site, ops, text, post_ids, disk_hash) in &per_site_ops {
                        let site_base = tracked.site_mut(*site);
                        site_base.text = text.clone();
                        site_base.visible_ids = post_ids.clone();
                        site_base.raw_hash = *disk_hash;
                        site_base.expected_writeback_hash = None;
                        if let Some((caret, active_lines)) = tracked.doc.merged_span_for_ops(ops) {
                            spans.push(SiteEditSpan {
                                site: *site,
                                caret,
                                active_lines,
                            });
                        }
                    }
                }
            }

            let merged_text = tracked.doc.to_text();
            let merged_ids = tracked.doc.visible_ids();
            let encoded = tracked.line_ending.encode(&merged_text);
            let hash = hash_bytes(&encoded);
            tracked.doc_hash = hash;
            (merged_text, merged_ids, encoded, hash, spans)
        };

        let written_sites = self.write_converged_to_replicas(
            &rel,
            &snapshots,
            &converged_text,
            &converged_ids,
            &encoded_bytes,
            raw_hash,
        )?;
        if is_gitignore_path(&rel) {
            self.on_gitignore_changed(&rel);
        }

        Ok(SyncOutcome::Synced {
            written_sites,
            edit_spans,
        })
    }

    /// 排空全部待处理事件与未同步的磁盘改动，并校验三个副本目录是否完全一致收敛。
    ///
    /// 所有受跟踪与新增非忽略文本文件经 RGA CRDT 合并后，若三目录字节哈希完全一致且不存在
    /// 未解决的普通文件/目录/符号链接类型冲突，则返回 `Ok(true)`。
    ///
    /// # Errors
    ///
    /// 当扫描目录或读写文件失败时返回 [`PairError`]。
    pub fn flush_and_check_converged(&mut self) -> Result<bool, PairError> {
        self.flush_and_check_converged_with_dev_paths()
            .map(|(converged, _)| converged)
    }

    /// 排空全部待处理改动并校验三目录收敛，同时返回本次实际写入或删除 `dev-worktree/` 的相对路径列表。
    pub(crate) fn flush_and_check_converged_with_dev_paths(
        &mut self,
    ) -> Result<(bool, Vec<PathBuf>), PairError> {
        let mut synced_dev = Vec::new();
        let mut record_dev = |rel: &Path, outcome: &SyncOutcome| {
            let touched = match outcome {
                SyncOutcome::Synced { written_sites, .. } => {
                    written_sites.contains(&ReplicaSite::Dev)
                }
                SyncOutcome::Deleted { deleted_sites } => deleted_sites.contains(&ReplicaSite::Dev),
                SyncOutcome::NoChange | SyncOutcome::EchoSuppressed | SyncOutcome::Skipped => false,
            };
            if touched && !synced_dev.iter().any(|p| p == rel) {
                synced_dev.push(rel.to_path_buf());
            }
        };
        for (rel, outcome) in self.poll_watcher()? {
            record_dev(&rel, &outcome);
        }
        self.refresh_ignore_rules();

        // 收集所有已知跟踪文件与三目录中当前存在的非忽略文件，优先同步 `.gitignore` 以统一三方忽略规则。
        let mut candidates: BTreeSet<PathBuf> = self.files.keys().cloned().collect();
        for site in ReplicaSite::all() {
            for rel in self.discover_replica_files(site)? {
                candidates.insert(rel);
            }
        }

        let mut gitignore_synced = false;
        for rel in candidates.iter().filter(|rel| is_gitignore_path(rel)) {
            let trigger = self.pick_dirty_site(rel).unwrap_or(ReplicaSite::Dev);
            let outcome = self.sync_file_from(trigger, rel)?;
            record_dev(rel, &outcome);
            gitignore_synced = true;
        }
        if gitignore_synced {
            self.refresh_ignore_rules();
            for site in ReplicaSite::all() {
                for rel in self.discover_replica_files(site)? {
                    candidates.insert(rel);
                }
            }
        }
        let suspended_keys: Vec<PathBuf> = self.suspended_files.keys().cloned().collect();
        for rel in suspended_keys {
            if !self.is_ignored_rel_path_on_site(ReplicaSite::Dev, &rel) {
                candidates.insert(rel);
            }
        }
        self.suspend_ignored_tracked_files();

        for rel in &candidates {
            if is_gitignore_path(rel) {
                continue;
            }
            let trigger = self.pick_dirty_site(rel).unwrap_or(ReplicaSite::Dev);
            let outcome = self.sync_file_from(trigger, rel)?;
            record_dev(rel, &outcome);
        }
        self.suspend_ignored_tracked_files();
        self.pending_gitignore_scopes.clear();

        // 严格校验所有非忽略文件在三目录中的类型一致性、存在性与字节哈希完全相等。
        let mut final_paths: BTreeSet<PathBuf> = self.files.keys().cloned().collect();
        for site in ReplicaSite::all() {
            for rel in self.discover_replica_files(site)? {
                final_paths.insert(rel);
            }
        }

        for rel in final_paths {
            if self.is_ignored_rel_path_on_site(ReplicaSite::Dev, &rel) {
                continue;
            }
            let tracked = self.files.contains_key(&rel);
            let entries = [
                classify_replica_entry(&self.roots[0], &rel),
                classify_replica_entry(&self.roots[1], &rel),
                classify_replica_entry(&self.roots[2], &rel),
            ];
            let has_regular = entries.contains(&ReplicaEntry::RegularFile);
            let has_conflict = entries.contains(&ReplicaEntry::Conflict);
            let has_missing = entries.contains(&ReplicaEntry::Missing);

            // 普通文件与目录/符号链接/FIFO 等碰撞，或已跟踪文件变为非普通文件，均属未解决冲突，绝不误判为收敛。
            if has_conflict {
                if tracked || has_regular {
                    return Ok((false, synced_dev));
                }
                continue;
            }

            if has_missing {
                if tracked {
                    return Ok((false, synced_dev));
                }
                // 仅当全部已存在的普通文件均为未跟踪二进制文件时跳过；只要存在任一普通文本文件未收敛就返回 false。
                let mut any_text = false;
                for site in ReplicaSite::all() {
                    if entries[site_index(site)] == ReplicaEntry::RegularFile {
                        let bytes = read_file_with_retry(&self.abs_path(site, &rel))?;
                        if !is_binary_bytes(&bytes) {
                            any_text = true;
                            break;
                        }
                    }
                }
                if any_text {
                    return Ok((false, synced_dev));
                }
                continue;
            }

            let mut hashes = Vec::with_capacity(3);
            let mut skipped_binary = false;
            for site in ReplicaSite::all() {
                let bytes = read_file_with_retry(&self.abs_path(site, &rel))?;
                if is_binary_bytes(&bytes) && !tracked {
                    skipped_binary = true;
                    break;
                }
                hashes.push(hash_bytes(&bytes));
            }
            if skipped_binary {
                continue;
            }
            if !(hashes[0] == hashes[1] && hashes[1] == hashes[2]) {
                return Ok((false, synced_dev));
            }
        }

        Ok((true, synced_dev))
    }

    /// 扫描初始 `dev-worktree/` 文件建立三方一致基线。
    fn scan_initial_files(&mut self) -> Result<(), PairError> {
        let rel_paths = self.discover_replica_files(ReplicaSite::Dev)?;
        for rel in rel_paths {
            let abs = self.abs_path(ReplicaSite::Dev, &rel);
            let bytes = read_file_with_retry(&abs)?;
            if let Some(tracked) = TrackedFile::from_initial(&bytes) {
                self.files.insert(rel, tracked);
            }
        }
        Ok(())
    }

    /// 列出指定副本目录中所有非排除、非忽略的常规文件相对路径。
    fn discover_replica_files(&mut self, site: ReplicaSite) -> Result<Vec<PathBuf>, PairError> {
        let root = self.roots[site_index(site)].clone();
        self.discover_files_in_dir(site, &root)
    }

    /// 列出指定副本的某个目录子树 `dir` 中所有非排除、非忽略的常规文件（相对副本根路径）。
    ///
    /// 调用前严格校验 `dir` 不经过符号链接且规范路径落在该副本根目录之内，禁止遍历器跟随符号链接，
    /// 并经由 [`IgnoreCache`] 复用从副本根到目标目录（含祖先目录剪枝）的 `.gitignore` 规则。
    fn discover_files_in_dir(
        &mut self,
        site: ReplicaSite,
        dir: &Path,
    ) -> Result<Vec<PathBuf>, PairError> {
        let root = self.roots[site_index(site)].clone();
        let rel_dir = if dir == root {
            if !fs::symlink_metadata(&root).is_ok_and(|meta| meta.file_type().is_dir()) {
                return Ok(Vec::new());
            }
            PathBuf::new()
        } else {
            let Ok(rel) = dir.strip_prefix(&root) else {
                return Ok(Vec::new());
            };
            if resolve_contained_dir(&root, rel).is_none() {
                return Ok(Vec::new());
            }
            rel.to_path_buf()
        };

        // 若目标目录已被祖先 `.gitignore` 排除，直接剪枝返回，不再深入扫描或读取子目录 `.gitignore`。
        if !rel_dir.as_os_str().is_empty()
            && matches!(
                self.ignore_cache.state_for_dir(site, &root, &rel_dir),
                DirIgnoreState::Excluded
            )
        {
            return Ok(Vec::new());
        }

        let dir_owned = dir.to_path_buf();
        let walker = WalkBuilder::new(dir)
            .hidden(false)
            .follow_links(false)
            .git_ignore(true)
            .git_exclude(true)
            .git_global(false)
            .parents(false)
            .require_git(false)
            .filter_entry(move |entry| {
                if entry.path() == dir_owned {
                    return true;
                }
                if entry.path_is_symlink() {
                    return false;
                }
                !is_excluded_component(entry.file_name())
            })
            .build();

        let mut out = Vec::new();
        for entry in walker {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) if is_walk_not_found(&err) => continue,
                Err(err) => {
                    return Err(PairError::WatchError(format!("遍历副本目录失败：{err}")));
                }
            };
            if entry.path() == root || entry.path_is_symlink() {
                continue;
            }
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                continue;
            }
            let Ok(rel) = entry.path().strip_prefix(&root) else {
                continue;
            };
            let Ok(norm) = normalize_rel_path(rel) else {
                continue;
            };
            if self.is_ignored_rel_path_on_site(site, &norm)
                || has_symlink_component_within(&root, &norm)
            {
                continue;
            }
            out.push(norm);
        }
        Ok(out)
    }

    /// 利用 `BTreeMap` 按路径组件有序的特性，仅枚举位于 `dir_rel` 之下的受跟踪后代路径（`O(log N + K)`）。
    fn tracked_descendants(&self, dir_rel: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for (tracked, _) in self.files.range(dir_rel.to_path_buf()..) {
            if tracked == dir_rel {
                continue;
            }
            if tracked.starts_with(dir_rel) {
                out.push(tracked.clone());
            } else {
                break;
            }
        }
        out
    }

    /// 判断相对路径 `rel` 在任意副本站点上是否为真实目录。
    fn is_dir_on_any_replica(&self, rel: &Path) -> bool {
        ReplicaSite::all().into_iter().any(|site| {
            fs::symlink_metadata(self.abs_path(site, rel))
                .is_ok_and(|meta| meta.file_type().is_dir())
        })
    }

    /// 记录经共享同步路径应用的 `.gitignore` 变更：刷新规则缓存、挂起新忽略文件并登记待对账子树。
    fn on_gitignore_changed(&mut self, rel: &Path) {
        self.refresh_ignore_rules();
        self.suspend_ignored_tracked_files();
        let scope_dir = rel.parent().unwrap_or_else(|| Path::new("")).to_path_buf();
        self.pending_gitignore_scopes.insert(scope_dir);
    }

    /// 清空分层 `.gitignore` 规则缓存，使后续检查即时读取最新规则。
    fn refresh_ignore_rules(&mut self) {
        self.ignore_cache.clear();
    }

    /// 将单条已转为忽略的路径从活跃跟踪移入挂起基线表，保留共享基线以备取消忽略时恢复。
    fn suspend_tracked_file(&mut self, rel: &Path) {
        if let Some(tracked) = self.files.remove(rel) {
            self.suspended_files.insert(rel.to_path_buf(), tracked);
            for site in ReplicaSite::all() {
                self.expected_deletions.remove(&(site, rel.to_path_buf()));
            }
        }
    }

    /// 挂起所有因 `.gitignore` 变更而已转为忽略的已跟踪路径，保持活跃跟踪与最终校验一致。
    fn suspend_ignored_tracked_files(&mut self) {
        let tracked: Vec<PathBuf> = self.files.keys().cloned().collect();
        for rel in tracked {
            if self.is_ignored_rel_path_on_site(ReplicaSite::Dev, &rel) {
                self.suspend_tracked_file(&rel);
            }
        }
    }

    /// 判断相对路径在指定站点上是否属于结构排除项或命中完整分层 `.gitignore` 规则链。
    fn is_ignored_rel_path_on_site(&mut self, site: ReplicaSite, rel: &Path) -> bool {
        if self.is_structurally_excluded_rel_path(rel) {
            return true;
        }
        let root = self.roots[site_index(site)].clone();
        let abs = root.join(rel);
        let is_dir = fs::symlink_metadata(&abs).is_ok_and(|meta| meta.file_type().is_dir());
        self.ignore_cache.is_ignored(site, &root, rel, is_dir)
    }

    fn has_symlink_component_within(&self, site: ReplicaSite, rel: &Path) -> bool {
        has_symlink_component_within(&self.roots[site_index(site)], rel)
    }

    fn resolve_contained_dir(&self, site: ReplicaSite, rel: &Path) -> Option<PathBuf> {
        resolve_contained_dir(&self.roots[site_index(site)], rel)
    }

    /// 在三目录中挑出一个相对基线或待写回文档存在差异的站点（读取前严格校验为副本内真实普通文件）。
    fn pick_dirty_site(&self, rel: &Path) -> Option<ReplicaSite> {
        let tracked = self
            .files
            .get(rel)
            .or_else(|| self.suspended_files.get(rel));
        for site in ReplicaSite::all() {
            let root = &self.roots[site_index(site)];
            match classify_replica_entry(root, rel) {
                ReplicaEntry::Conflict => continue,
                ReplicaEntry::Missing => {
                    if tracked.is_some() {
                        return Some(site);
                    }
                }
                ReplicaEntry::RegularFile => match tracked {
                    Some(t) => {
                        let abs = self.abs_path(site, rel);
                        if let Ok(bytes) = read_file_with_retry(&abs) {
                            let h = hash_bytes(&bytes);
                            if h != t.site(site).raw_hash || h != t.doc_hash {
                                return Some(site);
                            }
                        }
                    }
                    None => return Some(site),
                },
            }
        }
        None
    }

    /// 处理尚未在 `files` 映射中的新文件同步。
    fn sync_new_file(
        &mut self,
        _trigger_site: ReplicaSite,
        rel: &Path,
    ) -> Result<SyncOutcome, PairError> {
        let snapshots = [
            read_disk_snapshot(&self.abs_path(ReplicaSite::Dev, rel))?,
            read_disk_snapshot(&self.abs_path(ReplicaSite::AgentA, rel))?,
            read_disk_snapshot(&self.abs_path(ReplicaSite::AgentB, rel))?,
        ];
        if snapshots.iter().any(|s| matches!(s, DiskSnapshot::Binary)) {
            return Ok(SyncOutcome::Skipped);
        }

        let mut present: Vec<(ReplicaSite, String, FileLineEnding, u64)> = Vec::new();
        for site in ReplicaSite::all() {
            if let DiskSnapshot::Text {
                raw_hash,
                normalized,
                line_ending,
            } = &snapshots[site_index(site)]
            {
                present.push((site, normalized.clone(), *line_ending, *raw_hash));
            }
        }
        if present.is_empty() {
            return Ok(SyncOutcome::NoChange);
        }

        // 从空 `CrdtDoc` 出发，通过 RGA CRDT 确定性收敛单个或多个站点的并发新建文件。
        let line_ending = present[0].2;
        let all_identical = present.len() == 1 || present.windows(2).all(|w| w[0].1 == w[1].1);

        let mut doc = CrdtDoc::from_text("", ReplicaSite::Dev);
        let mut edit_spans = Vec::with_capacity(present.len());
        let mut ingested_sites: [Option<(String, Vec<OpId>, u64)>; 3] = [None, None, None];

        if all_identical {
            let (first_site, ref normalized, _, _) = present[0];
            let mut site_clock = 0u64;
            let ops = diff_to_ops("", &[], normalized, first_site, &mut site_clock);
            let post_ids = visible_ids_after_local_ops(&[], &ops);
            doc.apply_batch(ops.iter().copied());
            let span_coords = doc.merged_span_for_ops(&ops);
            for (site, text, _, disk_hash) in &present {
                ingested_sites[site_index(*site)] =
                    Some((text.clone(), post_ids.clone(), *disk_hash));
                if let Some((caret, active_lines)) = span_coords {
                    edit_spans.push(SiteEditSpan {
                        site: *site,
                        caret,
                        active_lines,
                    });
                } else {
                    edit_spans.push(new_file_span(*site, normalized));
                }
            }
        } else {
            let mut per_site_ops = Vec::with_capacity(present.len());
            for (site, new_text, _, disk_hash) in &present {
                let mut site_clock = 0u64;
                let ops = diff_to_ops("", &[], new_text, *site, &mut site_clock);
                let post_ids = visible_ids_after_local_ops(&[], &ops);
                ingested_sites[site_index(*site)] = Some((new_text.clone(), post_ids, *disk_hash));
                per_site_ops.push((*site, ops));
            }
            for (_, ops) in &per_site_ops {
                doc.apply_batch(ops.iter().copied());
            }
            for (site, ops) in &per_site_ops {
                if let Some((caret, active_lines)) = doc.merged_span_for_ops(ops) {
                    edit_spans.push(SiteEditSpan {
                        site: *site,
                        caret,
                        active_lines,
                    });
                }
            }
        }

        let converged_text = doc.to_text();
        let visible_ids = doc.visible_ids();
        let encoded = line_ending.encode(&converged_text);
        let raw_hash = hash_bytes(&encoded);
        let missing_sentinel_hash = raw_hash.wrapping_add(1);

        let make_site_baseline = |slot: Option<(String, Vec<OpId>, u64)>| match slot {
            Some((text, ids, disk_hash)) => SiteBaseline {
                text,
                visible_ids: ids,
                raw_hash: disk_hash,
                expected_writeback_hash: None,
            },
            None => SiteBaseline {
                text: String::new(),
                visible_ids: Vec::new(),
                raw_hash: missing_sentinel_hash,
                expected_writeback_hash: None,
            },
        };
        let [s0, s1, s2] = ingested_sites;
        self.files.insert(
            rel.to_path_buf(),
            TrackedFile {
                doc,
                line_ending,
                doc_hash: raw_hash,
                sites: [
                    make_site_baseline(s0),
                    make_site_baseline(s1),
                    make_site_baseline(s2),
                ],
            },
        );

        let written_sites = self.write_converged_to_replicas(
            rel,
            &snapshots,
            &converged_text,
            &visible_ids,
            &encoded,
            raw_hash,
        )?;
        if is_gitignore_path(rel) {
            self.on_gitignore_changed(rel);
        }
        Ok(SyncOutcome::Synced {
            written_sites,
            edit_spans,
        })
    }

    /// 传播文件删除到其余仍存在该文件的副本站点。
    fn propagate_deletion(
        &mut self,
        rel: &Path,
        already_deleted: &[ReplicaSite],
    ) -> Result<SyncOutcome, PairError> {
        let mut deleted_sites = Vec::new();
        for site in ReplicaSite::all() {
            if already_deleted.contains(&site) {
                continue;
            }
            let abs = self.abs_path(site, rel);
            if abs.exists() {
                remove_file_with_retry(&abs)?;
                self.expected_deletions
                    .insert((site, rel.to_path_buf()), true);
                deleted_sites.push(site);
            }
        }
        self.files.remove(rel);
        self.suspended_files.remove(rel);
        if is_gitignore_path(rel) {
            self.on_gitignore_changed(rel);
        }
        Ok(SyncOutcome::Deleted { deleted_sites })
    }

    /// 将已收敛的文本写回与目标字节哈希不一致的副本站点，并更新三方基线。
    fn write_converged_to_replicas(
        &mut self,
        rel: &Path,
        snapshots: &[DiskSnapshot; 3],
        converged_text: &str,
        converged_ids: &[OpId],
        encoded_bytes: &[u8],
        raw_hash: u64,
    ) -> Result<Vec<ReplicaSite>, PairError> {
        let mut written_sites = Vec::new();
        for site in ReplicaSite::all() {
            let idx = site_index(site);
            let already_matches = matches!(
                &snapshots[idx],
                DiskSnapshot::Text {
                    raw_hash: cur_hash,
                    ..
                } if *cur_hash == raw_hash
            );
            let abs = self.abs_path(site, rel);
            if !already_matches {
                write_file_with_retry(&abs, encoded_bytes)?;
                self.metrics.writeback_count += 1;
                self.expected_deletions.remove(&(site, rel.to_path_buf()));
                written_sites.push(site);
            }

            if let Some(tracked) = self.files.get_mut(rel) {
                let base = tracked.site_mut(site);
                base.text = converged_text.to_owned();
                base.visible_ids = converged_ids.to_vec();
                base.raw_hash = raw_hash;
                base.expected_writeback_hash = (!already_matches).then_some(raw_hash);
            }
        }
        Ok(written_sites)
    }

    /// 判断相对路径是否属于结构排除组件或按员工注入的 `CO-SOUL.md`（不含 `.gitignore` 规则）。
    fn is_structurally_excluded_rel_path(&self, rel: &Path) -> bool {
        rel.as_os_str().is_empty()
            || has_excluded_component(rel)
            || (self.ignore_root_co_soul && is_root_co_soul(rel))
    }

    /// 拼接指定站点与相对路径的绝对磁盘路径。
    fn abs_path(&self, site: ReplicaSite, rel: &Path) -> PathBuf {
        self.roots[site_index(site)].join(rel)
    }
}

/// 判断规范化后的相对路径是否为仓库根目录下的 `CO-SOUL.md`（不区分大小写以兼容 Windows NTFS）。
fn is_root_co_soul(rel: &Path) -> bool {
    let mut components = rel.components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(name)), None)
            if name.to_str().is_some_and(|s| s.eq_ignore_ascii_case("CO-SOUL.md"))
    )
}

/// 为新创建的整个文件构造默认编辑范围与末尾光标位置。
fn new_file_span(site: ReplicaSite, normalized: &str) -> SiteEditSpan {
    let spans = line_char_spans(normalized);
    if spans.is_empty() {
        return SiteEditSpan {
            site,
            caret: (1, 1),
            active_lines: (1, 1),
        };
    }
    let end_line = spans.len();
    let last_line_text = normalized.lines().last().unwrap_or("");
    let caret_col = last_line_text.chars().count() + 1;
    SiteEditSpan {
        site,
        caret: (end_line, caret_col),
        active_lines: (1, end_line),
    }
}

/// 将 `ReplicaSite` 转换为固定数组下标 `0..3`。
const fn site_index(site: ReplicaSite) -> usize {
    match site {
        ReplicaSite::Dev => 0,
        ReplicaSite::AgentA => 1,
        ReplicaSite::AgentB => 2,
    }
}

/// 校验并规范化相对路径，拒绝绝对路径和包含 `..` 的越界路径。
pub(crate) fn normalize_rel_path(path: &Path) -> Result<PathBuf, PairError> {
    if path.is_absolute() {
        return Err(PairError::PathOutsideReplica(path.to_path_buf()));
    }
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(part) => out.push(part),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(PairError::PathOutsideReplica(path.to_path_buf()));
            }
        }
    }
    Ok(out)
}

/// 读取文件磁盘快照并分类（不存在 / 二进制 / UTF-8 文本）。
fn read_disk_snapshot(path: &Path) -> Result<DiskSnapshot, PairError> {
    match read_file_optional_with_retry(path)? {
        None => Ok(DiskSnapshot::Missing),
        Some(bytes) => {
            if is_binary_bytes(&bytes) {
                return Ok(DiskSnapshot::Binary);
            }
            let Ok(text) = std::str::from_utf8(&bytes) else {
                return Ok(DiskSnapshot::Binary);
            };
            let line_ending = FileLineEnding::detect(&bytes);
            let raw_hash = hash_bytes(&bytes);
            let normalized = normalize_line_endings(text);
            Ok(DiskSnapshot::Text {
                raw_hash,
                normalized,
                line_ending,
            })
        }
    }
}
