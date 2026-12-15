//! Winc CPUI 实时协同「跟随伙伴（Follow Peer）」控制器与远端光标淡出状态。
//!
//! - 点击顶部栏伙伴胶囊可切换跟随 `AgentA` / `AgentB`；
//! - 被跟随伙伴切换文件或移动编辑行时，自动产出目标 `(rel_path, line)` 供编辑器跳转；
//! - 用户在编辑器中执行任意手动滚动、文本点击或键盘移动/输入时，立即自动解除跟随模式；
//! - 同时记录每位伙伴最近一次活跃时刻，使空闲数秒后的远端光标名牌平滑淡出。

use std::path::PathBuf;
use std::time::{Duration, Instant};

use wincco_pair::{PairPeer, PeerActivityKind, PeerPresence};

/// 伙伴进入空闲后保持完全不透明的宽限时长（秒）。
const IDLE_HOLD: Duration = Duration::from_secs(3);
/// 伙伴空闲超过宽限后淡出到低不透明度所需的过渡时长（秒）。
const IDLE_FADE: Duration = Duration::from_secs(4);
/// 空闲淡出后的最低不透明度，保持轻微可见以便辨认伙伴最后停留的位置。
const IDLE_MIN_ALPHA: f32 = 0.35;

/// 跟随模式与伙伴活跃时间戳控制器。
#[derive(Debug, Clone)]
pub(crate) struct FollowController {
    /// 当前正在跟随的结对伙伴；未跟随时为 `None`。
    following: Option<PairPeer>,
    /// 上一次由跟随模式触发跳转的文件与 1-based 行号，避免同一位置重复拉动视口。
    last_followed: Option<(PathBuf, usize)>,
    /// Agent A 与 Agent B 最近一次处于活跃状态（非 `Idle`）或位置变更的时刻。
    last_active: [Instant; 2],
    /// 上一次记录的伙伴位置，用于检测位置变动。
    last_positions: [Option<(PathBuf, usize, usize)>; 2],
}

impl Default for FollowController {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            following: None,
            last_followed: None,
            last_active: [now, now],
            last_positions: [None, None],
        }
    }
}

impl FollowController {
    /// 返回当前正在跟随的伙伴。
    #[must_use]
    pub(crate) const fn following(&self) -> Option<PairPeer> {
        self.following
    }

    /// 切换跟随目标：若当前已在跟随同一伙伴则取消跟随，否则切换到目标伙伴。
    pub(crate) fn toggle(&mut self, peer: PairPeer) -> Option<PairPeer> {
        if self.following == Some(peer) {
            self.following = None;
            self.last_followed = None;
        } else {
            self.following = Some(peer);
            self.last_followed = None;
        }
        self.following
    }

    /// 显式解除跟随模式（例如用户手动滚动、点击文本区或键盘移动光标时调用）。
    ///
    /// 返回本次调用是否确实从跟随态切换为非跟随态。
    pub(crate) fn detach(&mut self) -> bool {
        if self.following.take().is_some() {
            self.last_followed = None;
            true
        } else {
            false
        }
    }

    /// 重置全部跟随与活跃状态（会话结束或重新创建时调用）。
    pub(crate) fn reset(&mut self) {
        let now = Instant::now();
        self.following = None;
        self.last_followed = None;
        self.last_active = [now, now];
        self.last_positions = [None, None];
    }

    /// 消费最新双伙伴在场状态，更新活跃时间戳并在开启跟随模式时返回需要自动跳转的目标
    /// `(rel_path, line)`（1-based）。
    pub(crate) fn update_presence(
        &mut self,
        presences: &[PeerPresence; 2],
        now: Instant,
    ) -> Option<(PathBuf, usize)> {
        for presence in presences {
            let idx = peer_index(presence.peer);
            let pos = presence.active_file.as_ref().map(|file| {
                let (line, col) = presence.caret.unwrap_or((1, 1));
                (file.clone(), line, col)
            });
            let moved = pos.is_some() && pos != self.last_positions[idx];
            if moved {
                self.last_positions[idx] = pos;
            }
            if presence.activity_kind != PeerActivityKind::Idle || moved {
                self.last_active[idx] = now;
            }
        }

        let target_peer = self.following?;
        let presence = &presences[peer_index(target_peer)];
        let rel_path = presence.active_file.as_ref()?;
        let line = presence
            .caret
            .map(|(l, _)| l)
            .or_else(|| presence.active_lines.map(|(s, _)| s))
            .unwrap_or(1)
            .max(1);
        let next = (rel_path.clone(), line);
        if self.last_followed.as_ref() == Some(&next) {
            return None;
        }
        self.last_followed = Some(next.clone());
        Some(next)
    }

    /// 计算伙伴远端光标及名牌胶囊的当前不透明度（`IDLE_MIN_ALPHA..=1.0`）。
    ///
    /// 处于 `Editing` / `Thinking` / `Reading` 时始终为 `1.0`；进入 `Idle` 后经过宽限期平滑淡出。
    #[must_use]
    pub(crate) fn opacity_for(&self, presence: &PeerPresence, now: Instant) -> f32 {
        if presence.activity_kind != PeerActivityKind::Idle {
            return 1.0;
        }
        let elapsed = now.saturating_duration_since(self.last_active[peer_index(presence.peer)]);
        if elapsed <= IDLE_HOLD {
            return 1.0;
        }
        let t = ((elapsed - IDLE_HOLD).as_secs_f32() / IDLE_FADE.as_secs_f32()).clamp(0.0, 1.0);
        1.0 - t * (1.0 - IDLE_MIN_ALPHA)
    }
}

/// 返回伙伴对应的固定数组下标（`AgentA -> 0`，`AgentB -> 1`）。
#[must_use]
pub(crate) const fn peer_index(peer: PairPeer) -> usize {
    match peer {
        PairPeer::AgentA => 0,
        PairPeer::AgentB => 1,
    }
}
