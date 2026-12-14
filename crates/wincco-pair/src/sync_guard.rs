//! 三向同步引擎的副本边界防护、文件类型分类与分层 `.gitignore` 规则缓存。
//!
//! 职责：
//! - 严格区分普通文件、缺失路径与符号链接/目录/FIFO 等类型冲突（绝不跟随符号链接或阻塞打开 FIFO）；
//! - 按 `(ReplicaSite, dir_rel)` 缓存编译后的 `.gitignore` 规则链，在单次批处理中复用且在 `.gitignore`
//!   变更时即时失效；
//! - 遵循 Git 目录剪枝语义：一旦祖先目录已被更浅层 `.gitignore` 排除，立即停止加载该目录之下的嵌套
//!   `.gitignore`（防止子目录内的 `!keep.txt` 绕过父目录排除规则）。

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use winc_core::hash::Fnv;

use crate::crdt::{CrdtOp, OpId, ReplicaSite};
use crate::error::PairError;

/// 二进制文件嗅探时最多检查的前缀字节数（8 KiB）。
const BINARY_PROBE_BYTES: usize = 8192;
/// Windows 文件共享锁冲突错误码（`ERROR_SHARING_VIOLATION`）。
const WIN_ERROR_SHARING_VIOLATION: i32 = 32;
/// Windows 文件区域锁冲突错误码（`ERROR_LOCK_VIOLATION`）。
const WIN_ERROR_LOCK_VIOLATION: i32 = 33;

/// 将单个副本相对其基线生成的本地 [`CrdtOp`] 列表映射为该副本落盘文本对应的最新 [`OpId`] 序列。
///
/// 在写回其余副本前先用此结果推进已吸收改动的站点基线，确保后续写回失败重试时不会对同一编辑
/// 重复生成新的操作 ID。
pub(crate) fn visible_ids_after_local_ops(base_ids: &[OpId], ops: &[CrdtOp]) -> Vec<OpId> {
    let mut nodes: Vec<(OpId, bool)> = base_ids.iter().map(|&id| (id, false)).collect();
    for &op in ops {
        match op {
            CrdtOp::Delete { target } => {
                if let Some(node) = nodes.iter_mut().find(|(id, _)| *id == target) {
                    node.1 = true;
                }
            }
            CrdtOp::Insert {
                id, origin_left, ..
            } => {
                let pos = match origin_left {
                    None => 0,
                    Some(left) => nodes
                        .iter()
                        .position(|(nid, _)| *nid == left)
                        .map_or(nodes.len(), |idx| idx + 1),
                };
                nodes.insert(pos, (id, false));
            }
        }
    }
    nodes
        .into_iter()
        .filter_map(|(id, deleted)| (!deleted).then_some(id))
        .collect()
}

/// 某相对路径在单个副本站点上的安全元数据分类（全程仅使用 `symlink_metadata`，不跟随符号链接）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReplicaEntry {
    /// 副本根目录内的真实普通文件（沿途无符号链接，且非目录/FIFO/设备等特殊文件）。
    RegularFile,
    /// 目标路径尚不存在，且所有已存在祖先均为真实普通目录。
    Missing,
    /// 目标或祖先包含符号链接、目标为目录/FIFO/套接字/设备，或某祖先为普通文件导致类型冲突。
    Conflict,
}

/// 检查副本 `root` 内规范化相对路径 `rel` 的逐段元数据并返回 [`ReplicaEntry`]。
pub(crate) fn classify_replica_entry(root: &Path, rel: &Path) -> ReplicaEntry {
    let comps: Vec<_> = rel.components().collect();
    if comps.is_empty() {
        return ReplicaEntry::Conflict;
    }
    let mut cur = root.to_path_buf();
    for (idx, comp) in comps.iter().enumerate() {
        let is_last = idx + 1 == comps.len();
        cur.push(comp);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                let ft = meta.file_type();
                if ft.is_symlink() {
                    return ReplicaEntry::Conflict;
                }
                if is_last {
                    return if ft.is_file() {
                        ReplicaEntry::RegularFile
                    } else {
                        ReplicaEntry::Conflict
                    };
                }
                if !ft.is_dir() {
                    return ReplicaEntry::Conflict;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => return ReplicaEntry::Missing,
            Err(_) => return ReplicaEntry::Conflict,
        }
    }
    ReplicaEntry::Conflict
}

/// 检查副本 `root` 内相对路径 `rel` 的任一已存在组件是否为符号链接（无法读取非 `NotFound` 元数据时保守拒绝）。
pub(crate) fn has_symlink_component_within(root: &Path, rel: &Path) -> bool {
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => return true,
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(_) => return true,
        }
    }
    false
}

/// 校验副本 `root` 内的相对目录路径 `rel` 不含符号链接、本身是真实目录且规范路径严格位于 `root` 之内。
pub(crate) fn resolve_contained_dir(root: &Path, rel: &Path) -> Option<PathBuf> {
    if has_symlink_component_within(root, rel) {
        return None;
    }
    let abs = root.join(rel);
    let meta = fs::symlink_metadata(&abs).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return None;
    }
    let canon_root = winc_config::files::canonicalize(root).ok()?;
    let canon_dir = winc_config::files::canonicalize(&abs).ok()?;
    if !canon_dir.starts_with(&canon_root) {
        return None;
    }
    Some(abs)
}

/// 某个相对目录在分层 `.gitignore` 剪枝后的忽略状态。
#[derive(Clone)]
pub(crate) enum DirIgnoreState {
    /// 该目录或其某个祖先目录已被更浅层 `.gitignore` 排除，按 Git 语义直接剪枝。
    Excluded,
    /// 从副本根到该目录（含自身）由浅入深排列的已编译 `.gitignore` 匹配器链。
    Active(Vec<Arc<Gitignore>>),
}

/// 面向单次批处理/轮询复用的分层 `.gitignore` 编译缓存。
#[derive(Default)]
pub(crate) struct IgnoreCache {
    per_dir: HashMap<(ReplicaSite, PathBuf), Option<Arc<Gitignore>>>,
    dir_state: HashMap<(ReplicaSite, PathBuf), DirIgnoreState>,
}

impl IgnoreCache {
    /// 清空全部已缓存的目录规则与状态（在轮询批次边界或 `.gitignore` 变更后调用）。
    pub(crate) fn clear(&mut self) {
        self.per_dir.clear();
        self.dir_state.clear();
    }

    /// 判断副本 `site`（根目录 `root`）中的相对路径 `rel` 是否被自顶向下（含祖先剪枝）的 `.gitignore` 排除。
    pub(crate) fn is_ignored(
        &mut self,
        site: ReplicaSite,
        root: &Path,
        rel: &Path,
        is_dir: bool,
    ) -> bool {
        if is_dir {
            return matches!(
                self.state_for_dir(site, root, rel),
                DirIgnoreState::Excluded
            );
        }
        let parent = rel.parent().unwrap_or_else(|| Path::new(""));
        match self.state_for_dir(site, root, parent) {
            DirIgnoreState::Excluded => true,
            DirIgnoreState::Active(chain) => is_ignored_by_chain(&chain, &root.join(rel), false),
        }
    }

    /// 获取并缓存目录 `rel_dir` 经祖先剪枝后的 `.gitignore` 状态。
    pub(crate) fn state_for_dir(
        &mut self,
        site: ReplicaSite,
        root: &Path,
        rel_dir: &Path,
    ) -> DirIgnoreState {
        let key = (site, rel_dir.to_path_buf());
        if let Some(cached) = self.dir_state.get(&key) {
            return cached.clone();
        }

        let state = if rel_dir.as_os_str().is_empty() {
            let mut chain = Vec::new();
            if let Some(gi) = self.load_single_dir(site, root, rel_dir) {
                chain.push(gi);
            }
            DirIgnoreState::Active(chain)
        } else {
            let parent = rel_dir.parent().unwrap_or_else(|| Path::new(""));
            match self.state_for_dir(site, root, parent) {
                DirIgnoreState::Excluded => DirIgnoreState::Excluded,
                DirIgnoreState::Active(mut chain) => {
                    let abs_dir = root.join(rel_dir);
                    if is_ignored_by_chain(&chain, &abs_dir, true) {
                        DirIgnoreState::Excluded
                    } else {
                        if let Some(gi) = self.load_single_dir(site, root, rel_dir) {
                            chain.push(gi);
                        }
                        DirIgnoreState::Active(chain)
                    }
                }
            }
        };

        self.dir_state.insert(key, state.clone());
        state
    }

    fn load_single_dir(
        &mut self,
        site: ReplicaSite,
        root: &Path,
        rel_dir: &Path,
    ) -> Option<Arc<Gitignore>> {
        let key = (site, rel_dir.to_path_buf());
        if let Some(cached) = self.per_dir.get(&key) {
            return cached.clone();
        }
        let dir = if rel_dir.as_os_str().is_empty() {
            root.to_path_buf()
        } else {
            root.join(rel_dir)
        };
        let gi_path = dir.join(".gitignore");
        let compiled = if fs::symlink_metadata(&gi_path)
            .is_ok_and(|meta| meta.file_type().is_file() && !meta.file_type().is_symlink())
        {
            let mut builder = GitignoreBuilder::new(&dir);
            let _ = builder.add(gi_path);
            builder.build().ok().map(Arc::new)
        } else {
            None
        };
        self.per_dir.insert(key, compiled.clone());
        compiled
    }
}

/// 按由浅入深顺序评估 `.gitignore` 规则链，同一未被剪枝的目录下深层白名单可覆盖浅层忽略规则。
pub(crate) fn is_ignored_by_chain(matchers: &[Arc<Gitignore>], abs: &Path, is_dir: bool) -> bool {
    let mut ignored = false;
    for gi in matchers {
        match gi.matched_path_or_any_parents(abs, is_dir) {
            ignore::Match::Ignore(_) => ignored = true,
            ignore::Match::Whitelist(_) => ignored = false,
            ignore::Match::None => {}
        }
    }
    ignored
}

/// 判断 `ignore` 遍历器错误是否全部由遍历期间消失的条目（`NotFound`）引起。
pub(crate) fn is_walk_not_found(err: &ignore::Error) -> bool {
    match err {
        ignore::Error::Partial(errs) => !errs.is_empty() && errs.iter().all(is_walk_not_found),
        other => other
            .io_error()
            .is_some_and(|io_err| io_err.kind() == io::ErrorKind::NotFound),
    }
}

/// 判断相对路径的叶文件名是否为 `.gitignore`。
pub(crate) fn is_gitignore_path(rel: &Path) -> bool {
    rel.file_name() == Some(std::ffi::OsStr::new(".gitignore"))
}

/// 计算字节切片的 64 位 FNV-1a 确定性哈希。
pub(crate) fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hasher = Fnv::new();
    hasher.write(bytes);
    hasher.finish()
}

/// 将 `\r\n`（以及孤立 `\r`）规范化为 `\n`。
pub(crate) fn normalize_line_endings(text: &str) -> String {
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
pub(crate) fn is_binary_bytes(bytes: &[u8]) -> bool {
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

/// 带 Windows 共享锁短暂重试的文件读取。
pub(crate) fn read_file_with_retry(path: &Path) -> Result<Vec<u8>, PairError> {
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
pub(crate) fn read_file_optional_with_retry(path: &Path) -> Result<Option<Vec<u8>>, PairError> {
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
pub(crate) fn write_file_with_retry(path: &Path, bytes: &[u8]) -> Result<(), PairError> {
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
pub(crate) fn remove_file_with_retry(path: &Path) -> Result<(), PairError> {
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
