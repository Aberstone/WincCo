//! 无回声实时三向文件同步引擎（`dev-worktree/`、`agent-a/`、`agent-b/`）。
//!
//! 负责将三目录之间的文件新建、修改与删除实时收敛到同一版本：
//! - 为每个已跟踪文本文件维护一份 [`CrdtDoc`]、各站点上次已知基线文本与 [`OpId`] 映射表，
//!   以及 `expected_writeback_hash`，确保引擎自身写回绝不会触发回声死循环；
//! - 自动保留文件原有换行风格（Windows 上的 `\r\n` 在进入 CRDT 时规范化为 `\n`，写回磁盘时还原
//!   为 `\r\n`）；
//! - 在写入前先扫描三方磁盘状态，并发编辑互不重叠的区域由 CRDT 自动无损合并；若两方并发覆写
//!   重叠区间或整文件覆写导致基线歧义，则发出 [`SyncConflict`] 保留双方代码而非静默覆盖；
//! - 内置基于 `notify` 的实时文件系统监视器，同时支持显式触发 [`SyncEngine::sync_file_from`]
//!   与收尾一致性检查 [`SyncEngine::flush_and_check_converged`]。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use ignore::WalkBuilder;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use winc_core::diff::line_hunks;
use winc_core::hash::Fnv;

use crate::crdt::{CrdtDoc, OpId, ReplicaSite, diff_to_ops, line_char_spans};
use crate::error::PairError;
use crate::sandbox::{PairSandbox, has_excluded_component, is_excluded_component};

/// 二进制文件嗅探时最多检查的前缀字节数（8 KiB）。
const BINARY_PROBE_BYTES: usize = 8192;

/// Windows 文件共享锁冲突错误码（`ERROR_SHARING_VIOLATION`）。
const WIN_ERROR_SHARING_VIOLATION: i32 = 32;
/// Windows 文件区域锁冲突错误码（`ERROR_LOCK_VIOLATION`）。
const WIN_ERROR_LOCK_VIOLATION: i32 = 33;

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

/// 并发修改基线歧义或重叠覆写时发出的同步冲突报告。
///
/// 冲突触发时引擎不会静默覆写任何一方的磁盘内容，而是完整保留基线、双方文本与参考合并预览，
/// 供编辑器向用户展示差异并调用 [`SyncEngine::resolve_conflict`] 完成裁决。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncConflict {
    /// 发生冲突的文件相对路径（统一使用正斜杠或相对路径表示）。
    pub rel_path: PathBuf,
    /// 冲突发生前的共同基线文本（规范化 `\n`）。
    pub base_text: String,
    /// 冲突第一侧站点。
    pub side_a_site: ReplicaSite,
    /// 第一侧站点的最新文本。
    pub side_a_text: String,
    /// 冲突第二侧站点。
    pub side_b_site: ReplicaSite,
    /// 第二侧站点的最新文本。
    pub side_b_text: String,
    /// 试探性 CRDT 合并预览文本（仅供参考，不会自动写回覆盖双方文件）。
    pub merged_preview: String,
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
    /// 文件在三目录间成功完成合并并写回收敛。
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
    /// 检测到并发重叠覆写或整文件覆写歧义，发出冲突并保留双方原文。
    Conflict(SyncConflict),
}

/// 同步引擎的运行期观测计数，可用于诊断与测试验证零回声循环。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncMetrics {
    /// 成功抑制的自身写回回声次数。
    pub echo_suppressed_count: u64,
    /// 实际向磁盘执行写回的文件次数。
    pub writeback_count: u64,
    /// 触发冲突保留双方的次数。
    pub conflict_count: u64,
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

/// 基于 `notify` 的三目录实时文件监视器句柄。
struct LiveWatcher {
    _watcher: RecommendedWatcher,
    rx: Receiver<(ReplicaSite, PathBuf)>,
}

/// 三向无回声 CRDT 文件同步引擎。
pub struct SyncEngine {
    roots: [PathBuf; 3],
    gitignore: Option<Gitignore>,
    /// 当基线仓库本身未包含根目录 `CO-SOUL.md` 时，将该文件视为按员工注入的隔离设定文件并排除同步。
    ignore_root_co_soul: bool,
    files: BTreeMap<PathBuf, TrackedFile>,
    pending_conflicts: BTreeMap<PathBuf, SyncConflict>,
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
            sandbox.dev_worktree().to_path_buf(),
            sandbox.agent_a_dir().to_path_buf(),
            sandbox.agent_b_dir().to_path_buf(),
        ];
        let gitignore = build_gitignore(&roots[0]);
        let ignore_root_co_soul = !roots[0].join("CO-SOUL.md").exists();

        let mut engine = Self {
            roots,
            gitignore,
            ignore_root_co_soul,
            files: BTreeMap::new(),
            pending_conflicts: BTreeMap::new(),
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

    /// 返回同步引擎的累计观测指标（回声抑制数、写回次数、冲突次数）。
    #[must_use]
    pub const fn metrics(&self) -> SyncMetrics {
        self.metrics
    }

    /// 返回当前已纳入三向 CRDT 跟踪的相对路径数量。
    #[must_use]
    pub fn tracked_file_count(&self) -> usize {
        self.files.len()
    }

    /// 返回所有当前尚未解决的同步冲突快照列表。
    #[must_use]
    pub fn conflicts(&self) -> Vec<SyncConflict> {
        self.pending_conflicts.values().cloned().collect()
    }

    /// 返回某个相对路径当前是否存在未解决冲突。
    #[must_use]
    pub fn conflict_for(&self, rel_path: &Path) -> Option<&SyncConflict> {
        let norm = normalize_rel_path(rel_path).ok()?;
        self.pending_conflicts.get(&norm)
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

        let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
            let Ok(event) = res else {
                return;
            };
            if !matches!(
                event.kind,
                EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
            ) {
                return;
            }
            for path in event.paths {
                for site in ReplicaSite::all() {
                    let root = &watch_roots[site_index(site)];
                    if let Ok(rel) = path.strip_prefix(root)
                        && !rel.as_os_str().is_empty()
                        && !has_excluded_component(rel)
                        && !(ignore_root_co_soul && is_root_co_soul(rel))
                    {
                        let _ = tx.send((site, rel.to_path_buf()));
                        break;
                    }
                }
            }
        })
        .map_err(|e| PairError::WatchError(e.to_string()))?;

        for root in &self.roots {
            watcher.watch(root, RecursiveMode::Recursive).map_err(|e| {
                PairError::WatchError(format!("监视目录 `{}` 失败：{e}", root.display()))
            })?;
        }

        self.watcher = Some(LiveWatcher {
            _watcher: watcher,
            rx,
        });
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

    /// 排空当前已到达的实时监视器事件并立即执行三向同步，返回每个已处理路径的结果。
    ///
    /// # Errors
    ///
    /// 当读取或写回同步文件发生不可恢复的 I/O 错误时返回 [`PairError`]。
    pub fn poll_watcher(&mut self) -> Result<Vec<(PathBuf, SyncOutcome)>, PairError> {
        let mut pending_events = Vec::new();
        if let Some(w) = &self.watcher {
            while let Ok(item) = w.rx.try_recv() {
                pending_events.push(item);
            }
        }
        let mut seen = BTreeSet::new();
        let mut outcomes = Vec::new();
        for (site, rel) in pending_events {
            if seen.insert((site, rel.clone())) {
                let outcome = self.sync_file_from(site, &rel)?;
                outcomes.push((rel, outcome));
            }
        }
        Ok(outcomes)
    }

    /// 将来自指定副本站点 `trigger_site` 的相对路径 `rel_path` 变动实时同步到其余两个副本。
    ///
    /// 在写回前会同步检查三方磁盘状态，因此即使多个副本在同步触发前已各自保存了并发改动，
    /// 也不会相互覆盖；互不冲突的改动由 CRDT 无损合并，存在基线歧义的重叠/整文件覆写则会
    /// 发出 [`SyncOutcome::Conflict`]。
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
        if self.is_ignored_rel_path(&rel) {
            return Ok(SyncOutcome::Skipped);
        }

        // 若目标只是目录创建/修改事件（例如 `notify` 对目录本身上报事件），跳过。
        let trigger_abs = self.abs_path(trigger_site, &rel);
        if trigger_abs.is_dir() {
            return Ok(SyncOutcome::Skipped);
        }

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

        // 尚未跟踪的新文件处理分支。
        if !self.files.contains_key(&rel) {
            return self.sync_new_file(trigger_site, &rel);
        }

        // 若该文件已处于冲突状态且尚未裁决，先不强行覆盖双方内容。
        if let Some(existing_conflict) = self.pending_conflicts.get(&rel) {
            return Ok(SyncOutcome::Conflict(existing_conflict.clone()));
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

        let mut modified_sites: Vec<(ReplicaSite, String)> = Vec::new();
        let mut deleted_sites: Vec<ReplicaSite> = Vec::new();
        let mut trigger_was_echo = false;

        {
            let Some(tracked) = self.files.get_mut(&rel) else {
                return Ok(SyncOutcome::NoChange);
            };

            for site in ReplicaSite::all() {
                let idx = site_index(site);
                let base = &mut tracked.sites[idx];
                match &snapshots[idx] {
                    DiskSnapshot::Missing => {
                        deleted_sites.push(site);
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
                            continue;
                        }
                        if *raw_hash != base.raw_hash {
                            base.expected_writeback_hash = None;
                            modified_sites.push((site, normalized.clone()));
                        }
                    }
                    DiskSnapshot::Binary => {}
                }
            }
        }

        if modified_sites.is_empty() && deleted_sites.is_empty() {
            if trigger_was_echo {
                self.metrics.echo_suppressed_count += 1;
                return Ok(SyncOutcome::EchoSuppressed);
            }
            return Ok(SyncOutcome::NoChange);
        }

        // 处理删除场景：若同时有人修改、有人删除 -> 发出冲突保留修改方内容。
        if !deleted_sites.is_empty() {
            if let Some((mod_site, mod_text)) = modified_sites.first() {
                let base_text = self.files[&rel].doc.to_text();
                let del_site = deleted_sites[0];
                let conflict = SyncConflict {
                    rel_path: rel.clone(),
                    base_text,
                    side_a_site: *mod_site,
                    side_a_text: mod_text.clone(),
                    side_b_site: del_site,
                    side_b_text: String::new(),
                    merged_preview: mod_text.clone(),
                };
                self.metrics.conflict_count += 1;
                self.pending_conflicts.insert(rel, conflict.clone());
                return Ok(SyncOutcome::Conflict(conflict));
            }
            return self.propagate_deletion(&rel, &deleted_sites);
        }

        // 所有改动站点写出的文本完全相同，直接收敛而无冲突。
        if modified_sites.len() > 1 && modified_sites.windows(2).all(|w| w[0].1 == w[1].1) {
            let (first_site, agreed_text) = modified_sites.remove(0);
            return self.apply_single_site_edit(&rel, first_site, &agreed_text);
        }

        // 检测并发重叠覆写或整文件覆写歧义。
        if modified_sites.len() >= 2
            && let Some(conflict) = self.detect_concurrent_conflict(&rel, &modified_sites)
        {
            self.metrics.conflict_count += 1;
            self.pending_conflicts.insert(rel, conflict.clone());
            return Ok(SyncOutcome::Conflict(conflict));
        }

        // 将所有发生改动的站点相对各自基线生成的 CRDT 操作合入同一份 `CrdtDoc`，
        // 并在合并完成后于最终 `dev-worktree` 文本坐标系中计算各站点的精确编辑行范围与光标位置。
        let (converged_text, converged_ids, encoded_bytes, raw_hash, edit_spans) = {
            let Some(tracked) = self.files.get_mut(&rel) else {
                return Ok(SyncOutcome::NoChange);
            };
            let mut clock = tracked.doc.clock();
            let mut per_site_ops = Vec::with_capacity(modified_sites.len());
            for (site, new_text) in &modified_sites {
                let base = tracked.site(*site);
                let ops = diff_to_ops(&base.text, &base.visible_ids, new_text, *site, &mut clock);
                per_site_ops.push((*site, ops));
            }
            for (_, ops) in &per_site_ops {
                tracked.doc.apply_batch(ops.iter().copied());
            }
            let mut spans = Vec::with_capacity(per_site_ops.len());
            for (site, ops) in &per_site_ops {
                if let Some((caret, active_lines)) = tracked.doc.merged_span_for_ops(ops) {
                    spans.push(SiteEditSpan {
                        site: *site,
                        caret,
                        active_lines,
                    });
                }
            }
            let merged_text = tracked.doc.to_text();
            let merged_ids = tracked.doc.visible_ids();
            let encoded = tracked.line_ending.encode(&merged_text);
            let hash = hash_bytes(&encoded);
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

        Ok(SyncOutcome::Synced {
            written_sites,
            edit_spans,
        })
    }

    /// 手动裁决指定文件的 [`SyncConflict`]，以 `resolved_text` 覆盖收敛全部三个副本目录。
    ///
    /// # Errors
    ///
    /// 当 `rel_path` 越界或写回任意副本失败时返回 [`PairError`]。
    pub fn resolve_conflict(
        &mut self,
        rel_path: &Path,
        resolved_text: &str,
    ) -> Result<(), PairError> {
        let rel = normalize_rel_path(rel_path)?;
        let line_ending = self
            .files
            .get(&rel)
            .map_or(FileLineEnding::Lf, |t| t.line_ending);
        let normalized = normalize_line_endings(resolved_text);
        let encoded = line_ending.encode(&normalized);
        let raw_hash = hash_bytes(&encoded);

        let doc = CrdtDoc::from_text(&normalized, ReplicaSite::Dev);
        let visible_ids = doc.visible_ids();

        for site in ReplicaSite::all() {
            let abs = self.abs_path(site, &rel);
            write_file_with_retry(&abs, &encoded)?;
            self.metrics.writeback_count += 1;
        }

        let baseline = SiteBaseline {
            text: normalized,
            visible_ids,
            raw_hash,
            expected_writeback_hash: Some(raw_hash),
        };
        self.files.insert(
            rel.clone(),
            TrackedFile {
                doc,
                line_ending,
                sites: [baseline.clone(), baseline.clone(), baseline],
            },
        );
        self.pending_conflicts.remove(&rel);
        Ok(())
    }

    /// 排空全部待处理事件与未同步的磁盘改动，并校验三个副本目录是否完全一致收敛。
    ///
    /// 若存在未解决冲突，或任意受跟踪/新增非忽略文件在三个目录间哈希不一致，返回 `Ok(false)`；
    /// 全部一致收敛时返回 `Ok(true)`。
    ///
    /// # Errors
    ///
    /// 当扫描目录或读写文件失败时返回 [`PairError`]。
    pub fn flush_and_check_converged(&mut self) -> Result<bool, PairError> {
        let _ = self.poll_watcher()?;

        // 收集所有已知跟踪文件与三目录中当前存在的非忽略文件。
        let mut candidates: BTreeSet<PathBuf> = self.files.keys().cloned().collect();
        for site in ReplicaSite::all() {
            for rel in self.discover_replica_files(site)? {
                candidates.insert(rel);
            }
        }

        for rel in &candidates {
            if self.pending_conflicts.contains_key(rel) {
                continue;
            }
            // 选择优先触发站点：优先找相对基线哈希有变化的站点，否则用 Dev。
            let trigger = self.pick_dirty_site(rel).unwrap_or(ReplicaSite::Dev);
            let _ = self.sync_file_from(trigger, rel)?;
        }

        if !self.pending_conflicts.is_empty() {
            return Ok(false);
        }

        // 严格校验所有非忽略文件在三目录中的存在性与字节哈希完全相等。
        let mut final_paths: BTreeSet<PathBuf> = self.files.keys().cloned().collect();
        for site in ReplicaSite::all() {
            for rel in self.discover_replica_files(site)? {
                final_paths.insert(rel);
            }
        }

        for rel in final_paths {
            let mut hashes = Vec::with_capacity(3);
            let mut skipped_binary = false;
            for site in ReplicaSite::all() {
                let abs = self.abs_path(site, &rel);
                if !abs.exists() {
                    if !self.files.contains_key(&rel) {
                        skipped_binary = true;
                        break;
                    }
                    return Ok(false);
                }
                let bytes = read_file_with_retry(&abs)?;
                if is_binary_bytes(&bytes) && !self.files.contains_key(&rel) {
                    skipped_binary = true;
                    break;
                }
                hashes.push(hash_bytes(&bytes));
            }
            if skipped_binary {
                continue;
            }
            if !(hashes[0] == hashes[1] && hashes[1] == hashes[2]) {
                return Ok(false);
            }
        }

        Ok(true)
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
    fn discover_replica_files(&self, site: ReplicaSite) -> Result<Vec<PathBuf>, PairError> {
        let root = &self.roots[site_index(site)];
        if !root.exists() {
            return Ok(Vec::new());
        }
        let root_owned = root.clone();
        let walker = WalkBuilder::new(root)
            .hidden(false)
            .git_ignore(true)
            .git_exclude(true)
            .git_global(false)
            .parents(false)
            .require_git(false)
            .filter_entry(move |entry| {
                if entry.path() == root_owned {
                    return true;
                }
                !is_excluded_component(entry.file_name())
            })
            .build();

        let mut out = Vec::new();
        for entry in walker {
            let entry =
                entry.map_err(|e| PairError::WatchError(format!("遍历副本目录失败：{e}")))?;
            if entry.path() == root {
                continue;
            }
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                continue;
            }
            let Ok(rel) = entry.path().strip_prefix(root) else {
                continue;
            };
            if let Ok(norm) = normalize_rel_path(rel)
                && !self.is_ignored_rel_path(&norm)
            {
                out.push(norm);
            }
        }
        Ok(out)
    }

    /// 在三目录中挑出一个相对基线存在改动的站点。
    fn pick_dirty_site(&self, rel: &Path) -> Option<ReplicaSite> {
        let tracked = self.files.get(rel);
        for site in ReplicaSite::all() {
            let abs = self.abs_path(site, rel);
            match tracked {
                Some(t) => {
                    if !abs.exists() {
                        return Some(site);
                    }
                    if let Ok(bytes) = read_file_with_retry(&abs)
                        && hash_bytes(&bytes) != t.site(site).raw_hash
                    {
                        return Some(site);
                    }
                }
                None => {
                    if abs.exists() {
                        return Some(site);
                    }
                }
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

        // 若多个副本并发创建同一路径但内容不同 -> 发出冲突保留双方内容。
        if present.len() >= 2 && present.windows(2).any(|w| w[0].1 != w[1].1) {
            let (site_a, text_a, _, _) = &present[0];
            let (site_b, text_b, _, _) = &present[1];
            let preview = format!(
                "<<<<<<< {}\n{}\n=======\n{}\n>>>>>>> {}\n",
                site_a.label(),
                text_a,
                text_b,
                site_b.label()
            );
            let conflict = SyncConflict {
                rel_path: rel.to_path_buf(),
                base_text: String::new(),
                side_a_site: *site_a,
                side_a_text: text_a.clone(),
                side_b_site: *site_b,
                side_b_text: text_b.clone(),
                merged_preview: preview,
            };
            self.metrics.conflict_count += 1;
            self.pending_conflicts
                .insert(rel.to_path_buf(), conflict.clone());
            return Ok(SyncOutcome::Conflict(conflict));
        }

        let (source_site, normalized, line_ending, _) = present.remove(0);
        let encoded = line_ending.encode(&normalized);
        let raw_hash = hash_bytes(&encoded);
        let edit_spans = vec![new_file_span(source_site, &normalized)];
        let doc = CrdtDoc::from_text(&normalized, source_site);
        let visible_ids = doc.visible_ids();

        let mut written_sites = Vec::new();
        let mut sites_arr = [
            SiteBaseline {
                text: normalized.clone(),
                visible_ids: visible_ids.clone(),
                raw_hash,
                expected_writeback_hash: None,
            },
            SiteBaseline {
                text: normalized.clone(),
                visible_ids: visible_ids.clone(),
                raw_hash,
                expected_writeback_hash: None,
            },
            SiteBaseline {
                text: normalized,
                visible_ids,
                raw_hash,
                expected_writeback_hash: None,
            },
        ];

        for site in ReplicaSite::all() {
            let idx = site_index(site);
            let needs_write = match &snapshots[idx] {
                DiskSnapshot::Text {
                    raw_hash: cur_hash, ..
                } => *cur_hash != raw_hash,
                _ => true,
            };
            if needs_write {
                let abs = self.abs_path(site, rel);
                write_file_with_retry(&abs, &encoded)?;
                self.metrics.writeback_count += 1;
                sites_arr[idx].expected_writeback_hash = Some(raw_hash);
                written_sites.push(site);
            }
        }

        self.files.insert(
            rel.to_path_buf(),
            TrackedFile {
                doc,
                line_ending,
                sites: sites_arr,
            },
        );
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
        self.pending_conflicts.remove(rel);
        Ok(SyncOutcome::Deleted { deleted_sites })
    }

    /// 应用单一改动站点（或内容完全一致的多站点）的更新并收敛三副本。
    fn apply_single_site_edit(
        &mut self,
        rel: &Path,
        site: ReplicaSite,
        new_text: &str,
    ) -> Result<SyncOutcome, PairError> {
        let snapshots = [
            read_disk_snapshot(&self.abs_path(ReplicaSite::Dev, rel))?,
            read_disk_snapshot(&self.abs_path(ReplicaSite::AgentA, rel))?,
            read_disk_snapshot(&self.abs_path(ReplicaSite::AgentB, rel))?,
        ];

        let (merged_text, merged_ids, encoded, raw_hash, edit_spans) = {
            let Some(tracked) = self.files.get_mut(rel) else {
                return Ok(SyncOutcome::NoChange);
            };
            let mut clock = tracked.doc.clock();
            let base = tracked.site(site);
            let ops = diff_to_ops(&base.text, &base.visible_ids, new_text, site, &mut clock);
            tracked.doc.apply_batch(ops.iter().copied());
            let mut spans = Vec::new();
            if let Some((caret, active_lines)) = tracked.doc.merged_span_for_ops(&ops) {
                spans.push(SiteEditSpan {
                    site,
                    caret,
                    active_lines,
                });
            }
            let merged_text = tracked.doc.to_text();
            let merged_ids = tracked.doc.visible_ids();
            let encoded = tracked.line_ending.encode(&merged_text);
            let hash = hash_bytes(&encoded);
            (merged_text, merged_ids, encoded, hash, spans)
        };

        let written_sites = self.write_converged_to_replicas(
            rel,
            &snapshots,
            &merged_text,
            &merged_ids,
            &encoded,
            raw_hash,
        )?;
        Ok(SyncOutcome::Synced {
            written_sites,
            edit_spans,
        })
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

    /// 判断多站点并发改动是否存在基线歧义的重叠替换或整文件覆写。
    fn detect_concurrent_conflict(
        &self,
        rel: &Path,
        modified_sites: &[(ReplicaSite, String)],
    ) -> Option<SyncConflict> {
        let tracked = self.files.get(rel)?;
        let base_text = tracked.doc.to_text();
        let total_base_lines = line_char_spans(&base_text).len();

        for i in 0..modified_sites.len() {
            for j in (i + 1)..modified_sites.len() {
                let (site_a, text_a) = &modified_sites[i];
                let (site_b, text_b) = &modified_sites[j];
                if text_a == text_b {
                    continue;
                }
                let base_a = &tracked.site(*site_a).text;
                let base_b = &tracked.site(*site_b).text;
                let hunks_a = line_hunks(base_a, text_a);
                let hunks_b = line_hunks(base_b, text_b);

                let overlapping_replace = hunks_a.iter().any(|ha| {
                    hunks_b.iter().any(|hb| {
                        !ha.old.is_empty()
                            && !hb.old.is_empty()
                            && ha.old.start < hb.old.end
                            && hb.old.start < ha.old.end
                    })
                });

                let whole_file_overwrite = if total_base_lines == 0 {
                    !text_a.is_empty() && !text_b.is_empty()
                } else {
                    let touched_a: usize = hunks_a.iter().map(|h| h.old.len()).sum();
                    let touched_b: usize = hunks_b.iter().map(|h| h.old.len()).sum();
                    let mut touched_either = vec![false; total_base_lines];
                    for h in hunks_a.iter().chain(hunks_b.iter()) {
                        for line in h.old.clone() {
                            if let Some(slot) = touched_either.get_mut(line) {
                                *slot = true;
                            }
                        }
                    }
                    let shared_anchors = touched_either.iter().filter(|&&t| !t).count();
                    let both_heavy = touched_a * 10 >= total_base_lines * 7
                        && touched_b * 10 >= total_base_lines * 7;
                    let anchors_lost = shared_anchors * 4 < total_base_lines;
                    both_heavy || (overlapping_replace && anchors_lost)
                };

                if overlapping_replace || whole_file_overwrite {
                    let merged_preview =
                        build_crdt_preview(tracked, *site_a, text_a, *site_b, text_b);
                    return Some(SyncConflict {
                        rel_path: rel.to_path_buf(),
                        base_text,
                        side_a_site: *site_a,
                        side_a_text: text_a.clone(),
                        side_b_site: *site_b,
                        side_b_text: text_b.clone(),
                        merged_preview,
                    });
                }
            }
        }
        None
    }

    /// 判断相对路径是否属于应排除组件、按员工注入的 `CO-SOUL.md` 或命中 `.gitignore` 规则。
    fn is_ignored_rel_path(&self, rel: &Path) -> bool {
        if rel.as_os_str().is_empty() || has_excluded_component(rel) {
            return true;
        }
        if self.ignore_root_co_soul && is_root_co_soul(rel) {
            return true;
        }
        if let Some(gi) = &self.gitignore {
            let abs = self.roots[0].join(rel);
            if gi
                .matched_path_or_any_parents(&abs, abs.is_dir())
                .is_ignore()
            {
                return true;
            }
        }
        false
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

/// 在克隆的 `CrdtDoc` 上生成并发冲突的试探性 CRDT 合并预览，不修改真实文档。
fn build_crdt_preview(
    tracked: &TrackedFile,
    site_a: ReplicaSite,
    text_a: &str,
    site_b: ReplicaSite,
    text_b: &str,
) -> String {
    let mut doc = tracked.doc.clone();
    let mut clock = doc.clock();
    let base_a = tracked.site(site_a);
    let base_b = tracked.site(site_b);
    let ops_a = diff_to_ops(
        &base_a.text,
        &base_a.visible_ids,
        text_a,
        site_a,
        &mut clock,
    );
    let ops_b = diff_to_ops(
        &base_b.text,
        &base_b.visible_ids,
        text_b,
        site_b,
        &mut clock,
    );
    doc.apply_batch(ops_a);
    doc.apply_batch(ops_b);
    doc.to_text()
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

/// 为 `dev-worktree/` 构建 `.gitignore` 匹配器。
fn build_gitignore(dev_root: &Path) -> Option<Gitignore> {
    let gi_file = dev_root.join(".gitignore");
    if !gi_file.is_file() {
        return None;
    }
    let mut builder = GitignoreBuilder::new(dev_root);
    let _ = builder.add(gi_file);
    builder.build().ok()
}

/// 计算字节切片的 64 位 FNV-1a 确定性哈希。
fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hasher = Fnv::new();
    hasher.write(bytes);
    hasher.finish()
}

/// 将 `\r\n`（以及孤立 `\r`）规范化为 `\n`。
fn normalize_line_endings(text: &str) -> String {
    if !text.contains('\r') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                let _ = chars.next();
            }
            out.push('\n');
        } else {
            out.push(ch);
        }
    }
    out
}

/// 通过前缀 NUL 字节和 UTF-8 合法性判断是否为二进制文件。
fn is_binary_bytes(bytes: &[u8]) -> bool {
    let probe_len = bytes.len().min(BINARY_PROBE_BYTES);
    if bytes[..probe_len].contains(&0) {
        return true;
    }
    std::str::from_utf8(bytes).is_err()
}

/// 判断 I/O 错误是否属于 Windows 文件共享锁导致的瞬时可重试错误。
fn is_transient_lock_error(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::PermissionDenied {
        return true;
    }
    matches!(
        err.raw_os_error(),
        Some(WIN_ERROR_SHARING_VIOLATION | WIN_ERROR_LOCK_VIOLATION)
    )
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

/// 带 Windows 共享锁短暂重试的文件读取。
fn read_file_with_retry(path: &Path) -> Result<Vec<u8>, PairError> {
    let mut last_err = None;
    for attempt in 0..6 {
        match fs::read(path) {
            Ok(bytes) => return Ok(bytes),
            Err(e) if is_transient_lock_error(&e) && attempt < 5 => {
                last_err = Some(e);
                thread::sleep(Duration::from_millis(12 * (attempt + 1)));
            }
            Err(e) => {
                return Err(PairError::io(
                    format!("读取文件 `{}` 失败", path.display()),
                    e,
                ));
            }
        }
    }
    Err(PairError::io(
        format!("读取文件 `{}` 失败", path.display()),
        last_err.unwrap_or_else(|| io::Error::other("未知读取错误")),
    ))
}

/// 读取可能不存在的文件，遇到 Windows 共享锁时短暂重试。
fn read_file_optional_with_retry(path: &Path) -> Result<Option<Vec<u8>>, PairError> {
    let mut last_err = None;
    for attempt in 0..6 {
        match fs::read(path) {
            Ok(bytes) => return Ok(Some(bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) if is_transient_lock_error(&e) && attempt < 5 => {
                last_err = Some(e);
                thread::sleep(Duration::from_millis(12 * (attempt + 1)));
            }
            Err(e) => {
                return Err(PairError::io(
                    format!("读取文件 `{}` 失败", path.display()),
                    e,
                ));
            }
        }
    }
    Err(PairError::io(
        format!("读取文件 `{}` 失败", path.display()),
        last_err.unwrap_or_else(|| io::Error::other("未知读取错误")),
    ))
}

/// 带父目录自动创建与 Windows 共享锁短暂重试的文件写入。
fn write_file_with_retry(path: &Path, bytes: &[u8]) -> Result<(), PairError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| PairError::io(format!("创建父目录 `{}` 失败", parent.display()), e))?;
    }
    let mut last_err = None;
    for attempt in 0..6 {
        match fs::write(path, bytes) {
            Ok(()) => return Ok(()),
            Err(e) if is_transient_lock_error(&e) && attempt < 5 => {
                last_err = Some(e);
                thread::sleep(Duration::from_millis(12 * (attempt + 1)));
            }
            Err(e) => {
                return Err(PairError::io(
                    format!("写回文件 `{}` 失败", path.display()),
                    e,
                ));
            }
        }
    }
    Err(PairError::io(
        format!("写回文件 `{}` 失败", path.display()),
        last_err.unwrap_or_else(|| io::Error::other("未知写入错误")),
    ))
}

/// 带 Windows 共享锁短暂重试的文件删除。
fn remove_file_with_retry(path: &Path) -> Result<(), PairError> {
    let mut last_err = None;
    for attempt in 0..6 {
        match fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) if is_transient_lock_error(&e) && attempt < 5 => {
                last_err = Some(e);
                thread::sleep(Duration::from_millis(12 * (attempt + 1)));
            }
            Err(e) => {
                return Err(PairError::io(
                    format!("删除文件 `{}` 失败", path.display()),
                    e,
                ));
            }
        }
    }
    Err(PairError::io(
        format!("删除文件 `{}` 失败", path.display()),
        last_err.unwrap_or_else(|| io::Error::other("未知删除错误")),
    ))
}
