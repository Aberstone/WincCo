//! Agent 结对编程与上游宿主模块的薄挂钩实现。
//!
//! 将窗口布局、鼠标命中/点击/滚轮/指针、键盘输入、标签关闭与设置页切换等结对专属逻辑
//! 集中在此子模块中，使上游 `winc-app` 宿主文件仅保留 1–3 行转发调用。

use cpui_render::Rect;
use wincco_pair::PairPeer;
use winit::event::{KeyEvent, MouseButton, MouseScrollDelta};
use winit::window::CursorIcon;

use super::PairState;
use crate::app::input::mouse::Target;
use crate::app::{App, Drag, Focus, Hover};
use crate::layout::{Scrollbar, SettingsPage};
use crate::theme::{BUTTON, ISLAND_MARGIN, TAB_GAP};

/// Agent 结对界面中可悬停与命中的窗口级和标签栏交互部位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairHover {
    /// 窗口右上角固定的 Agent 结对面板开关按钮。
    Button,
    /// Agent 结对右侧面板左边缘 6px 竖向分隔条。
    Divider,
    /// 聚焦窗格标签栏右侧的结对伙伴在场胶囊。
    Pill(PairPeer),
}

impl App {
    // ── 窗口顶栏与标签栏布局 ─────────────────────────────────────────────────

    /// 在窗口右上角放置固定位置的 Agent 结对面板开关按钮，并在其落入编辑区顶栏内时
    /// 为其收窄 `layout.tabs.w`。
    ///
    /// 有右端窗口控制组时位于 `controls` 左侧 12px，否则（macOS、Linux 左侧 CSD/原生 SSD
    /// 或全屏模式）贴窗口右端内缩 6px。
    pub(in crate::app) fn place_pair_window_button(&mut self, top: f32) {
        let shown = self.pair_enabled();
        let l = &mut self.layout;
        l.pair.button = if shown {
            let x = if l.controls.w > 0.0 {
                l.controls.x - 12.0 - BUTTON
            } else {
                l.window.right() - ISLAND_MARGIN - 6.0 - BUTTON
            };
            Rect::new(x, top, BUTTON, BUTTON)
        } else {
            Rect::default()
        };
        if l.pair.button.w > 0.0 && l.pair.button.x < l.top_bar.right() {
            let end = l.pair.button.x - TAB_GAP;
            if l.tabs.right() > end {
                l.tabs.w = (end - l.tabs.x).max(0.0);
            }
        }
    }

    /// 结对会话活跃且处于前台聚焦窗格时，在标签栏右端紧贴其余按钮左侧放置两位伙伴在场胶囊，
    /// 并从 `layout.tabs.w` 中扣减实际宽度；空间不足时自动隐藏，不与标签、`+`、`⌄` 重叠。
    pub(in crate::app) fn place_pair_pills(&mut self) {
        self.layout.pair.pills = None;
        let is_front_focused = self
            .panes
            .front
            .is_none_or(|f| f == self.editor.panes.focused);
        if !self.pair_active() || !is_front_focused || self.panes.drawing_background {
            return;
        }

        let label_a = self.pair.peer_pill_label(PairPeer::AgentA);
        let label_b = self.pair.peer_pill_label(PairPeer::AgentB);
        let w_a = self.pair_pill_width(&label_a);
        let w_b = self.pair_pill_width(&label_b);
        let total_w = w_a + crate::layout::pair::PAIR_PILL_GAP + w_b;

        let l = &mut self.layout;
        // 与 `place_terminal_return` 一致，至少为标签栏保留 `BUTTON * 3.0`（>= `2 * BUTTON + 2 * TAB_GAP`），
        // 确保溢出模式下 `+` 与 `⌄` 均有足够空间且绝不重叠；窄于该阈值时隐藏胶囊。
        let min_tabs_w = BUTTON * 3.0;
        if l.tabs.w < total_w + TAB_GAP + min_tabs_w {
            return;
        }

        let right_edge = l.tabs.right();
        let mut pills =
            crate::layout::pair::layout_top_bar_peer_pills(l.tabs, right_edge, w_a, w_b);
        // 在 `place_split` / `place_merge_panes` 收窄 `l.editor` 之前，捕获聚焦窗格完整的标签行裁剪区。
        pills.clip = Rect::new(l.editor.x, l.tabs.y, l.editor.w, l.tabs.h);
        l.pair.pills = Some(pills);
        l.tabs.w = (l.tabs.w - total_w - TAB_GAP).max(0.0);
    }

    // ── 鼠标命中测试与标题栏拖动排除 ─────────────────────────────────────────

    /// 将结对相关的客户区控件矩形追加到顶栏拖动排除列表（供 `caption_controls` 调用）。
    pub(in crate::app) fn pair_extend_caption_controls(&self, client: &mut Vec<Rect>) {
        client.push(self.layout.pair.button);
        client.push(self.layout.pair.divider);
        if self.pair_active() {
            client.extend(self.pair.top_bar_pills.iter().map(|(r, _)| *r));
        }
        if self.pair_panel_shown() {
            client.extend(self.pair.panel_hits.iter().map(|(r, _)| *r));
        }
    }

    /// 将聚焦窗格标签栏上的结对伙伴在场胶囊追加到 `tab_bar_controls` 列表。
    pub(in crate::app) fn pair_extend_tab_bar_controls(&self, controls: &mut Vec<Rect>) {
        if let Some(pills) = self.layout.pair.pills {
            controls.extend(pills.pills.iter().map(|pill| pill.rect));
        }
    }

    /// 检查窗口级结对开关按钮、右侧面板分隔条与时间线滚动条的命中目标。
    pub(in crate::app) fn pair_chrome_target_at(&self, x: f32, y: f32) -> Option<Target> {
        if self.pair_enabled() && self.layout.pair.button.contains(x, y) {
            return Some(Target::Pair(PairHover::Button));
        }
        if self.pair_panel_shown() && !self.pair.workspace_modal_open() {
            if self.layout.pair.divider.contains(x, y) {
                return Some(Target::Pair(PairHover::Divider));
            }
            if let Some(grab) = self.list_scrollbar_grab(Scrollbar::PairTimeline, x, y) {
                return Some(Target::Scrollbar(Scrollbar::PairTimeline, grab));
            }
        }
        None
    }

    /// 检查聚焦窗格标签栏右侧结对伙伴胶囊的命中目标。
    pub(in crate::app) fn pair_pill_target_at(
        &self,
        x: f32,
        y: f32,
        under_panel: bool,
    ) -> Option<Target> {
        if self.pair_active()
            && !under_panel
            && !self.pair.workspace_modal_open()
            && let Some(&(_, peer)) = self
                .pair
                .top_bar_pills
                .iter()
                .find(|(rect, _)| rect.contains(x, y))
        {
            return Some(Target::Pair(PairHover::Pill(peer)));
        }
        None
    }

    /// 判断顶栏内 `(x, y)` 是否命中结对客户区控件（含尚未重绘的胶囊排布或面板顶栏热区），
    /// 命中时阻止系统标题栏拖动。
    pub(in crate::app) fn pair_blocks_top_bar_drag(&self, x: f32, y: f32) -> bool {
        if self
            .layout
            .pair
            .pills
            .is_some_and(|pills| pills.pills.iter().any(|pill| pill.rect.contains(x, y)))
        {
            return true;
        }
        self.pair_panel_shown() && PairState::hit_index_in(&self.pair.panel_hits, x, y).is_some()
    }

    // ── 鼠标点击、滚轮与光标 ────────────────────────────────────────────────

    /// 设置浮层打开且无更高优先级浮层时拦截设置内结对下拉菜单点击；否则在编辑文本区按下时脱离
    /// 结对跟随。
    ///
    /// 返回 `true` 表示本次点击已由结对设置下拉菜单消费，调用方应直接返回。
    pub(in crate::app) fn pair_on_settings_mouse_press(
        &mut self,
        x: f32,
        y: f32,
        button: MouseButton,
    ) -> bool {
        if self.settings.open {
            if !self.overlays.has_dialog()
                && self.overlays.alert.is_none()
                && self.popup().is_none()
                && self.pair_handle_settings_dropdown_click(x, y, button)
            {
                self.reset_blink();
                self.request_redraw();
                return true;
            }
            return false;
        }
        if self.layout.text.contains(x, y) && !self.in_pair_panel(x, y) {
            self.pair_detach_follow();
        }
        false
    }

    /// 处理窗口级结对开关、右侧面板分隔条拖动/双击复位、时间线滚动条与工作区结对面板/模态点击
    /// （低于设置、对话框、窗口边缘调整区与 CSD 窗口控制按钮，高于编辑区）。
    pub(in crate::app) fn pair_on_workspace_mouse_press(
        &mut self,
        x: f32,
        y: f32,
        button: MouseButton,
    ) -> bool {
        let over_window_chrome = !self.pair.workspace_modal_open()
            && (self.resize_edge_at(x, y).is_some() || self.window_control_at(x, y).is_some());
        if over_window_chrome {
            return false;
        }
        if button == MouseButton::Left
            && !self.pair.workspace_modal_open()
            && self.pair_enabled()
            && self.layout.pair.button.contains(x, y)
        {
            self.click_pair_panel_button();
            return true;
        }
        if button == MouseButton::Left
            && self.pair_panel_shown()
            && !self.pair.workspace_modal_open()
            && self.layout.pair.divider.contains(x, y)
        {
            if self.click_count(x, y) == 2 {
                self.reset_pair_panel_width();
            } else {
                let size = self.layout.pair.panel.w;
                self.pointer.drag = Drag::PairPanelDivider { start: x, size };
            }
            return true;
        }
        if button == MouseButton::Left
            && let Some(grab) = self.list_scrollbar_grab(Scrollbar::PairTimeline, x, y)
        {
            self.grab_scrollbar(Scrollbar::PairTimeline, grab);
            return true;
        }
        self.pair_handle_workspace_click(x, y, button)
    }

    /// 分发 `Target::Pair` 命中后的左键单击动作。
    pub(in crate::app) fn pair_click_target(&mut self, hit: PairHover) {
        match hit {
            PairHover::Button => self.click_pair_panel_button(),
            PairHover::Divider => {}
            PairHover::Pill(peer) => self.pair_toggle_follow(peer),
        }
    }

    /// 处理鼠标滚轮事件：优先转发给结对浮层或面板；落在编辑区且不在结对面板内时脱离跟随。
    pub(in crate::app) fn pair_on_mouse_wheel(
        &mut self,
        x: f32,
        y: f32,
        delta: MouseScrollDelta,
    ) -> bool {
        let pair_dy = match delta {
            MouseScrollDelta::LineDelta(_, lines) => -lines * 42.0,
            MouseScrollDelta::PixelDelta(p) => {
                let scale = self
                    .frame
                    .renderer
                    .as_ref()
                    .map_or(1.0, |renderer| renderer.scale());
                -(p.y as f32) / scale
            }
        };
        if self.overlays.alert.is_none()
            && self.popup().is_none()
            && self.overlays.form_dialog.is_none()
            && self.pair_handle_wheel(x, y, pair_dy)
        {
            return true;
        }
        if !self.settings.open && self.layout.editor.contains(x, y) && !self.in_pair_panel(x, y) {
            self.pair_detach_follow();
        }
        false
    }

    /// 返回工作区级结对弹窗、面板或分隔条对应的鼠标指针（保留窗口边缘与侧栏分隔条优先级）。
    pub(in crate::app) fn pair_workspace_cursor(
        &self,
        x: f32,
        y: f32,
        on_sidebar_splitter: bool,
    ) -> Option<CursorIcon> {
        if matches!(self.pointer.hover, Hover::ResizeEdge(_)) || on_sidebar_splitter {
            return None;
        }
        self.pair_cursor_icon(x, y)
    }

    // ── 键盘、标签关闭与设置页生命周期 ───────────────────────────────────────

    /// 处理结对快捷键/输入框键盘事件；在编辑区按下非修饰键时脱离结对跟随。
    pub(in crate::app) fn pair_on_key_input(&mut self, event: &KeyEvent, modifier: bool) -> bool {
        if self.pair_handle_key(event) {
            return true;
        }
        if !modifier && self.focus == Focus::Editor {
            self.pair_detach_follow();
        }
        false
    }

    /// 编辑器标签关闭后通知结对会话清理关联状态。
    pub(in crate::app) fn pair_on_tabs_closed(
        &mut self,
        closing: bool,
        taken: &[winc_editor::Document],
    ) {
        if !closing {
            return;
        }
        for doc in taken {
            if let Some(path) = doc.path.as_deref() {
                self.pair_on_editor_tab_closed(path);
            }
        }
    }

    /// 关闭设置浮层时清理结对设置页的临时下拉菜单与移除确认状态。
    pub(in crate::app) fn pair_on_settings_closed(&mut self) {
        if self.pair.settings_dropdown_open() {
            self.pair.modal = None;
            self.pair.dropdown_index = None;
        }
        self.pair.settings_confirm_remove = false;
    }

    /// 切换设置页时同步结对设置页的详情状态与遥测刷新。
    pub(in crate::app) fn pair_on_settings_page(&mut self, page: SettingsPage) {
        if page != SettingsPage::Pair {
            self.pair.settings_detail = None;
            self.pair.settings_confirm_remove = false;
            if self.pair.settings_dropdown_open() {
                self.pair.modal = None;
            }
            return;
        }
        self.pair_ensure_roster();
        if self.pair.codex_telemetry.is_none() && self.pair.agy_telemetry.is_none() {
            self.pair_refresh_telemetry_full();
        }
    }

    /// 处于「设置 › Agent 结对」且未搜索时返回自定义正文滚动区域和最大滚动量。
    pub(in crate::app) fn pair_settings_scroll_area(&self) -> Option<(Rect, f32)> {
        if self.settings.selected.page() == SettingsPage::Pair && !self.settings_searching() {
            let layout = self.settings_layout();
            let max = (self.pair.settings_content_h - layout.body.h).max(0.0);
            Some((layout.body, max))
        } else {
            None
        }
    }
}
