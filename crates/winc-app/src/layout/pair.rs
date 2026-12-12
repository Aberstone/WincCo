//! 结对编程界面布局：侧栏分区、顶栏伙伴胶囊、编辑器远端名牌防重叠排布以及创建/交付模态框几何。
//!
//! 坐标与尺寸单位均为逻辑像素；绘制与命中测试共用同一套几何计算。

use cpui_render::Rect;
use wincco_pair::PairPeer;

use crate::theme::{TAB_GAP, TOP_BAR};

/// 顶栏伙伴在场胶囊的高度（逻辑像素）。
pub const PAIR_PILL_H: f32 = 22.0;
/// 顶栏两个伙伴胶囊之间的横向间距（逻辑像素）。
pub const PAIR_PILL_GAP: f32 = 6.0;
/// 编辑器远端光标悬浮名牌胶囊的高度（逻辑像素）。
pub const PEER_FLAG_H: f32 = 16.0;
/// 编辑器远端光标悬浮名牌胶囊左右内边距（逻辑像素）。
pub const PEER_FLAG_PAD_X: f32 = 5.0;
/// 同一行出现两位伙伴名牌时的横向分隔间距（逻辑像素）。
pub const PEER_FLAG_GAP: f32 = 4.0;
/// 侧栏输入框的统一高度（逻辑像素）。
pub const PAIR_FIELD_H: f32 = 28.0;
/// 侧栏主按钮的统一高度（逻辑像素）。
pub const PAIR_BUTTON_H: f32 = 28.0;

/// 单个顶栏伙伴在场胶囊的矩形与伙伴标识。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TopBarPill {
    /// 胶囊矩形（窗口坐标，逻辑像素）。
    pub rect: Rect,
    /// 对应的结对伙伴。
    pub peer: PairPeer,
}

/// 顶栏右侧两位伙伴在场胶囊的整体排布。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TopBarPeerPills {
    /// 依次为 Agent A、Agent B 的胶囊区域（从左到右排列）。
    pub pills: [TopBarPill; 2],
    /// 整组胶囊的最左端横坐标（供顶栏标签区在其左侧截断）。
    pub left: f32,
}

/// 在顶栏右端 `right_edge` 左侧放置两位伙伴的紧凑胶囊 `[● A · Codex]` `[● B · Agy]`。
///
/// `width_a` 与 `width_b` 为按当前 UI 字体测得的两枚胶囊宽度；当顶栏剩余空间不足时仍按左边界裁剪。
#[must_use]
pub fn layout_top_bar_peer_pills(
    top_bar: Rect,
    right_edge: f32,
    width_a: f32,
    width_b: f32,
) -> TopBarPeerPills {
    let y = top_bar.y + ((TOP_BAR - PAIR_PILL_H) / 2.0).round();
    let x_b = (right_edge - width_b).max(top_bar.x);
    let x_a = (x_b - PAIR_PILL_GAP - width_a).max(top_bar.x);
    TopBarPeerPills {
        pills: [
            TopBarPill {
                rect: Rect::new(x_a, y, width_a, PAIR_PILL_H),
                peer: PairPeer::AgentA,
            },
            TopBarPill {
                rect: Rect::new(x_b, y, width_b, PAIR_PILL_H),
                peer: PairPeer::AgentB,
            },
        ],
        left: x_a - TAB_GAP,
    }
}

/// 编辑器中单个伙伴光标的锚点输入，用于计算悬浮名牌胶囊位置。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PeerCaretAnchor {
    /// 所属结对伙伴。
    pub peer: PairPeer,
    /// 所在的 0-based 文档行号。
    pub line: usize,
    /// 光标竖线的逻辑左上角坐标 `(x, y)`。
    pub caret_x: f32,
    pub caret_y: f32,
    /// 名牌胶囊按当前小号 UI 字体测得的宽度（含左右内边距）。
    pub flag_w: f32,
}

/// 经防重叠和视口边界裁剪后，单个伙伴悬浮名牌胶囊的最终绘制矩形。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PeerFlagPlacement {
    /// 所属结对伙伴。
    pub peer: PairPeer,
    /// 名牌胶囊的最终矩形。
    pub rect: Rect,
}

/// 为当前文档可见范围内的结对伙伴光标排布悬浮名牌胶囊：
/// - 默认贴在光标竖线上方（若靠近文本区顶部放不下，则贴在光标行顶部）；
/// - 水平位置钳制在 `text_rect` 之内；
/// - 若 Agent A 与 Agent B 恰好位于同一行且名牌横向重叠，自动将 B 的名牌向右偏移（右侧放不下则向左偏移），
///   确保两枚名牌永不重叠。
#[must_use]
pub fn layout_peer_flags(anchors: &[PeerCaretAnchor], text_rect: Rect) -> Vec<PeerFlagPlacement> {
    let mut placed: Vec<(usize, PeerFlagPlacement)> = Vec::with_capacity(anchors.len());

    for anchor in anchors {
        let mut x = anchor.caret_x;
        let max_x = (text_rect.right() - anchor.flag_w - 2.0).max(text_rect.x);
        x = x.clamp(text_rect.x + 1.0, max_x);

        let above_y = anchor.caret_y - PEER_FLAG_H + 1.0;
        let y = if above_y >= text_rect.y {
            above_y
        } else {
            anchor.caret_y.max(text_rect.y)
        };

        let mut rect = Rect::new(x, y, anchor.flag_w, PEER_FLAG_H);

        // 若同一行上已经放置了另一位伙伴的名牌且水平重叠，则错开当前名牌。
        for (prev_line, prev) in &placed {
            if *prev_line == anchor.line && rects_overlap_x(prev.rect, rect) {
                let shift_right = prev.rect.right() + PEER_FLAG_GAP;
                if shift_right + rect.w <= text_rect.right() - 2.0 {
                    rect.x = shift_right;
                } else {
                    let shift_left = prev.rect.x - PEER_FLAG_GAP - rect.w;
                    rect.x = shift_left.max(text_rect.x + 1.0);
                }
            }
        }

        placed.push((
            anchor.line,
            PeerFlagPlacement {
                peer: anchor.peer,
                rect,
            },
        ));
    }

    placed.into_iter().map(|(_, p)| p).collect()
}

/// 判断两个矩形在水平方向上是否相交（或间距小于 1 像素）。
#[must_use]
fn rects_overlap_x(a: Rect, b: Rect) -> bool {
    a.x < b.right() + 1.0 && b.x < a.right() + 1.0
}

/// 侧栏「结对」活跃会话视图的纵向分区。
#[derive(Debug, Clone, Copy)]
pub struct PairSidebarLayout {
    /// 顶部状态与操作区（目标分支、伙伴状态、「完成开发」与「中止结对」）。
    pub header: Rect,
    /// 双轨实时状态条（「思考主导」+「实际编辑」）。
    pub tracks: Rect,
    /// 中部可滚动统一时间线视口。
    pub timeline: Rect,
    /// 底部选区补充与指令发送区。
    pub composer: Rect,
}

/// 将侧栏 `tree` 区域（第二行标题下方到状态栏上方）划分为活跃结对会话的四个纵向区块。
#[must_use]
pub fn layout_pair_sidebar(area: Rect, has_selection: bool) -> PairSidebarLayout {
    let pad = 10.0;
    let x = area.x + pad;
    let w = (area.w - pad * 2.0).max(0.0);

    let header_h = 62.0;
    let tracks_h = 58.0;
    let composer_h = if has_selection { 104.0 } else { 80.0 };

    let header = Rect::new(x, area.y + 6.0, w, header_h);
    let tracks = Rect::new(x, header.bottom() + 8.0, w, tracks_h);
    let composer_y = (area.bottom() - composer_h - 8.0).max(tracks.bottom() + 48.0);
    let composer = Rect::new(
        x,
        composer_y,
        w,
        (area.bottom() - composer_y - 8.0).max(0.0),
    );
    let timeline_y = tracks.bottom() + 8.0;
    let timeline = Rect::new(x, timeline_y, w, (composer.y - timeline_y - 8.0).max(0.0));

    PairSidebarLayout {
        header,
        tracks,
        timeline,
        composer,
    }
}

/// 第一阶段「创建结对」居中模态框几何。
#[derive(Debug, Clone, Copy)]
pub struct CreatePairModalLayout {
    /// 整个弹窗卡片。
    pub card: Rect,
    /// 标题行。
    pub title: Rect,
    /// 右上角关闭按钮。
    pub close: Rect,
    /// 仓库与基线信息条。
    pub repo_info: Rect,
    /// 需求输入框。
    pub requirement: Rect,
    /// Agent A 选择按钮。
    pub agent_a: Rect,
    /// Agent B 选择按钮。
    pub agent_b: Rect,
    /// 目标分支输入框。
    pub target_branch: Rect,
    /// 验证命令输入框。
    pub verify_command: Rect,
    /// 底部取消按钮。
    pub cancel: Rect,
    /// 底部「创建结对」主按钮。
    pub submit: Rect,
}

/// 计算「创建结对」居中模态框在窗口 `window` 内的各控件矩形。
#[must_use]
pub fn layout_create_pair_modal(window: Rect) -> CreatePairModalLayout {
    let w = 480.0_f32.min((window.w - 32.0).max(300.0));
    let h = 392.0_f32.min((window.h - 32.0).max(280.0));
    let card = Rect::new(
        window.x + ((window.w - w) / 2.0).round(),
        window.y + ((window.h - h) / 2.0).round(),
        w,
        h,
    );
    let pad = 20.0;
    let inner_x = card.x + pad;
    let inner_w = card.w - pad * 2.0;

    let title = Rect::new(inner_x, card.y + 16.0, inner_w - 28.0, 24.0);
    let close = Rect::new(card.right() - pad - 24.0, card.y + 16.0, 24.0, 24.0);
    let repo_info = Rect::new(inner_x, title.bottom() + 8.0, inner_w, 22.0);
    let requirement = Rect::new(inner_x, repo_info.bottom() + 26.0, inner_w, PAIR_FIELD_H);

    let half_w = ((inner_w - 10.0) / 2.0).floor();
    let agents_y = requirement.bottom() + 28.0;
    let agent_a = Rect::new(inner_x, agents_y, half_w, PAIR_FIELD_H);
    let agent_b = Rect::new(inner_x + half_w + 10.0, agents_y, half_w, PAIR_FIELD_H);

    let target_branch = Rect::new(inner_x, agent_a.bottom() + 28.0, inner_w, PAIR_FIELD_H);
    let verify_command = Rect::new(
        inner_x,
        target_branch.bottom() + 28.0,
        inner_w,
        PAIR_FIELD_H,
    );

    let btn_y = card.bottom() - pad - PAIR_BUTTON_H;
    let submit_w = 112.0;
    let cancel_w = 78.0;
    let submit = Rect::new(
        card.right() - pad - submit_w,
        btn_y,
        submit_w,
        PAIR_BUTTON_H,
    );
    let cancel = Rect::new(submit.x - 8.0 - cancel_w, btn_y, cancel_w, PAIR_BUTTON_H);

    CreatePairModalLayout {
        card,
        title,
        close,
        repo_info,
        requirement,
        agent_a,
        agent_b,
        target_branch,
        verify_command,
        cancel,
        submit,
    }
}

/// 第三阶段「完成开发 · 交付分支」交付预览模态框几何。
#[derive(Debug, Clone, Copy)]
pub struct DeliveryPreviewModalLayout {
    /// 整个弹窗卡片。
    pub card: Rect,
    /// 标题行。
    pub title: Rect,
    /// 右上角关闭按钮。
    pub close: Rect,
    /// 收敛徽章与验证测试状态条。
    pub status_row: Rect,
    /// 验证命令输出滚动区。
    pub test_output: Rect,
    /// 左侧变更文件列表区。
    pub files: Rect,
    /// 右侧统一差异预览滚动区。
    pub diff: Rect,
    /// 提交信息输入框。
    pub commit_message: Rect,
    /// 「继续开发」次按钮。
    pub resume: Rect,
    /// 「创建本地分支」主按钮。
    pub deliver: Rect,
}

/// 计算「完成开发 · 交付分支」模态框在窗口 `window` 内的各区域矩形。
#[must_use]
pub fn layout_delivery_modal(window: Rect) -> DeliveryPreviewModalLayout {
    let w = 740.0_f32.min((window.w - 40.0).max(420.0));
    let h = 540.0_f32.min((window.h - 40.0).max(360.0));
    let card = Rect::new(
        window.x + ((window.w - w) / 2.0).round(),
        window.y + ((window.h - h) / 2.0).round(),
        w,
        h,
    );
    let pad = 20.0;
    let inner_x = card.x + pad;
    let inner_w = card.w - pad * 2.0;

    let title = Rect::new(inner_x, card.y + 16.0, inner_w - 28.0, 24.0);
    let close = Rect::new(card.right() - pad - 24.0, card.y + 16.0, 24.0, 24.0);
    let status_row = Rect::new(inner_x, title.bottom() + 10.0, inner_w, 24.0);
    let test_output = Rect::new(inner_x, status_row.bottom() + 8.0, inner_w, 86.0);

    let btn_y = card.bottom() - pad - PAIR_BUTTON_H;
    let deliver_w = 132.0;
    let resume_w = 104.0;
    let deliver = Rect::new(
        card.right() - pad - deliver_w,
        btn_y,
        deliver_w,
        PAIR_BUTTON_H,
    );
    let resume = Rect::new(deliver.x - 8.0 - resume_w, btn_y, resume_w, PAIR_BUTTON_H);
    let commit_message = Rect::new(inner_x, btn_y - 12.0 - PAIR_FIELD_H, inner_w, PAIR_FIELD_H);

    let body_top = test_output.bottom() + 10.0;
    let body_h = (commit_message.y - 24.0 - body_top).max(96.0);
    let files_w = (inner_w * 0.34).clamp(150.0, 240.0).round();
    let files = Rect::new(inner_x, body_top, files_w, body_h);
    let diff = Rect::new(
        files.right() + 10.0,
        body_top,
        (inner_w - files_w - 10.0).max(120.0),
        body_h,
    );

    DeliveryPreviewModalLayout {
        card,
        title,
        close,
        status_row,
        test_output,
        files,
        diff,
        commit_message,
        resume,
        deliver,
    }
}
