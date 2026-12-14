//! 顶栏右侧伙伴在场胶囊（`[● A · Codex]` `[● B · Agy]`）与 Winc CPUI 实时协同点击跟随伙伴切换。
//!
//! 仅在结对会话活跃且处于前台窗格时显示；点击任一胶囊即可切换跟随该伙伴，跟随中的胶囊以
//! 伙伴色描边和微亮底色突出显示。

use cpui_render::{Color, Frame, Rect};
use winc_i18n::t;
use wincco_pair::{PairPeer, PeerActivityKind};

use super::peer_colors;
use crate::app::{App, Hover, pair::PairHover};
use crate::icons;
use crate::keymap::Action;
use crate::layout::with_key;
use crate::theme::{Palette, RADIUS_TAB};
use crate::view::{center, draw_button, ui_text_small};

/// 绘制窗口右上角固定的 Agent 结对开关按钮（`icons::pair` / `Users`）：
/// 展开时使用 `p.text`，收起时使用 `p.text_muted`，收起且任意标签存在活跃/同步/验证任务时
/// 在右上角绘制 `4×4` `R2` `p.accent` 状态圆点。按窗口坐标绘制，收放动画期间原位不动。
pub(in crate::view) fn draw_pair_button(app: &App, frame: &mut Frame<'_>) {
    let button = app.layout.pair.button;
    if button.w <= 0.0 || !app.pair_enabled() {
        return;
    }
    let p = &*app.palette;
    let window = app.layout.window;
    let hovered = app.pointer.hover == Hover::Pair(PairHover::Button);
    draw_button(frame, p, button, window, hovered, false);
    let open = app.pair_panel_shown();
    let color = if open || hovered {
        p.text
    } else {
        p.text_muted
    };
    icons::pair(frame, center(button), color, window);
    if !open && app.pair.has_active_or_busy_session() {
        let dot = Rect::new(button.right() - 6.0, button.y + 2.0, 4.0, 4.0);
        frame.rect_clipped(dot, 2.0, p.accent, window);
    }
}

/// 返回结对悬停部位对应的提示气泡区域与文案。
pub(in crate::view) fn pair_tooltip(app: &App, hit: PairHover) -> Option<(Rect, String)> {
    match hit {
        PairHover::Button => {
            let rect = app.layout.pair.button;
            if rect.w <= 0.0 {
                return None;
            }
            let label = if app.pair_panel_shown() {
                t!("pair-panel-hide")
            } else {
                t!("pair-panel-show")
            };
            Some((rect, with_key(label, Some(Action::ShowPair))))
        }
        PairHover::Divider | PairHover::Pill(_) => None,
    }
}

/// 计算「正在跟随」状态下顶栏伙伴胶囊内底色的不透明合成色：在 `p.editor_bg` 上按主题明暗叠加
/// 伙伴色，确保内底与 1px 伙伴色外框、左侧实心伙伴圆点及清晰文本之间保持明确对比度。
#[must_use]
pub(in crate::view) fn following_pill_fill(p: &Palette, peer_bg: Color) -> Color {
    crate::view::workspace::panel::over(
        p.editor_bg,
        peer_bg.alpha(if p.dark { 0.24 } else { 0.16 }),
    )
}

/// 直接按 `app.layout.pair.pills` 绘制当前聚焦窗格标签栏右侧的协作在场胶囊并登记点击区域。
pub(in crate::view) fn draw_pair_top_bar_pills(app: &mut App, frame: &mut Frame<'_>) {
    if !app.pair_active() || app.panes.drawing_background {
        return;
    }
    let Some(pills) = app.layout.pair.pills else {
        return;
    };

    let label_a = app.pair.peer_pill_label(PairPeer::AgentA);
    let label_b = app.pair.peer_pill_label(PairPeer::AgentB);
    let following = app.pair.follow.following();
    let presences = app.pair.active_snapshot().map(|s| s.presences.clone());
    let clip = pills.clip;
    for (pill, label) in pills.pills.into_iter().zip([label_a, label_b]) {
        let (peer_bg, _) = peer_colors(app, pill.peer);
        let p = &*app.palette;
        let is_following = following == Some(pill.peer);
        let hovered = app.pointer.hover == Hover::Pair(PairHover::Pill(pill.peer));
        let active_dot = presences.as_ref().is_some_and(|ps| {
            let idx = usize::from(pill.peer == PairPeer::AgentB);
            ps[idx].activity_kind != PeerActivityKind::Idle
        });

        let fill = if is_following {
            following_pill_fill(p, peer_bg)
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

        let hit_rect = pill.rect.intersect(clip);
        if hit_rect.w > 0.0 && hit_rect.h > 0.0 {
            app.pair.top_bar_pills.push((hit_rect, pill.peer));
        }
    }
}

#[cfg(test)]
mod tests {
    use cpui_render::{Font, FontSystem};

    use super::following_pill_fill;
    use crate::theme::{DARK, LIGHT, SETTINGS_GLYPH_PAD};
    use crate::view::pair::panel::{recipient_popup_padding, recipient_popup_width};

    #[test]
    fn following_pill_fill_composites_opaquely_and_stays_distinct_from_peer_dot() {
        for palette in [&DARK, &LIGHT] {
            for &(peer_bg, _) in &palette.badges {
                let fill = following_pill_fill(palette, peer_bg);
                assert!(
                    (fill.a - 1.0).abs() < f32::EPSILON,
                    "跟随胶囊内底必须为不透明合成色，避免叠加在边框底色上变实心"
                );
                assert_ne!(fill, peer_bg, "跟随胶囊内底必须与左侧伙伴圆点颜色明显区分");
                assert_ne!(
                    fill, palette.editor_bg,
                    "跟随胶囊内底应在编辑器底色上带有可见的伙伴色染色"
                );
                let expected = crate::view::workspace::panel::over(
                    palette.editor_bg,
                    peer_bg.alpha(if palette.dark { 0.24 } else { 0.16 }),
                );
                assert_eq!(fill, expected);
            }
        }
    }

    #[test]
    fn recipient_popup_width_fits_cjk_and_latin_labels_without_false_truncation() {
        let config = winc_config::Config::default();
        let fonts = FontSystem::new(&crate::app::font_set(&config)).expect("load font system");
        let ui_size = 13.0_f32;
        let padding = recipient_popup_padding();
        assert_eq!(padding, 10.0 + 16.0 + SETTINGS_GLYPH_PAD);

        // 模拟 `controls::popup_value` 内部可用文字宽度：`(rect.w - 10.0 - SETTINGS_GLYPH_PAD) - 16.0`。
        let popup_text_room = |rect_w: f32| (rect_w - 10.0 - SETTINGS_GLYPH_PAD).max(0.0) - 16.0;

        for label in [
            "双方",
            "凌风",
            "织雾",
            "Both",
            "凌风 · Codex",
            "LongAgentNameWithLatinAnd中文",
        ] {
            let text_w = fonts.measure(Font::ui(ui_size), label);
            let avail_rec = 360.0_f32;
            let rec_w = recipient_popup_width(text_w, avail_rec);
            assert!(
                popup_text_room(rec_w) >= text_w,
                "标签 `{label}`（宽 {text_w:.2}px）在控件宽 {rec_w:.2}px 下不得被 controls::popup_value 误截断"
            );
            assert!(rec_w <= avail_rec);
        }

        // 长名称超过旧版 140px 硬编码上限时，只要 `avail_rec` 允许就不应被硬截断在 140px。
        let wide_label = "LongAgentNameWithLatinAnd中文";
        let wide_text_w = fonts.measure(Font::ui(ui_size), wide_label);
        let wide_rec_w = recipient_popup_width(wide_text_w, 360.0);
        assert!(wide_rec_w > 140.0);

        // 窄容器时按 `avail_rec` 安全上限裁剪。
        assert_eq!(recipient_popup_width(wide_text_w, 96.0), 96.0);
    }
}
