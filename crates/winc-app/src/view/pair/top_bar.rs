//! 顶栏右侧伙伴在场胶囊（`[● A · Codex]` `[● B · Agy]`）与 Winc CPUI 实时协同点击跟随伙伴切换。
//!
//! 仅在结对会话活跃且处于前台窗格时显示；点击任一胶囊即可切换跟随该伙伴，跟随中的胶囊以
//! 伙伴色描边和微亮底色突出显示。

use cpui_render::{Color, Frame, Rect};
use wincco_pair::{PairPeer, PeerActivityKind};

use super::peer_colors;
use crate::app::App;
use crate::theme::{Palette, RADIUS_TAB};
use crate::view::ui_text_small;

/// 计算「正在跟随」状态下顶栏伙伴胶囊内底色的不透明合成色：在 `p.editor_bg` 上按主题明暗叠加
/// 伙伴色，确保内底与 1px 伙伴色外框、左侧实心伙伴圆点及清晰文本之间保持明确对比度。
#[must_use]
pub(in crate::view) fn following_pill_fill(p: &Palette, peer_bg: Color) -> Color {
    crate::view::workspace::panel::over(
        p.editor_bg,
        peer_bg.alpha(if p.dark { 0.24 } else { 0.16 }),
    )
}

/// 返回当前聚焦窗格标签栏整行的裁剪矩形（同时兼容窗口顶栏与上下分栏中的下方聚焦窗格）。
#[must_use]
pub(in crate::view) fn pill_bar_clip(app: &App) -> Rect {
    Rect::new(
        app.layout.editor.x,
        app.layout.tabs.y,
        app.layout.editor.w,
        app.layout.tabs.h,
    )
}

/// 直接按 `app.layout.pair_pills` 绘制当前聚焦窗格标签栏右侧的协作在场胶囊并登记点击区域。
pub(in crate::view) fn draw_pair_top_bar_pills(app: &mut App, frame: &mut Frame<'_>) {
    if !app.pair_active() || app.panes.drawing_background {
        return;
    }
    let Some(pills) = app.layout.pair_pills else {
        return;
    };

    let label_a = app.pair.peer_pill_label(PairPeer::AgentA);
    let label_b = app.pair.peer_pill_label(PairPeer::AgentB);
    let (mx, my) = app.pair_mouse_position();
    let following = app.pair.follow.following();
    let presences = app.pair.active_snapshot().map(|s| s.presences.clone());
    let clip = pill_bar_clip(app);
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

        app.pair.top_bar_pills.push((pill.rect, pill.peer));
    }
}

#[cfg(test)]
mod tests {
    use cpui_render::{Font, FontSystem, Rect};

    use super::{following_pill_fill, pill_bar_clip};
    use crate::app::App;
    use crate::theme::{DARK, LIGHT, SETTINGS_GLYPH_PAD};
    use crate::view::pair::panel::{recipient_popup_padding, recipient_popup_width};

    #[test]
    fn pill_bar_clip_tracks_focused_lower_split_pane_tab_row() {
        let mut app = App::for_test(
            winc_editor::Editor::default(),
            winc_config::Config::default(),
        );
        app.layout.top_bar = Rect::new(246.0, 6.0, 1188.0, 40.0);
        app.layout.editor = Rect::new(246.0, 490.0, 1188.0, 380.0);
        app.layout.tabs = Rect::new(254.0, 450.0, 960.0, 40.0);

        let clip = pill_bar_clip(&app);
        assert_eq!(clip, Rect::new(246.0, 450.0, 1188.0, 40.0));
        assert!(clip.y >= app.layout.top_bar.bottom());
    }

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
