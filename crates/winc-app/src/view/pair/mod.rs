//! 结对编程 CPUI 绘制模块：侧栏视图、Zed 风格编辑器远端协同叠加层、顶栏伙伴胶囊及阶段对话框。
//!
//! 全部视觉元素严格复用 Winc 的 [`Palette`] 语义色、`badges` 主题自适应色板、[`ViewFonts`]、
//! [`RADIUS_ISLAND`] / [`RADIUS_ROW`] 与 `cpui-icons`。

pub(in crate::view) mod editor_overlay;
pub(in crate::view) mod modal;
pub(in crate::view) mod sidebar;
pub(crate) mod top_bar;

use cpui_render::{Color, Font, Frame, Rect, Stroke};
use wincco_pair::PairPeer;

use super::*;
use crate::app::pair::{PairFieldId, PairHit};

/// Agent A 在 `Palette::badges` 中的蓝色索引（深浅 16 套主题自适应）。
const AGENT_A_BADGE_INDEX: usize = 5;
/// Agent B 在 `Palette::badges` 中的青绿/翡翠色索引（深浅 16 套主题自适应）。
const AGENT_B_BADGE_INDEX: usize = 4;

/// 返回指定伙伴在当前主题 [`Palette`] 下的 `(胶囊底色/强调色, 胶囊文字色)`。
#[must_use]
pub(in crate::view) fn peer_colors(p: &Palette, peer: PairPeer) -> (Color, Color) {
    let idx = match peer {
        PairPeer::AgentA => AGENT_A_BADGE_INDEX,
        PairPeer::AgentB => AGENT_B_BADGE_INDEX,
    };
    p.badges[idx % p.badges.len()]
}

/// 在侧栏顶部视图切换器中绘制「结对」线性图标（双人协同圆点与连弧，笔宽与其余侧栏图标一致）。
pub(in crate::view) fn draw_pair_tab_icon(
    frame: &mut Frame<'_>,
    center: (f32, f32),
    scale: f32,
    color: Color,
    clip: Rect,
) {
    let (cx, cy) = center;
    let s = scale;
    let dot = 3.2 * s;
    let left_head = Rect::new(cx - 4.2 * s, cy - 4.0 * s, dot, dot);
    let right_head = Rect::new(cx + 1.0 * s, cy - 4.0 * s, dot, dot);
    frame.rect_clipped(left_head, dot / 2.0, color, clip);
    frame.rect_clipped(right_head, dot / 2.0, color, clip);

    let stroke = 1.25 * s;
    let shapes = [
        Stroke::Line(cx - 5.2 * s, cy + 4.2 * s, cx - 4.2 * s, cy + 1.4 * s),
        Stroke::Line(cx - 4.2 * s, cy + 1.4 * s, cx - 1.2 * s, cy + 1.4 * s),
        Stroke::Line(cx - 1.2 * s, cy + 1.4 * s, cx - 0.2 * s, cy + 4.2 * s),
        Stroke::Line(cx + 0.2 * s, cy + 4.2 * s, cx + 1.2 * s, cy + 1.4 * s),
        Stroke::Line(cx + 1.2 * s, cy + 1.4 * s, cx + 4.2 * s, cy + 1.4 * s),
        Stroke::Line(cx + 4.2 * s, cy + 1.4 * s, cx + 5.2 * s, cy + 4.2 * s),
    ];
    frame.stroke(&shapes, stroke, color, clip);
}

/// 绘制主按钮或次按钮并记录点击命中。
#[allow(clippy::too_many_arguments)]
pub(in crate::view) fn draw_pair_button(
    app: &mut App,
    frame: &mut Frame<'_>,
    rect: Rect,
    text: &str,
    primary: bool,
    disabled: bool,
    clip: Rect,
    hit: PairHit,
) {
    let (x, y) = app.mouse_position();
    let hovered = !disabled && rect.contains(x, y);
    let p = &*app.palette;
    let (bg, fg, border) = if primary {
        let base = if disabled {
            p.accent_fill.alpha(p.accent_fill.a * 0.5)
        } else if hovered {
            p.accent
        } else {
            p.accent_fill
        };
        (base, p.text_on_accent, None)
    } else {
        let base = if hovered { p.hover } else { p.group_bg };
        let text_c = if disabled { p.text_dim } else { p.text };
        (base, text_c, Some(p.border))
    };

    if let Some(edge) = border {
        frame.rect_clipped(rect, RADIUS_ROW, edge, clip);
        frame.rect_clipped(rect.inset(1.0, 1.0), (RADIUS_ROW - 1.0).max(0.0), bg, clip);
    } else {
        frame.rect_clipped(rect, RADIUS_ROW, bg, clip);
    }

    let font = Font::ui(app.fonts.ui_small);
    let shown = ellipsize(frame, text, app.fonts.ui_small, (rect.w - 12.0).max(0.0));
    let tw = frame.measure(font, &shown);
    let tx = rect.x + ((rect.w - tw) / 2.0).max(6.0);
    ui_text_small(frame, app, tx, rect, &shown, fg, rect.intersect(clip));

    if !disabled {
        app.pair.push_hit(rect.intersect(clip), hit);
    }
}

/// 绘制带 Winc 原生焦点圈与单行 [`TextField`] 编辑能力的输入框，并记录点击命中。
#[allow(clippy::too_many_arguments)]
pub(in crate::view) fn draw_pair_input(
    app: &mut App,
    frame: &mut Frame<'_>,
    rect: Rect,
    base: Color,
    field_id: PairFieldId,
    placeholder: &str,
    error: bool,
    clip: Rect,
) {
    let focused = app.focus == crate::app::Focus::Pair && app.pair.active_field == field_id;
    field_box(app, frame, rect, base, focused, error);

    let inner = rect.inset(8.0, 2.0).intersect(clip);
    let mut field = std::mem::take(app.pair.field_mut(field_id));
    let caret = draw_bar_field(app, frame, inner, &mut field, placeholder, focused);
    *app.pair.field_mut(field_id) = field;
    if let Some(caret) = caret {
        app.ime.cursor = Some(caret);
    }
    app.pair
        .push_hit(rect.intersect(clip), PairHit::Field(field_id));
}

/// 绘制带圆角外框的小标签胶囊，返回胶囊右端横坐标。
#[allow(clippy::too_many_arguments)]
pub(in crate::view) fn draw_pill_tag(
    app: &App,
    frame: &mut Frame<'_>,
    x: f32,
    y: f32,
    h: f32,
    text: &str,
    bg: Color,
    fg: Color,
    clip: Rect,
) -> f32 {
    let w = (frame.measure(Font::ui(app.fonts.ui_small), text) + 12.0).ceil();
    let rect = Rect::new(x, y, w, h);
    frame.rect_clipped(rect, h / 2.0, bg, clip);
    ui_text_small(
        frame,
        app,
        rect.x + 6.0,
        rect,
        text,
        fg,
        rect.intersect(clip),
    );
    rect.right()
}

/// 绘制打开中的结对模态对话框（在 `view::draw` 浮层阶段调用）。
pub(in crate::view) fn draw_pair_modals(app: &mut App, frame: &mut Frame<'_>) {
    modal::draw(app, frame);
}
