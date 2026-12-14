//! 纯 Rust 确定性序列 CRDT（RGA：Replicated Growable Array）。
//!
//! 面向三目录实时结对编程（`dev-worktree/`、`agent-a/`、`agent-b/`），采用基于墓碑的
//! RGA 树先序遍历全序模型：
//! - 任意插入与删除操作集合以任意排列顺序（包括乱序、重复投递、同位置并发插入）应用后，
//!   都能确定性收敛到完全一致的文本；
//! - 内置差分到 CRDT 操作的转换桥 [`diff_to_ops`]，可将任一副本相对其基线快照的最小改动
//!   映射为基于共享 [`OpId`] 锚点的并发安全操作流。

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use ropey::Rope;
use winc_core::diff::line_hunks;

/// 参与三向同步的三个副本站点标识。
///
/// 枚举判别值同时参与 [`OpId`] 的全序比较，确保同一逻辑时钟下的并发插入在所有副本上
/// 拥有唯一确定的先后顺序。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum ReplicaSite {
    /// 唯一的 Git 工作树目录 `dev-worktree/`（用户编辑器直接打开此目录）。
    Dev = 1,
    /// Agent A 的纯文件副本目录 `agent-a/`。
    AgentA = 2,
    /// Agent B 的纯文件副本目录 `agent-b/`。
    AgentB = 3,
}

impl ReplicaSite {
    /// 返回全部三个副本站点的固定顺序数组。
    #[must_use]
    pub const fn all() -> [Self; 3] {
        [Self::Dev, Self::AgentA, Self::AgentB]
    }

    /// 返回除自身之外的另外两个对等副本站点。
    #[must_use]
    pub const fn peers(self) -> [Self; 2] {
        match self {
            Self::Dev => [Self::AgentA, Self::AgentB],
            Self::AgentA => [Self::Dev, Self::AgentB],
            Self::AgentB => [Self::Dev, Self::AgentA],
        }
    }

    /// 返回用于日志和目录名的简短站点标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dev => "dev-worktree",
            Self::AgentA => "agent-a",
            Self::AgentB => "agent-b",
        }
    }
}

/// 字符节点的全局唯一且全序的操作标识符。
///
/// 先按 Lamport 逻辑时钟 `clock` 升序比较，时钟相同时按 `site` 判别值确定性决胜。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OpId {
    /// 单调递增的逻辑时钟值（从 `1` 开始）。
    pub clock: u64,
    /// 产生该操作的副本站点。
    pub site: ReplicaSite,
}

/// 序列 CRDT 原子操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrdtOp {
    /// 在左邻居 `origin_left`（`None` 表示文档开头）之后插入字符 `ch`。
    Insert {
        /// 新字符的全局唯一操作标识。
        id: OpId,
        /// 插入时刻的左邻居标识；`None` 表示紧跟文档虚拟根节点之后。
        origin_left: Option<OpId>,
        /// 插入的 Unicode 标量字符。
        ch: char,
    },
    /// 将目标字符节点标记为墓碑（逻辑删除）。
    Delete {
        /// 被删除字符的操作标识。
        target: OpId,
    },
}

/// RGA 内部存储的单个字符节点（含墓碑状态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RgaNode {
    id: OpId,
    origin_left: Option<OpId>,
    ch: char,
    deleted: bool,
}

/// 乱序到达、正在等待其 `origin_left` 父节点到达的暂存插入操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingInsert {
    id: OpId,
    origin_left: Option<OpId>,
    ch: char,
}

/// 确定性 RGA 字符序列 CRDT 文档。
///
/// 文档内部始终保存规范化为 `\n` 换行的文本序列；Windows 上的 `\r\n` 还原由同步层处理。
#[derive(Debug, Clone, Default)]
pub struct CrdtDoc {
    nodes: Vec<RgaNode>,
    known_ids: HashSet<OpId>,
    pending_inserts: HashMap<OpId, Vec<PendingInsert>>,
    pending_deletes: HashSet<OpId>,
    clock: u64,
}

impl CrdtDoc {
    /// 创建一个空的序列 CRDT 文档。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 以指定站点的初始文本快速构建 CRDT 文档。
    #[must_use]
    pub fn from_text(text: &str, site: ReplicaSite) -> Self {
        let char_count = text.chars().count();
        let mut nodes = Vec::with_capacity(char_count);
        let mut known_ids = HashSet::with_capacity(char_count);
        let mut clock = 0u64;
        let mut prev: Option<OpId> = None;

        for ch in text.chars() {
            clock += 1;
            let id = OpId { clock, site };
            nodes.push(RgaNode {
                id,
                origin_left: prev,
                ch,
                deleted: false,
            });
            known_ids.insert(id);
            prev = Some(id);
        }

        Self {
            nodes,
            known_ids,
            pending_inserts: HashMap::new(),
            pending_deletes: HashSet::new(),
            clock,
        }
    }

    /// 返回当前文档记录的最大逻辑时钟值。
    #[must_use]
    pub const fn clock(&self) -> u64 {
        self.clock
    }

    /// 推进文档逻辑时钟并分配下一个属于 `site` 的 [`OpId`]。
    pub fn next_op_id(&mut self, site: ReplicaSite) -> OpId {
        self.clock += 1;
        OpId {
            clock: self.clock,
            site,
        }
    }

    /// 返回当前已集成节点总数（包含墓碑节点）。
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// 返回当前可见（未删除）字符数。
    #[must_use]
    pub fn visible_len(&self) -> usize {
        self.nodes.iter().filter(|n| !n.deleted).count()
    }

    /// 返回当前因乱序到达而暂存等待依赖的操作数量。
    #[must_use]
    pub fn pending_count(&self) -> usize {
        let inserts: usize = self.pending_inserts.values().map(Vec::len).sum();
        inserts + self.pending_deletes.len()
    }

    /// 应用单个 [`CrdtOp`]，若改变了文档或暂存状态则返回 `true`；重复操作幂等忽略并返回 `false`。
    pub fn apply(&mut self, op: CrdtOp) -> bool {
        match op {
            CrdtOp::Insert {
                id,
                origin_left,
                ch,
            } => {
                self.clock = self.clock.max(id.clock);
                if self.known_ids.contains(&id) {
                    return false;
                }
                if let Some(left) = origin_left
                    && !self.known_ids.contains(&left)
                {
                    let bucket = self.pending_inserts.entry(left).or_default();
                    if bucket.iter().any(|p| p.id == id) {
                        return false;
                    }
                    bucket.push(PendingInsert {
                        id,
                        origin_left,
                        ch,
                    });
                    return true;
                }
                self.integrate_insert(PendingInsert {
                    id,
                    origin_left,
                    ch,
                });
                self.drain_ready_inserts(id);
                true
            }
            CrdtOp::Delete { target } => {
                if let Some(node) = self.nodes.iter_mut().find(|n| n.id == target) {
                    if node.deleted {
                        return false;
                    }
                    node.deleted = true;
                    return true;
                }
                self.pending_deletes.insert(target)
            }
        }
    }

    /// 按顺序批量应用一组操作，返回实际产生状态变化的操作数。
    pub fn apply_batch(&mut self, ops: impl IntoIterator<Item = CrdtOp>) -> usize {
        let mut applied = 0;
        for op in ops {
            if self.apply(op) {
                applied += 1;
            }
        }
        applied
    }

    /// 在指定可见字符偏移 `visible_index` 处插入单个字符并返回对应的 [`CrdtOp`]。
    ///
    /// 若 `visible_index` 大于当前可见长度，则自动钳制到文档末尾。
    pub fn local_insert(&mut self, site: ReplicaSite, visible_index: usize, ch: char) -> CrdtOp {
        let origin_left = self.origin_left_for_visible_index(visible_index);
        let id = self.next_op_id(site);
        let op = CrdtOp::Insert {
            id,
            origin_left,
            ch,
        };
        self.apply(op);
        op
    }

    /// 在指定可见字符偏移 `visible_index` 处连续插入整段字符串并返回所有生成的 [`CrdtOp`]。
    pub fn local_insert_str(
        &mut self,
        site: ReplicaSite,
        visible_index: usize,
        text: &str,
    ) -> Vec<CrdtOp> {
        let mut ops = Vec::with_capacity(text.chars().count());
        let mut origin_left = self.origin_left_for_visible_index(visible_index);
        for ch in text.chars() {
            let id = self.next_op_id(site);
            let op = CrdtOp::Insert {
                id,
                origin_left,
                ch,
            };
            self.apply(op);
            origin_left = Some(id);
            ops.push(op);
        }
        ops
    }

    /// 删除指定可见字符偏移 `visible_index` 处的字符并返回对应的 [`CrdtOp::Delete`]。
    ///
    /// 当 `visible_index` 越界时返回 `None`。
    pub fn local_delete(&mut self, visible_index: usize) -> Option<CrdtOp> {
        let mut seen = 0usize;
        let target = self.nodes.iter().filter(|n| !n.deleted).find_map(|n| {
            if seen == visible_index {
                Some(n.id)
            } else {
                seen += 1;
                None
            }
        })?;
        let op = CrdtOp::Delete { target };
        self.apply(op);
        Some(op)
    }

    /// 导出当前所有可见字符对应的 [`OpId`] 位置映射表，供同步层记录各副本基线锚点。
    #[must_use]
    pub fn visible_ids(&self) -> Vec<OpId> {
        self.nodes
            .iter()
            .filter(|n| !n.deleted)
            .map(|n| n.id)
            .collect()
    }

    /// 物化当前文档的可见文本字符串。
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::with_capacity(self.nodes.len());
        for node in &self.nodes {
            if !node.deleted {
                out.push(node.ch);
            }
        }
        out
    }

    /// 根据一批刚合入的 [`CrdtOp`]，在当前已合并文档的可见文本坐标系中定位其编辑范围与光标。
    ///
    /// 返回 `(caret, active_lines)`，其中：
    /// - `caret` 为 1-based `(line, col)`；
    /// - `active_lines` 为 1-based 闭区间 `(start_line, end_line)`。
    ///
    /// 若 `ops` 为空则返回 `None`。即使并发同步中其他站点在文件上方插入或删除了行，
    /// 返回的行列号也始终精确对应合并后 `dev-worktree` 文本中的最终位置。
    #[must_use]
    pub fn merged_span_for_ops(&self, ops: &[CrdtOp]) -> Option<((usize, usize), (usize, usize))> {
        if ops.is_empty() {
            return None;
        }
        let mut inserted_ids = HashSet::new();
        let mut deleted_ids = HashSet::new();
        let mut last_inserted_id = None;
        for op in ops {
            match *op {
                CrdtOp::Insert { id, .. } => {
                    inserted_ids.insert(id);
                    last_inserted_id = Some(id);
                }
                CrdtOp::Delete { target } => {
                    deleted_ids.insert(target);
                }
            }
        }

        let mut min_char: Option<usize> = None;
        let mut max_char: Option<usize> = None;
        let mut caret_char: Option<usize> = None;
        let mut visible_pos = 0usize;

        for node in &self.nodes {
            if !node.deleted {
                if inserted_ids.contains(&node.id) {
                    min_char = Some(min_char.map_or(visible_pos, |m| m.min(visible_pos)));
                    max_char = Some(max_char.map_or(visible_pos, |m| m.max(visible_pos)));
                    if last_inserted_id == Some(node.id) {
                        caret_char = Some(visible_pos + 1);
                    }
                }
                visible_pos += 1;
            } else if deleted_ids.contains(&node.id) {
                min_char = Some(min_char.map_or(visible_pos, |m| m.min(visible_pos)));
                max_char = Some(max_char.map_or(visible_pos, |m| m.max(visible_pos)));
                if caret_char.is_none() {
                    caret_char = Some(visible_pos);
                }
            }
        }

        let text = self.to_text();
        let rope = Rope::from_str(&text);
        let total_chars = rope.len_chars();
        let min_off = min_char.unwrap_or(0).min(total_chars);
        let max_off = max_char.unwrap_or(min_off).min(total_chars);
        let caret_off = caret_char.unwrap_or(max_off).min(total_chars);

        let start_line = rope.char_to_line(min_off) + 1;
        // 避免末尾刚好落在换行后的虚拟空行上导致行范围多算一行。
        let end_probe = if max_off > min_off && max_off == total_chars && text.ends_with('\n') {
            max_off.saturating_sub(1)
        } else {
            max_off
        };
        let end_line = (rope.char_to_line(end_probe) + 1).max(start_line);

        let caret_line_idx = rope.char_to_line(caret_off);
        let caret_line_start = rope.line_to_char(caret_line_idx);
        let caret = (caret_line_idx + 1, (caret_off - caret_line_start) + 1);

        Some((caret, (start_line, end_line)))
    }

    /// 计算在可见下标 `visible_index` 之前插入时应使用的 `origin_left`。
    fn origin_left_for_visible_index(&self, visible_index: usize) -> Option<OpId> {
        if visible_index == 0 {
            return None;
        }
        let mut last_visible = None;
        let mut seen = 0usize;
        for node in &self.nodes {
            if node.deleted {
                continue;
            }
            last_visible = Some(node.id);
            seen += 1;
            if seen == visible_index {
                return last_visible;
            }
        }
        last_visible
    }

    /// 将已满足左邻居依赖的插入节点按确定性 RGA 树先序规则插入 `nodes`。
    fn integrate_insert(&mut self, pending: PendingInsert) {
        if self.known_ids.contains(&pending.id) {
            return;
        }
        let start = match pending.origin_left {
            None => 0,
            Some(left_id) => {
                let Some(idx) = self.nodes.iter().position(|n| n.id == left_id) else {
                    return;
                };
                idx + 1
            }
        };

        let mut pos = start;
        let mut skipped: Option<HashSet<OpId>> = None;
        while pos < self.nodes.len() {
            let cur = &self.nodes[pos];
            if cur.origin_left == pending.origin_left {
                if cur.id > pending.id {
                    skipped.get_or_insert_with(HashSet::new).insert(cur.id);
                    pos += 1;
                } else {
                    break;
                }
            } else if let Some(cur_left) = cur.origin_left
                && skipped.as_ref().is_some_and(|set| set.contains(&cur_left))
            {
                skipped.get_or_insert_with(HashSet::new).insert(cur.id);
                pos += 1;
            } else {
                break;
            }
        }

        let deleted = self.pending_deletes.remove(&pending.id);
        self.nodes.insert(
            pos,
            RgaNode {
                id: pending.id,
                origin_left: pending.origin_left,
                ch: pending.ch,
                deleted,
            },
        );
        self.known_ids.insert(pending.id);
    }

    /// 当节点 `root_id` 成功集成后，递归释放所有等待它的乱序暂存插入操作。
    fn drain_ready_inserts(&mut self, root_id: OpId) {
        let mut stack = vec![root_id];
        while let Some(ready_parent) = stack.pop() {
            if let Some(waiting) = self.pending_inserts.remove(&ready_parent) {
                for item in waiting {
                    let child_id = item.id;
                    self.integrate_insert(item);
                    stack.push(child_id);
                }
            }
        }
    }
}

/// 将单次本地文本改动（从 `baseline_text` 到 `new_text`）转换为最小 [`CrdtOp`] 列表。
///
/// 使用 `winc_core::diff::line_hunks` 定位变更行块，并在每个行块内剥离共同前后缀以最小化
/// 删除与插入范围，确保并发修改不同区域时各自锚定在互不冲突的基线 [`OpId`] 上。
///
/// # Panics
///
/// 当 `baseline_visible_ids.len()` 与 `baseline_text.chars().count()` 不一致时触发断言失败。
pub fn diff_to_ops(
    baseline_text: &str,
    baseline_visible_ids: &[OpId],
    new_text: &str,
    site: ReplicaSite,
    clock: &mut u64,
) -> Vec<CrdtOp> {
    let base_chars: Vec<char> = baseline_text.chars().collect();
    assert_eq!(
        base_chars.len(),
        baseline_visible_ids.len(),
        "基线文本字符数与 OpId 映射表长度必须一致"
    );

    if baseline_text == new_text {
        return Vec::new();
    }

    let new_chars: Vec<char> = new_text.chars().collect();
    let base_lines = line_char_spans(baseline_text);
    let new_lines = line_char_spans(new_text);

    let hunks = line_hunks(baseline_text, new_text);
    let mut ops = Vec::new();

    for hunk in hunks {
        let old_range = lines_to_char_range(&base_lines, hunk.old, base_chars.len());
        let new_range = lines_to_char_range(&new_lines, hunk.new, new_chars.len());

        let old_slice = &base_chars[old_range.clone()];
        let new_slice = &new_chars[new_range.clone()];

        let prefix = common_prefix_len(old_slice, new_slice);
        let old_rem = &old_slice[prefix..];
        let new_rem = &new_slice[prefix..];
        let suffix = common_suffix_len(old_rem, new_rem);

        let del_start = old_range.start + prefix;
        let del_end = old_range.end - suffix;
        let ins_start = new_range.start + prefix;
        let ins_end = new_range.end - suffix;

        for &target in &baseline_visible_ids[del_start..del_end] {
            ops.push(CrdtOp::Delete { target });
        }

        if ins_start < ins_end {
            let mut origin_left = if del_start == 0 {
                None
            } else {
                Some(baseline_visible_ids[del_start - 1])
            };
            for &ch in &new_chars[ins_start..ins_end] {
                *clock += 1;
                let id = OpId {
                    clock: *clock,
                    site,
                };
                ops.push(CrdtOp::Insert {
                    id,
                    origin_left,
                    ch,
                });
                origin_left = Some(id);
            }
        }
    }

    ops
}

/// 利用 `ropey::Rope` 与 `\n` 边界将规范化文本切分为逐行字符区间，与 `winc_core::diff::line_hunks`
/// 的行索引语义完全对齐。
pub(crate) fn line_char_spans(text: &str) -> Vec<Range<usize>> {
    if text.is_empty() {
        return Vec::new();
    }
    let rope = Rope::from_str(text);
    let total_chars = rope.len_chars();
    let mut spans = Vec::new();
    let mut line_start = 0usize;

    for idx in 0..rope.len_lines() {
        let line = rope.line(idx);
        let len = line.len_chars();
        if len == 0 {
            // `ropey` 对以 `\n` 结尾的文本会在末尾多报一个空行，与 `winc_core::diff::lines`
            // 保持一致：跳过末尾空行。
            continue;
        }
        let line_end = (line_start + len).min(total_chars);
        spans.push(line_start..line_end);
        line_start = line_end;
    }
    spans
}

/// 将行区间映射为对应的字符偏移区间。
fn lines_to_char_range(
    spans: &[Range<usize>],
    line_range: Range<usize>,
    total_chars: usize,
) -> Range<usize> {
    if line_range.is_empty() {
        let pos = if line_range.start == 0 {
            0
        } else if line_range.start <= spans.len() {
            spans[line_range.start - 1].end
        } else {
            total_chars
        };
        return pos..pos;
    }
    let start = spans.get(line_range.start).map_or(total_chars, |r| r.start);
    let end = line_range
        .end
        .checked_sub(1)
        .and_then(|i| spans.get(i))
        .map_or(total_chars, |r| r.end);
    start..end
}

/// 计算两个字符切片的最长公共前缀长度。
fn common_prefix_len(a: &[char], b: &[char]) -> usize {
    a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count()
}

/// 计算两个字符切片的最长公共后缀长度。
fn common_suffix_len(a: &[char], b: &[char]) -> usize {
    a.iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count()
}
