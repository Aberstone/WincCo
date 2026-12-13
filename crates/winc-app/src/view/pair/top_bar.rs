//! 顶栏右侧伙伴在场胶囊（`[● A · Codex]` `[● B · Agy]`）与 Winc CPUI 实时协同点击跟随伙伴切换。
//!
//! 仅在结对会话活跃且处于前台窗格时显示；点击任一胶囊即可切换跟随该伙伴，跟随中的胶囊以
//! 伙伴色描边和微亮底色突出显示。

use cpui_render::{Font, Frame, Rect};
use wincco_pair::{PairPeer, PeerActivityKind};

use super::peer_colors;
use crate::app::App;
use crate::layout::pair::{PAIR_PILL_GAP, layout_top_bar_peer_pills};
use crate::theme::{RADIUS_TAB, TAB_GAP};
use crate::view::ui_text_small;

/// 计算顶栏伙伴胶囊在当前字体下所需的总宽度（含间距与右侧标签间隔），供布局预留空间。
#[must_use]
pub(crate) fn top_bar_pills_reserved_width(app: &App) -> f32 {
    if !app.pair_active() {
        return 0.0;
    }
    let approx_char = app.fonts.ui_small * 0.62;
    let w_a = (app.pair.peer_pill_label(PairPeer::AgentA).chars().count() as f32 * approx_char
        + 26.0)
        .ceil();
    let w_b = (app.pair.peer_pill_label(PairPeer::AgentB).chars().count() as f32 * approx_char
        + 26.0)
        .ceil();
    w_a + PAIR_PILL_GAP + w_b + TAB_GAP + 4.0
}

/// 绘制顶栏右侧的 `[● A · Codex]` `[● B · Agy]` 协作在场胶囊并记录点击区域。
pub(in crate::view) fn draw_pair_top_bar_pills(app: &mut App, frame: &mut Frame<'_>) {
    if !app.pair_active() || app.panes.drawing_background {
        return;
    }

    let label_a = app.pair.peer_pill_label(PairPeer::AgentA);
    let label_b = app.pair.peer_pill_label(PairPeer::AgentB);
    let font = Font::ui(app.fonts.ui_small);
    let w_a = (frame.measure(font, &label_a) + 24.0).ceil();
    let w_b = (frame.measure(font, &label_b) + 24.0).ceil();

    // 放在顶栏右侧已有按钮（预览 / 浏览器 / 运行 / 窗口结对开关 / 窗口按钮）的左侧。
    let mut right_edge = app.layout.top_bar.right() - 8.0;
    for candidate in [
        app.layout.pair_button,
        app.layout.controls,
        app.layout.preview,
        app.layout.browser,
        app.layout.run_file,
        app.layout.terminal_return,
    ] {
        if candidate.w > 0.0 && candidate.x < app.layout.top_bar.right() {
            right_edge = right_edge.min(candidate.x - TAB_GAP);
        }
    }

    let pills = layout_top_bar_peer_pills(app.layout.top_bar, right_edge, w_a, w_b);
    let (mx, my) = app.pair_mouse_position();
    let following = app.pair.follow.following();
    let presences = app.pair.active_snapshot().map(|s| s.presences.clone());
    let clip = app.layout.top_bar;
    for (pill, label) in pills.pills.into_iter().zip([label_a, label_b]) {
        let (peer_bg, _) = peer_colors(app, pill.peer);
        let p = &*app.palette;
        let is_following = following == Some(pill.peer);
        let hovered = pill.rect.contains(mx, my);
        let active_dot = presences.as_ref().is_some_and(|ps| {
            let idx = usize::from(pill.peer == PairPeer::AgentB);
            ps[idx].activity_kind != PeerActivityKind::Idle
        });

        let fill = if is_following {
            peer_bg.alpha(if p.dark { 0.24 } else { 0.16 })
        } else if hovered {
            p.hover
        } else {
            p.group_bg
        };
        let border = if is_following { peer_bg } else { p.border };

        frame.rect_clipped(pill.rect, RADIUS_TAB, border, clip);
        frame.rect_clipped(
            pill.rect.inset(1.0, 1.0),
            (RADIUS_TAB - 1.0).max(0.0),
            fill,
            clip,
        );

        let dot_size = 6.0;
        let dot_rect = Rect::new(
            pill.rect.x + 7.0,
            pill.rect.y + (pill.rect.h - dot_size) / 2.0,
            dot_size,
            dot_size,
        );
        let dot_color = if active_dot || is_following {
            peer_bg
        } else {
            peer_bg.alpha(0.5)
        };
        frame.rect_clipped(dot_rect, dot_size / 2.0, dot_color, clip);

        let text_color = if is_following || hovered {
            p.text
        } else {
            p.text_muted
        };
        ui_text_small(
            frame,
            app,
            dot_rect.right() + 6.0,
            pill.rect,
            &label,
            text_color,
            pill.rect.intersect(clip),
        );

        app.pair.top_bar_pills.push((pill.rect, pill.peer));
    }
}
