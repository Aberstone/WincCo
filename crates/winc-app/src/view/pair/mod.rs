//! 结对编程 CPUI 绘制模块：主编辑岛页面、左侧栏视图、Zed 风格编辑器远端协同叠加层、顶栏伙伴胶囊及弹窗。
//!
//! 全部视觉元素严格复用 Winc 的 [`Palette`] 语义色、`badges` 主题自适应色板、[`ViewFonts`]、
//! [`RADIUS_ISLAND`] / [`RADIUS_CARD`] / [`RADIUS_ROW`] 与 `cpui-icons`。

pub(in crate::view) mod editor_overlay;
pub(in crate::view) mod main_island;
pub(in crate::view) mod modal;
pub(in crate::view) mod sidebar;
pub(crate) mod top_bar;

use cpui_render::{Color, Font, Frame, Rect, Stroke};
use wincco_pair::PairPeer;

use super::*;
use crate::app::pair::{PairFieldId, PairHit};

/// Winc 设置组与主岛卡片圆角半径（与 `winc-agent-pair-clean.html` `--group-radius: 12px` 一致）。
pub(in crate::view) const RADIUS_GROUP: f32 = 12.0;

/// 返回指定伙伴在当前主题 [`Palette`] 下的 `(胶囊底色/强调色, 胶囊文字色)`（优先采用员工自定义徽章色）。
#[must_use]
pub(in crate::view) fn peer_colors(app: &App, peer: PairPeer) -> (Color, Color) {
    let p = &*app.palette;
    let idx = app.pair.peer_badge_index(peer);
    p.badges[idx % p.badges.len()]
}

/// 按徽章色下标返回 `(背景色, 徽章字色)`。
#[must_use]
pub(in crate::view) fn badge_colors(p: &Palette, badge_index: usize) -> (Color, Color) {
    p.badges[badge_index % p.badges.len()]
}

/// 绘制 Agent 头像徽章（自适应字号，使用 Winc 原生 `caps_label` 垂直居中，汉字与英文首字母均不裁顶）。
pub(in crate::view) fn draw_employee_badge(
    app: &App,
    frame: &mut Frame<'_>,
    rect: Rect,
    badge_index: usize,
    initial: &str,
    clip: Rect,
) {
    let (bg, fg) = badge_colors(&app.palette, badge_index);
    let radius = (rect.h * 0.25).clamp(6.0, 7.0);
    frame.rect_clipped(rect, radius, bg, clip);
    let size = (rect.h * 0.52).round().clamp(10.0, 14.0);
    let font = Font::ui(size);
    let tw = frame.measure(font, initial);
    let tx = rect.x + (rect.w - tw) / 2.0;
    caps_label(
        frame,
        app,
        size,
        (tx, rect),
        initial,
        fg,
        rect.intersect(clip),
    );
}

/// 绘制设置组内的内缩发丝分隔线（左右各内缩 `14px`）。
pub(in crate::view) fn draw_inset_separator(
    p: &Palette,
    frame: &mut Frame<'_>,
    group_rect: Rect,
    y: f32,
    clip: Rect,
) {
    let line = Rect::new(group_rect.x + 14.0, y, (group_rect.w - 28.0).max(0.0), 1.0);
    frame.rect_clipped(line, 0.0, p.separator, clip);
}

/// 绘制「Agent 结对」16px 线性图标（双 Agent 协同轮廓，笔宽与 `icons::git`/`terminal`/`server` 一致），
/// 同时用于侧栏顶部视图切换器与「首次设置」模块行。
pub(in crate::view) fn draw_pair_tab_icon(
    frame: &mut Frame<'_>,
    center: (f32, f32),
    scale: f32,
    color: Color,
    clip: Rect,
) {
    let (cx, cy) = center;
    let s = scale;
    let stroke = 1.25 * s;
    let shapes = [
        // 两位协同 Agent 的圆形轮廓
        Stroke::Circle(cx - 2.9 * s, cy - 2.4 * s, 2.0 * s),
        Stroke::Circle(cx + 2.9 * s, cy - 2.4 * s, 2.0 * s),
        // 左侧 Agent 肩线
        Stroke::Line(cx - 5.6 * s, cy + 4.4 * s, cx - 4.6 * s, cy + 1.4 * s),
        Stroke::Line(cx - 4.6 * s, cy + 1.4 * s, cx - 1.2 * s, cy + 1.4 * s),
        Stroke::Line(cx - 1.2 * s, cy + 1.4 * s, cx - 0.3 * s, cy + 4.4 * s),
        // 右侧 Agent 肩线
        Stroke::Line(cx + 0.3 * s, cy + 4.4 * s, cx + 1.2 * s, cy + 1.4 * s),
        Stroke::Line(cx + 1.2 * s, cy + 1.4 * s, cx + 4.6 * s, cy + 1.4 * s),
        Stroke::Line(cx + 4.6 * s, cy + 1.4 * s, cx + 5.6 * s, cy + 4.4 * s),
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
    let (x, y) = app.pair_mouse_position();
    let hovered = !disabled && rect.contains(x, y);
    let p = &*app.palette;
    let (bg, fg, border) = if primary {
        let base = if disabled {
            p.accent_fill.alpha(p.accent_fill.a * 0.48)
        } else if hovered {
            p.accent
        } else {
            p.accent_fill
        };
        (base, p.text_on_accent, None)
    } else {
        let base = if hovered { p.hover } else { p.group_bg };
        let text_c = if disabled { p.text_dim } else { p.text };
        (base, text_c, Some(p.separator))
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

/// 绘制无边框轻量文字按钮（悬停铺 `hover`，用于 `取消`、`移除`、`添加文件`、`管理员工 ›` 等）。
#[allow(clippy::too_many_arguments)]
pub(in crate::view) fn draw_ghost_button(
    app: &mut App,
    frame: &mut Frame<'_>,
    rect: Rect,
    text: &str,
    fg_normal: Color,
    clip: Rect,
    hit: PairHit,
) {
    let (mx, my) = app.pair_mouse_position();
    let hovered = rect.contains(mx, my);
    let p = &*app.palette;
    if hovered {
        frame.rect_clipped(rect, RADIUS_ROW, p.hover, clip);
    }
    let fg = if hovered { p.text } else { fg_normal };
    let font = Font::ui(app.fonts.ui_small);
    let shown = ellipsize(frame, text, app.fonts.ui_small, (rect.w - 10.0).max(0.0));
    let tw = frame.measure(font, &shown);
    let tx = rect.x + ((rect.w - tw) / 2.0).max(5.0);
    ui_text_small(frame, app, tx, rect, &shown, fg, rect.intersect(clip));
    app.pair.push_hit(rect.intersect(clip), hit);
}

/// 绘制带 Winc 原生焦点圈与单行/多行 [`TextField`] 编辑能力的输入框，并记录点击命中。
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
    let caret = if field.is_multiline() {
        let area = rect.inset(8.0, 6.0).intersect(clip);
        let wrap = wrap_area_field(app, frame, area.w.max(16.0), &mut field, focused);
        draw_area_field(app, frame, area, &mut field, wrap, placeholder, focused)
    } else {
        draw_bar_field(app, frame, inner, &mut field, placeholder, focused)
    };
    *app.pair.field_mut(field_id) = field;
    if let Some(caret) = caret {
        app.ime.cursor = Some(caret);
    }
    app.pair
        .push_hit(rect.intersect(clip), PairHit::Field(field_id));
}

/// 绘制设置行内嵌输入框（未聚焦时贴合 `group_bg`，悬停或聚焦时切换为 `editor_bg` + `accent` 焦点圈）。
#[allow(clippy::too_many_arguments)]
pub(in crate::view) fn draw_inline_setting_input(
    app: &mut App,
    frame: &mut Frame<'_>,
    rect: Rect,
    field_id: PairFieldId,
    placeholder: &str,
    clip: Rect,
) {
    let focused = app.focus == crate::app::Focus::Pair && app.pair.active_field == field_id;
    let (mx, my) = app.pair_mouse_position();
    let hovered = rect.contains(mx, my);
    let p = &*app.palette;
    if focused {
        field_box(app, frame, rect, p.editor_bg, true, false);
    } else if hovered {
        frame.rect_clipped(rect, RADIUS_ROW, p.editor_bg, clip);
    }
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

/// 绘制无独立外框的多行输入区（嵌入在组合需求卡片顶部，卡片本身持有焦点圈）。
pub(in crate::view) fn draw_frameless_multiline(
    app: &mut App,
    frame: &mut Frame<'_>,
    area: Rect,
    field_id: PairFieldId,
    placeholder: &str,
    clip: Rect,
) {
    let focused = app.focus == crate::app::Focus::Pair && app.pair.active_field == field_id;
    let visible = area.intersect(clip);
    let mut field = std::mem::take(app.pair.field_mut(field_id));
    let wrap = wrap_area_field(app, frame, area.w.max(16.0), &mut field, focused);
    let caret = draw_area_field(app, frame, visible, &mut field, wrap, placeholder, focused);
    *app.pair.field_mut(field_id) = field;
    if let Some(caret) = caret {
        app.ime.cursor = Some(caret);
    }
    app.pair.push_hit(visible, PairHit::Field(field_id));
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
